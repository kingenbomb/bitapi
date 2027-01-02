//! Account probes share network and concurrency limits with gateway requests.
//! They do not create wallet reservations or bill users.
use super::*;
use futures_util::stream;
use rusqlite::types::ValueRef;

pub(super) struct MountedRenewal {
    previous: Value,
    secret: Value,
    token: String,
    expiry: i64,
}

impl Route {
    /// Record the credential transition committed by this adapter request.
    /// A rejection or probe must follow the dispatched credential across a refresh.
    pub fn mounted_credential_renewed(
        &self,
        previous: Value,
        secret: Value,
        token: &str,
        expiry: i64,
    ) {
        if let Some(receipt) = &self.mounted_renewal {
            receipt.get_or_init(|| MountedRenewal {
                previous,
                secret,
                token: token.to_owned(),
                expiry,
            });
        }
    }
}

fn update_result(c: &Connection, r: &Route, error: &str, status: &str, until: i64) -> Result<()> {
    // Native credentials rotate during a probe. Match their stable owner, while
    // a replaced API key must never inherit the previous key's probe result.
    // A mounted probe also checks the full secret in this transaction. Its
    // session can live entirely in secret.cookie with a NULL token column.
    c.execute(
        &format!("UPDATE accounts SET last_check=?1,last_error=?2,status=coalesce(nullif(?3,''),status),
         upstream_until=CASE WHEN ?11>upstream_until THEN ?11 ELSE upstream_until END,
         upstream_reason=CASE WHEN ?11>upstream_until THEN ?12 ELSE upstream_reason END
         WHERE id=?4 AND channel=?5 AND identity=?6 AND CASE
             WHEN ?7 THEN channel='gpt' OR json_type(secret,'$.native')='text' OR json_type(meta,'$.parent_account_id')='integer'
             WHEN ?8 THEN json_extract(secret,'$.magpie')=?9
             ELSE coalesce({},token,CASE WHEN ?10 THEN '' END)=?9 END",pool::STATIC_KEY_SQL),
        params![now(),error,status,r.aid,r.name,r.identity,r.provider=="gpt",r.sealed,r.secret,r.mounted_renewal.is_some(),until,cooldown::REASON],
    )?;
    Ok(())
}

pub(super) fn update_failure(c: &Connection, r: &Route, code: u16, until: i64) -> Result<()> {
    let status = match code {
        401 | 403 => "cooldown",
        402 => "exhausted",
        _ => "",
    };
    update_result(c, r, &format!("HTTP {code}"), status, until)
}

pub(super) async fn rejected(app: &App, r: &Route, code: u16, until: Option<i64>) {
    if r.injected {
        if let Some(until) = until {
            app.scheduler.cool_injected(r, until);
        }
        return;
    }
    if !matches!(code, 401..=403 | 429) {
        return;
    }
    let mut route = r.clone();
    if let Some(update) = r.mounted_renewal.as_ref().and_then(|v| v.get())
        && text(&update.secret["api_key"]).is_empty()
    {
        route.secret.clone_from(&update.token);
    }
    if let Err(e) = app
        .db
        .run(move |c| update_failure(c, &route, code, until.unwrap_or(0)))
        .await
    {
        eprintln!("Could not record upstream rejection: {e}");
    }
}

// A streamed probe must contain a reply and terminate cleanly. A 200 status or
// the first delta alone would also mark a broken connection as healthy.
const PROBE_LIMIT: usize = 256 * 1024;

async fn chat_events(res: reqwest::Response) -> Result<Value> {
    let invalid = || Error::upstream("流式响应中断或格式异常");
    let mut chunks = res.bytes_stream();
    let mut events = protocol::sse::Events::default();
    let mut content = String::new();
    let mut reasoning = String::new();
    let mut usage = Value::Null;
    let mut finished = false;
    let mut bytes = 0;
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(|_| invalid())?;
        bytes += chunk.len();
        if bytes > PROBE_LIMIT {
            return Err(invalid());
        }
        for &byte in chunk.iter() {
            let Some(event) = events.push(byte)? else {
                continue;
            };
            if event.trim() == "[DONE]" {
                finished = true;
                break;
            }
            let mut frame: Value = serde_json::from_str(&event).map_err(|_| invalid())?;
            check_provider_error(&frame)?;
            if !frame["choices"].is_array() {
                return Err(invalid());
            }
            for choice in frame["choices"].as_array().into_iter().flatten() {
                check_choice(choice)?;
            }
            let choice = &frame["choices"][0];
            let delta = &choice["delta"];
            content.extend(protocol::text_parts(&delta["content"]));
            reasoning.push_str(protocol::reply_reasoning(delta));
            if frame["usage"].is_object() {
                super::usage::fill_missing(&mut frame["usage"], &usage);
                usage = frame["usage"].take();
            }
        }
        if finished {
            return Ok(
                json!({"choices":[{"message":{"content":content,"reasoning_content":reasoning}}],"usage":usage}),
            );
        }
    }
    Err(invalid())
}

fn prepare_renewal(r: &mut Route, deadline: Option<Instant>) -> Option<market::Renewal> {
    if !r.injected && r.provider.starts_with("site-") {
        r.mounted_renewal = Some(Default::default());
    }
    r.sealed.then(|| market::Renewal::new(deadline))
}

fn accept_renewal(
    r: &mut Route,
    expected: &mut Value,
    renewal: Option<market::Renewal>,
    success: bool,
) -> Result<()> {
    if let Some(secret) = renewal.and_then(|v| v.for_result(success)) {
        // Accept only this probe's own refresh. A concurrent reconnect still
        // changes the snapshot and must not receive the old probe's result.
        expected["secret"]["magpie"] = json!(secret);
        r.secret = secret;
    }
    if let Some(update) = r.mounted_renewal.as_ref().and_then(|v| v.get()) {
        // The adapter obtains its credential under a separate lock. Another
        // request may have changed it after selection but before our refresh.
        let old = &update.previous;
        if expected["secret"] != decode(&old["secret"], Value::Null)
            || expected["mounted_token"] != old["token"]
            || expected["mounted_expiry"] != old["token_exp"]
            || expected["proxy_id"] != old["proxy_id"]
        {
            return Err(Error::conflict("测试期间账号已变化"));
        }
        expected["secret"] = update.secret.clone();
        expected["mounted_token"] = json!(update.token);
        expected["mounted_expiry"] = json!(update.expiry);
        if text(&update.secret["api_key"]).is_empty() {
            r.secret.clone_from(&update.token);
        }
    }
    Ok(())
}

pub(super) async fn ping(
    app: &App,
    r: &mut Route,
    before: &mut Value,
    model: &str,
    prompt: &str,
    max: i64,
) -> Result<Value> {
    let renewal = prepare_renewal(r, None);
    // A transport can refresh its credential before the model request fails.
    // Still verify that transition before the monitor records the failure.
    let options = ProbeOptions {
        model,
        before: Some(before),
        target: None,
        endpoint: "auto",
        stream: false,
    };
    let report = probe(app, r, prompt, max, options, renewal.clone()).await;
    let success = report.as_ref().is_ok_and(|v| v["ok"] == true);
    accept_renewal(r, before, renewal, success)?;
    match report {
        // An adapter may return an upstream HTTP 409 as an Error. Only a
        // local conflict invalidates the sample before the snapshot recheck.
        Err(e) => match e.upstream_http_status() {
            Some(status) if matches!(status.as_u16(), 401..=403 | 409 | 429) => {
                let mut report = json!({"ok":false,"error_code":status.as_u16()});
                if let Some(until) = cooldown::deadline(&e) {
                    report["retry_until"] = json!(until);
                }
                Ok(report)
            }
            None if e.0 == StatusCode::CONFLICT => Err(e),
            _ => Ok(json!({"ok":false})),
        },
        Ok(report) => Ok(report),
    }
}

struct ProbeOptions<'a> {
    model: &'a str,
    before: Option<&'a Value>,
    target: Option<&'a ProbeTarget>,
    endpoint: &'a str,
    stream: bool,
}

impl ProbeOptions<'_> {
    async fn can_retry(&self, app: &App, r: &Route) -> bool {
        let worker = app.clone();
        let route = r.clone();
        let model = self.model.to_owned();
        let before = self.before.cloned();
        let online_only = self.target.is_none_or(|t| t.online_only);
        let aid = self.target.map(|t| t.aid);
        let deadline = self.target.and_then(|t| t.deadline);
        let allowed = app
            .db
            .run(move |c| {
                read_snapshot(c, |tx| {
                    check_query_budget(tx, deadline)?;
                    let audience = || aid.map_or(RouteFor::Monitor, RouteFor::AdminTest);
                    check_probe(tx, &route, &model, audience(), online_only, before.as_ref())?;
                    retry_route_available(tx, &worker, &route, &model, audience(), online_only)
                })
            })
            .await;
        matches!(allowed, Ok(true)) && check_deadline(deadline).is_ok()
    }
}

// Keep only measured upstream counts. Chat includes reads and writes in its
// prompt, while Messages can report them separately from ordinary input.
fn monitor_usage(usage: &Value) -> Option<Value> {
    pricing::Usage::input_count(usage)?;
    let meter = pricing::Usage::upstream(usage, 1);
    let reads = meter.reported_read?;
    let total = meter.input.checked_add(reads)?.checked_add(meter.write)?;
    (total > 0).then(|| json!({"input_tokens":total, "cache_read_tokens":reads}))
}

async fn probe(
    app: &App,
    r: &Route,
    prompt: &str,
    max: i64,
    options: ProbeOptions<'_>,
    renewal: Option<market::Renewal>,
) -> Result<Value> {
    let ProbeOptions {
        endpoint, stream, ..
    } = options;
    let responses = endpoint == "responses" || endpoint == "auto" && r.responses_upstream;
    let mut input = json!({"model":r.mapped,"messages":[{"role":"user","content":prompt}],"max_tokens":max,"stream":stream});
    channels::apply_param_override(&mut input, &r.param_override);
    // Account tests always send the fixed diagnostic prompt.
    input["messages"] = json!([{"role":"user","content":prompt}]);
    let response = if r.provider == "gpt" {
        let session_id = super::codex_cache_session(r, "admin-diagnostic");
        match super::codex::start(app, r, &input, None, false, &session_id, None).await {
            Ok(response) => response,
            Err(e) if matches!(e.0.as_u16(), 401..=403 | 429) => {
                return Ok(failure_report(&e, &e.1));
            }
            Err(e) => return Err(e),
        }
    } else if r.provider.starts_with("site-") {
        edition::current()
            .channels
            .ok_or_else(Error::missing)?
            .send_probe(app, r, &input)
            .await?
    } else if r.native_chat() {
        super::native_chat_request(app, r, &input).await?
    } else if r.provider.starts_with("mp-") {
        super::plugin(app, r, &input, renewal).await?
    } else {
        let base = r.base.trim_end_matches('/');
        let (url, payload) = match endpoint {
            "responses" => {
                let mut payload = super::codex::responses_request(&input)?;
                payload["input"] = json!(prompt);
                payload["stream"] = json!(stream);
                (format!("{base}/responses"), payload)
            }
            "chat" => (format!("{base}/chat/completions"), input),
            _ if responses => (r.url.clone(), super::codex::responses_request(&input)?),
            _ => (r.url.clone(), input),
        };
        compatible_request(
            app,
            r,
            &url,
            payload,
            None,
            (!responses).then(|| {
                (
                    async { Ok(options.can_retry(app, r).await) },
                    std::future::pending(),
                )
            }),
            PROBE_LIMIT,
        )
        .await?
    };
    if !response.status().is_success() {
        let code = response.status().as_u16();
        if code == 429 {
            let error = http_failure(response, Error::limited()).await;
            return Ok(failure_report(&error, "上游返回 HTTP 429"));
        }
        return Ok(json!({"ok":false,"error_code":code,"error":format!("上游返回 HTTP {code}")}));
    }
    let data = if responses || r.provider == "gpt" {
        let response = super::codex::identify(response, PROBE_LIMIT).await?;
        if stream && !super::codex::is_event_stream(&response) {
            return Ok(json!({"ok":false,"error":"上游未返回流式响应"}));
        }
        super::codex::completion(&super::codex::collect_limit(response, PROBE_LIMIT).await?)?
    } else if stream {
        chat_events(response).await?
    } else {
        let bytes = outbound::read_response_limit(response, PROBE_LIMIT).await?;
        serde_json::from_slice::<Value>(&bytes).unwrap_or_default()
    };
    let msg = &data["choices"][0]["message"];
    let mut reply = if let Some(parts) = msg["content"].as_array() {
        parts
            .iter()
            .filter_map(|v| v["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        text(&msg["content"]).to_string()
    };
    if reply.trim().is_empty() {
        reply = protocol::reply_reasoning(msg).to_owned();
        if reply.trim().is_empty() {
            reply = text(&msg["reasoning"]).to_owned();
        }
    }
    if reply.trim().is_empty()
        || check_provider_error(&data).is_err()
        || data["choices"]
            .as_array()
            .is_some_and(|choices| choices.iter().any(|choice| check_choice(choice).is_err()))
    {
        return Ok(json!({"ok":false,"error":"上游响应无有效内容"}));
    }
    if options.target.is_none() {
        // The monitor records counters only. Account tests keep the redacted
        // reply and the existing, separate diagnostic usage contract below.
        return Ok(json!({"ok":true, "usage":monitor_usage(&data["usage"])}));
    }
    if !r.secret.is_empty() {
        reply = reply.replace(&r.secret, "***");
    }
    let reply: String = reply.chars().take(200).collect();
    let mut usage = Value::Null;
    for key in ["prompt_tokens", "completion_tokens", "total_tokens"] {
        if let Some(n) = data["usage"][key].as_u64() {
            usage[key] = json!(n);
        }
    }
    Ok(json!({"ok":true,"reply":reply,"usage":usage}))
}

const DEFAULT_PROMPT: &str = "Reply with the single word: pong";

fn test_models(ch: &Value) -> impl Iterator<Item = &str> {
    let mut paused = None;
    ch["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(move |&m| {
            channels::chat_model(ch, m)
                && !paused
                    .get_or_insert_with(|| {
                        ch["paused_models"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                            .collect::<std::collections::HashSet<_>>()
                    })
                    .contains(m)
        })
}

// Fetch only the scheduled IDs, growing the page after each miss. The
// PostgreSQL cursor is scoped to select()'s read transaction. Each FETCH
// completes before running nested queries on the same connection.
const MAX_PG_PAGE: usize = 4096;
fn visit_schedule(
    c: &Connection,
    name: &Value,
    at: i64,
    deadline: Option<Instant>,
    mut visit: impl FnMut(&[i64]) -> Result<bool>,
) -> Result<bool> {
    let sql = format!(
        "SELECT id FROM accounts base WHERE channel=?1 AND {READY_ACCOUNT}
                       AND status='active' ORDER BY {ACCOUNT_ORDER}"
    );
    let mut size = 16;
    let mut ids = Vec::with_capacity(size);
    check_query_budget(c, deadline)?;
    if c.is_postgres() {
        c.execute(
            &format!("DECLARE probe_ids NO SCROLL CURSOR FOR {sql}"),
            params![text(name), at],
        )?;
        loop {
            check_query_budget(c, deadline)?;
            let mut stmt = c.prepare_cached(&format!("FETCH FORWARD {size} FROM probe_ids"))?;
            let mut records = stmt.query([])?;
            while let Some(row) = records.next_row()? {
                check_deadline(deadline)?;
                ids.push(row.get(0)?);
            }
            drop(records);
            if !ids.is_empty() && !visit(&ids)? {
                return Ok(false);
            }
            if ids.len() < size {
                return Ok(true);
            }
            ids.clear();
            size = (size * 4).min(MAX_PG_PAGE);
        }
    }
    let mut stmt = c.prepare_cached(&sql)?;
    let mut records = stmt.query(params![text(name), at])?;
    while let Some(row) = records.next_row()? {
        ids.push(row.get(0)?);
        if ids.len() == size {
            if !visit(&ids)? {
                return Ok(false);
            }
            ids.clear();
            size = (size * 4).min(256);
        }
    }
    if ids.is_empty() {
        Ok(true)
    } else {
        visit(&ids)
    }
}

fn selection_query(postgres: bool) -> String {
    let verification = sharing::probe_meta_sql(postgres);
    if postgres {
        let source = "accounts WHERE id IN (SELECT CAST(value AS BIGINT) FROM json_each(?1))
                      AND channel=?2 AND status=?3";
        let docs = channels::pg_key_documents(
            "proxy_id,group_concat(CAST(id AS TEXT),',') members",
            source,
            "proxy_id",
        );
        format!("SELECT routes,members,{verification} FROM ({docs}) selected WHERE {ACCOUNT_FLAGS}")
    } else {
        // Drive each page from the bounded ID list, not the channel index.
        format!("SELECT json_extract(meta,'$.model_routes'),id,{verification} FROM
                 (SELECT CAST(value AS INTEGER) picked FROM json_each(?1)) page
                 CROSS JOIN accounts ON id=picked WHERE channel=?2 AND status=?3 AND {ACCOUNT_FLAGS}")
    }
}

// Return one row per requested ID, with a null account if over quota.
// SQLite can stop stepping the ordered JSON input on the first free Key,
// without aggregating the usage of any successors. PostgreSQL materializes
// the bounded quota results before joining to prevent nested-loop rescans.
fn probe_credentials_sql(postgres: bool, limits: &str) -> String {
    let fields = credential_columns("?2", false);
    if postgres {
        format!("{}, admitted AS MATERIALIZED (
                SELECT id requested_id, CASE WHEN TRUE {limits} THEN id END available_id FROM eligible base)
            SELECT requested_id,{fields} FROM admitted LEFT JOIN accounts base ON base.id=admitted.available_id",
            *pool::QUOTA_CANDIDATES)
    } else {
        format!(
            "SELECT requested_id,{fields} FROM
            (SELECT CAST(value AS INTEGER) requested_id FROM json_each(?1)) requested
            LEFT JOIN accounts base ON base.id=requested_id {limits}"
        )
    }
}

// A batch may span many models. Keep the model rank alongside each ID and
// consume the admitted rows in this order, independent of the query plan.
pub(super) const INITIAL_QUOTA_BATCH: usize = 32;
fn probe_batches<T>(
    ranks: &mut [Vec<T>],
    size: &mut usize,
    postgres: bool,
    mut visit: impl FnMut(&[(usize, T)]) -> Result<bool>,
) -> Result<bool> {
    let mut batch = Vec::with_capacity(*size);
    for (rank, members) in ranks.iter_mut().enumerate() {
        for id in members.drain(..) {
            batch.push((rank, id));
            if batch.len() == *size {
                if !visit(&batch)? {
                    return Ok(false);
                }
                batch.clear();
                // Keep the initial attempt small. Only pay for wider quota
                // batches after PostgreSQL has exhausted the smaller ones.
                if postgres {
                    *size = (*size * 4).min(MAX_PG_PAGE);
                }
            }
        }
    }
    if batch.is_empty() {
        Ok(true)
    } else {
        visit(&batch)
    }
}

pub(super) fn check_deadline(deadline: Option<Instant>) -> Result<()> {
    if deadline.is_some_and(|end| Instant::now() >= end) {
        return Err(Error::upstream("测活超时（15 秒）"));
    }
    Ok(())
}

// The outer timeout cannot cancel a database job already being executed.
// Refresh the transaction-local limit before each expensive statement.
pub(super) fn check_query_budget(c: &Connection, deadline: Option<Instant>) -> Result<()> {
    check_deadline(deadline)?;
    if let Some(end) = deadline
        && c.is_postgres()
    {
        let ms = end
            .saturating_duration_since(Instant::now())
            .as_millis()
            .max(1);
        c.execute_batch(&format!("SET LOCAL statement_timeout={ms}"))?;
    }
    Ok(())
}

// A plain Key has the same target as its channel. A shared Key can have a
// donor-specific target. Carry that verified target through quota filtering.
#[derive(Clone)]
struct ProbeKey<T> {
    value: T,
    target: Option<Arc<str>>,
}

enum InjectedTarget {
    Key(Option<Arc<str>>),
    Native { mapped: String, policy: Value },
}

struct ModelOrder<'a> {
    channel: &'a Value,
    models: &'a [&'a str],
    positions: HashMap<&'a str, usize>,
    defaults: std::cell::OnceCell<std::collections::HashSet<&'a str>>,
    inherited_targets: std::cell::OnceCell<HashMap<&'a str, usize>>,
}
impl<'a> ModelOrder<'a> {
    fn new(channel: &'a Value, models: &'a [&'a str]) -> Self {
        Self {
            channel,
            models,
            positions: pool::model_positions(models.iter().copied()),
            defaults: Default::default(),
            inherited_targets: Default::default(),
        }
    }

    fn target<'b>(&'b self, routes: &'b Value, i: usize) -> Option<&'b str> {
        let model = self.models[i];
        if routes.is_null() {
            self.inherited_target(i)
        } else {
            channels::key_target(self.channel, routes, model)
        }
    }

    fn inherited_target(&self, i: usize) -> Option<&'a str> {
        let model = self.models[i];
        if let Some(ids) = self.channel["default_models"].as_array()
            && !self
                .defaults
                .get_or_init(|| ids.iter().filter_map(Value::as_str).collect())
                .contains(model)
        {
            return None;
        }
        Some(channels::channel_target(self.channel, model))
    }

    // Only legacy donations verified by upstream ID need this reverse index.
    fn inherited_targets(&self) -> &HashMap<&'a str, usize> {
        self.inherited_targets.get_or_init(|| {
            let mut targets = HashMap::new();
            for i in 0..self.models.len() {
                if let Some(target) = self.inherited_target(i) {
                    targets.entry(target).or_insert(i);
                }
            }
            targets
        })
    }

    fn shared(
        &self,
        meta: &Value,
        routes: &Value,
        first: bool,
    ) -> Option<(usize, Option<Arc<str>>)> {
        let target = |i: usize| self.target(routes, i);
        let rank = match sharing::verification(meta) {
            sharing::Verified::Aliases(ids) => ids
                .iter()
                .filter_map(Value::as_str)
                .filter_map(|alias| self.positions.get(alias).copied())
                .filter(|&i| (!first || i == 0) && target(i).is_some())
                .min(),
            sharing::Verified::Targets(ids) if routes.is_null() => ids
                .iter()
                .filter_map(Value::as_str)
                .filter_map(|id| self.inherited_targets().get(id).copied())
                .min(),
            sharing::Verified::Targets(ids) => {
                let verified = ids
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<std::collections::HashSet<_>>();
                routes
                    .as_object()?
                    .keys()
                    .filter_map(|m| self.positions.get(m.as_str()).copied())
                    .filter(|&i| {
                        (!first || i == 0) && target(i).is_some_and(|t| verified.contains(t))
                    })
                    .min()
            }
        }?;
        if first && rank != 0 {
            return None;
        }
        Some((rank, Some(Arc::from(target(rank)?))))
    }

    // A mounted GPT account can match many models, but its quota and
    // reservation are per account. Rank it once at its first visible model.
    fn native(
        &self,
        account: &Value,
        routes: &Value,
        first: bool,
    ) -> Option<(usize, InjectedTarget)> {
        if self.channel["name"] != "gpt" || !account["routing_meta"].is_string() {
            return None;
        }
        let meta = decode(&account["routing_meta"], Value::Null);
        if meta["needs_verification"] == 1 || sharing::requires_verification(self.channel, &meta) {
            return None;
        }
        let rank = pool::native::visible(&meta)
            .iter()
            .filter_map(|id| self.positions.get(id.as_str()).copied())
            .filter(|&i| (!first || i == 0) && self.target(routes, i).is_some())
            .min()?;
        let policy = native_policy(&meta);
        let mapped = native_target(&policy, "chat", self.models[rank]).to_owned();
        Some((rank, InjectedTarget::Native { mapped, policy }))
    }

    fn rank(&self, routes: &Value, only_first: bool) -> Option<usize> {
        let matches = |i: usize| self.target(routes, i).is_some();
        if matches(0) {
            return Some(0);
        }
        if only_first {
            return None;
        }
        if routes.is_null() {
            return (1..self.models.len()).find(|&i| matches(i));
        }
        routes
            .as_object()?
            .keys()
            .filter_map(|id| self.positions.get(id.as_str()).copied())
            .filter(|&i| matches(i))
            .min()
    }
}

// Channel plans follow the adapter's credential source without changing
// inventory counts or reserving a request slot. None delegates to stock.
pub(crate) fn injected_probe_models(c: &Connection, ch: &Value, at: i64) -> Result<Option<Value>> {
    if ch["private"] != true || ch["plugin_blocked"] == true {
        return Ok(None);
    }
    let mut offline;
    let ch = if ch["disabled"] == true {
        // Only the explicit channel test may use this plan while offline.
        offline = ch.clone();
        offline["disabled"] = json!(false);
        &offline
    } else {
        ch
    };
    let Some(accounts) = edition::current().channels.and_then(|ext| ext.accounts(ch)) else {
        return Ok(None);
    };
    let models = test_models(ch).collect::<Vec<_>>();
    if models.is_empty()
        || accounts.is_empty()
        || (int(&ch["shared_key"]) != 0 && !sharing::supports_protocol(ch))
    {
        return Ok(Some(json!([])));
    }
    let positions = pool::model_positions(models.iter().copied());
    let mut inherited: Vec<usize> = match ch["default_models"].as_array() {
        Some(defaults) => defaults
            .iter()
            .filter_map(Value::as_str)
            .filter_map(|id| positions.get(id).copied())
            .collect(),
        None => positions.values().copied().collect(),
    };
    let explicit = |routes: &Value| -> Vec<usize> {
        routes
            .as_object()
            .into_iter()
            .flat_map(|v| v.keys())
            .filter_map(|id| positions.get(id.as_str()).copied())
            .filter(|&i| channels::key_target(ch, routes, models[i]).is_some())
            .collect()
    };
    let credentials = ChannelCredentials::new(ch, "chat");
    let mut selections = channels::selections::SelectionCache::default();
    let mut ready = std::collections::HashSet::<usize>::new();
    // Keep candidate positions distinct for repeated IDs with different resets.
    // None borrows the common inherited list. Consume that list only once,
    // after the first eligible inheriting account passes its quota check.
    for chunk in accounts.chunks(256) {
        let mut pending = Vec::new();
        for account in chunk {
            if credentials.credential(account, true).is_none() {
                continue;
            }
            let routes = selections.routes(&account["model_routes"]);
            let ranks = if let Some(meta) = sharing::probe_meta(ch, account) {
                if !sharing::supports_protocol(ch) {
                    continue;
                }
                Some(explicit(&sharing::verified_routes(ch, routes, &meta)))
            } else if ch["type"] == "gpt" {
                if ch["name"] != "gpt" || !account["routing_meta"].is_string() {
                    continue;
                }
                let meta = decode(&account["routing_meta"], json!({}));
                Some(
                    pool::native::visible(&meta)
                        .iter()
                        .filter_map(|m| positions.get(m.as_str()).copied())
                        .filter(|&i| channels::key_target(ch, routes, models[i]).is_some())
                        .collect(),
                )
            } else if routes.is_null() {
                while inherited.last().is_some_and(|i| ready.contains(i)) {
                    inherited.pop();
                }
                None
            } else {
                Some(explicit(routes))
            };
            if ranks.as_ref().map_or(inherited.is_empty(), |ids| {
                ids.iter().all(|i| ready.contains(i))
            }) {
                continue;
            }
            if pool::has_limits(account) {
                pending.push((account, ranks));
            } else {
                ready.extend(ranks.unwrap_or_else(|| std::mem::take(&mut inherited)));
                if ready.len() == positions.len() {
                    break;
                }
            }
        }
        if ready.len() == positions.len() {
            break;
        }
        let blocked =
            pool::injected_over_limits(c, text(&ch["name"]), pending.iter().map(|(a, _)| *a), at)?;
        for (i, (_, ranks)) in pending.into_iter().enumerate() {
            if !blocked.contains(&i) {
                ready.extend(ranks.unwrap_or_else(|| std::mem::take(&mut inherited)));
            }
        }
        if ready.len() == positions.len() {
            break;
        }
    }
    Ok(Some(Value::Array(
        models
            .into_iter()
            .enumerate()
            .filter(|(i, _)| ready.contains(i))
            .map(|(_, id)| json!(id))
            .collect(),
    )))
}

fn default_key_probe(
    app: &App,
    c: &Connection,
    ch: &Value,
    transport: Option<&'static str>,
    models: &[&str],
    injected: Option<&[Value]>,
    deadline: Option<Instant>,
) -> Result<Option<(ProbeCandidate, String)>> {
    if matches!(injected, Some([])) {
        return Ok(None);
    }
    // Native GPT eligibility also depends on the account's manifest.
    let shared = int(&ch["shared_key"]) != 0;
    if shared && !sharing::supports_protocol(ch) {
        return Ok(None);
    }
    if ch["type"] == "gpt" && injected.is_none() {
        for &model in models {
            let audience = RouteFor::MountedProbe(injected, deadline);
            if let Some(candidate) = probe_candidate(app, c, audience, model, [ch])? {
                return Ok(Some((candidate, model.to_owned())));
            }
        }
        return Ok(None);
    }
    let order = ModelOrder::new(ch, models);
    let at = now();
    let credentials = ChannelCredentials::with_transport(ch, "chat", transport);
    let mut probe = KeyProbe::new(app, c, credentials, models, deadline, at);
    if let Some(accounts) = injected {
        probe.try_injected(&order, accounts)?;
        return Ok(probe
            .choice
            .map(|(rank, candidate)| (candidate, models[rank].to_owned())));
    }
    let mut args = [
        Value::Null,
        ch["name"].clone(),
        json!("active"),
        json!(sharing::supports_protocol(ch)),
        json!(int(&ch["shared_key"])),
    ];
    let selections = selection_query(c.is_postgres());
    let mut cache = channels::selections::SelectionCache::default();
    let mut ranked = vec![Vec::<ProbeKey<i64>>::new(); models.len()];
    let mut size = INITIAL_QUOTA_BATCH;
    let postgres = c.is_postgres();
    let exhausted = visit_schedule(c, &ch["name"], at, deadline, |ids| {
        check_query_budget(c, deadline)?;
        let only_first = probe.choice.is_some();
        if only_first {
            ranked.truncate(1);
        }
        args[0] = json!(ids);
        let mut stmt = c.prepare_cached(&selections)?;
        let mut records = stmt.query(crate::storage::params_from_iter(args.iter().map(bind)))?;
        let mut matches = HashMap::with_capacity(ids.len());
        while let Some(row) = records.next_row()? {
            check_deadline(deadline)?;
            // Identical selections may belong to donors with different verified
            // models, or to ordinary Keys without any verification restriction.
            let verification = row
                .get_ref(2)?
                .as_str_or_null()
                .map_err(|_| Error::internal())?;
            let choice = cache.resolve(verification.unwrap_or(""), row.get_ref(0)?, |routes| {
                match verification {
                    Some(raw) => {
                        order.shared(&serde_json::from_str(raw).ok()?, &routes, only_first)
                    }
                    None => order.rank(&routes, only_first).map(|i| (i, None)),
                }
            });
            let Some((rank, target)) = choice.as_ref().filter(|(i, _)| *i < ranked.len()) else {
                continue;
            };
            channels::selections::visit_ids(row.get_ref(1)?, |id| {
                matches.insert(id, (*rank, target.clone()));
            })?;
        }
        drop(records);
        for id in ids {
            if let Some((rank, target)) = matches.remove(id) {
                ranked[rank].push(ProbeKey { value: *id, target });
            }
        }
        probe_batches(&mut ranked[..1], &mut size, postgres, |batch| {
            probe.try_batch(batch)
        })
    })?;
    // Only an exhausted primary with no eligible account allows fallback.
    if exhausted && probe.choice.is_none() {
        // Success on the first fallback is independent of primary exhaustion.
        let mut size = INITIAL_QUOTA_BATCH;
        probe_batches(&mut ranked, &mut size, postgres, |batch| {
            probe.try_batch(batch)
        })?;
    }
    Ok(probe
        .choice
        .map(|(rank, candidate)| (candidate, models[rank].to_owned())))
}

struct KeyProbe<'a> {
    app: &'a App,
    db: &'a Connection,
    credentials: ChannelCredentials<'a>,
    targets: Vec<&'a str>,
    at: i64,
    deadline: Option<Instant>,
    sql: String,
    args: Vec<Value>,
    choice: Option<(usize, ProbeCandidate)>,
}
impl<'a> KeyProbe<'a> {
    fn new(
        app: &'a App,
        db: &'a Connection,
        credentials: ChannelCredentials<'a>,
        models: &'a [&'a str],
        deadline: Option<Instant>,
        at: i64,
    ) -> Self {
        let channel = credentials.channel;
        let mut args = vec![Value::Null, json!(channel["private"] == true)];
        let limits = pool::quota_conditions_at(&mut args, at);
        let sql = probe_credentials_sql(db.is_postgres(), &limits);
        Self {
            app,
            db,
            credentials,
            at,
            targets: models
                .iter()
                .map(|m| channels::channel_target(channel, m))
                .collect(),
            deadline,
            sql,
            args,
            choice: None,
        }
    }

    // Preserve adapter order. Try an unlimited primary immediately.
    // Defer lower-ranked accounts until the primary has been exhausted.
    fn try_injected(&mut self, order: &ModelOrder<'_>, accounts: &[Value]) -> Result<()> {
        let channel = self.credentials.channel;
        let mut deferred = Vec::new();
        deferred.resize_with(order.models.len(), Vec::new);
        let mut shared_cache = channels::selections::SelectionCache::default();
        let mut cache = channels::selections::SelectionCache::default();
        let make_batch = {
            let (db, name, at, deadline) =
                (self.db, text(&channel["name"]), self.at, self.deadline);
            move || InjectedBatch::new(db, name, accounts, at, deadline, true)
        };
        let mut batch = make_batch();
        for (index, account) in accounts.iter().enumerate() {
            check_deadline(self.deadline)?;
            let first = self.choice.is_some();
            let raw = &account["model_routes"];
            let chosen = if channel["type"] == "gpt" {
                order.native(account, shared_cache.routes(raw), first)
            } else if let Some(meta) = sharing::probe_meta(channel, account) {
                if !sharing::supports_protocol(channel) {
                    continue;
                }
                let routes = shared_cache.routes(raw);
                order
                    .shared(&meta, routes, first)
                    .map(|(rank, target)| (rank, InjectedTarget::Key(target)))
            } else {
                match raw {
                    Value::Null => *cache.resolve("", ValueRef::Null, |r| order.rank(&r, first)),
                    Value::String(s) => {
                        *cache.resolve("", ValueRef::Text(s.as_bytes()), |r| order.rank(&r, first))
                    }
                    other => order.rank(other, first),
                }
                .map(|i| (i, InjectedTarget::Key(None)))
            };
            let Some((i, target)) = chosen else {
                continue;
            };
            if i == 0 {
                if !self.try_injected_key(&mut batch, i, index, target)? {
                    return Ok(());
                }
            } else if !first {
                deferred[i].push((index, target));
            }
        }
        if !batch.flush(|rank, route| self.reserve(rank, route))? || self.choice.is_some() {
            return Ok(());
        }
        let mut batch = make_batch();
        for (rank, keys) in deferred.into_iter().enumerate().skip(1) {
            if self.choice.is_some() {
                break;
            }
            for (index, target) in keys {
                if !self.try_injected_key(&mut batch, rank, index, target)? {
                    return Ok(());
                }
            }
        }
        batch.flush(|rank, route| self.reserve(rank, route))?;
        Ok(())
    }

    fn try_injected_key<'batch>(
        &mut self,
        batch: &mut InjectedBatch<'batch>,
        rank: usize,
        index: usize,
        target: InjectedTarget,
    ) -> Result<bool>
    where
        'a: 'batch,
    {
        check_deadline(self.deadline)?;
        let account = &batch.accounts[index];
        let route = match target {
            InjectedTarget::Key(target) => self.key_route(rank, account, target.as_deref(), true),
            InjectedTarget::Native { mapped, policy } => {
                self.credentials.route(account, mapped, policy, true)
            }
        };
        let Some(route) = route else {
            return Ok(true);
        };
        batch.push(index, rank, route, |rank, route| self.reserve(rank, route))
    }

    fn key_route(
        &self,
        rank: usize,
        account: &Value,
        target: Option<&str>,
        injected: bool,
    ) -> Option<AccountRoute<'a>> {
        self.credentials.route(
            account,
            target.unwrap_or(self.targets[rank]).to_owned(),
            Value::Null,
            injected,
        )
    }

    fn reserve(&mut self, rank: usize, route: Route) -> Result<bool> {
        if self.choice.as_ref().is_some_and(|(i, _)| *i != rank) {
            return Ok(false);
        }
        check_deadline(self.deadline)?;
        let candidate = ProbeCandidate::reserve(self.app, route);
        let busy = candidate.busy();
        self.choice = Some((rank, candidate));
        Ok(busy)
    }

    fn try_batch(&mut self, batch: &[(usize, ProbeKey<i64>)]) -> Result<bool> {
        if self.choice.as_ref().is_some_and(|(i, _)| *i != batch[0].0) {
            return Ok(false);
        }
        check_query_budget(self.db, self.deadline)?;
        self.args[0] = json!(batch.iter().map(|(_, key)| key.value).collect::<Vec<_>>());
        let mut stmt = self.db.prepare_cached(&self.sql)?;
        let mut records =
            stmt.query(crate::storage::params_from_iter(self.args.iter().map(bind)))?;
        // SQL join order need not match scheduling order. Keep only rows
        // received ahead of the ID we are currently trying to reserve.
        let mut pending = HashMap::new();
        for (rank, key) in batch {
            let (rank, id) = (*rank, key.value);
            if self.choice.as_ref().is_some_and(|(i, _)| *i != rank) {
                return Ok(false);
            }
            check_deadline(self.deadline)?;
            let account = loop {
                if let Some(saved) = pending.remove(&id) {
                    break saved;
                }
                check_deadline(self.deadline)?;
                let record = records.next_row()?.ok_or_else(Error::internal)?;
                let requested: i64 = record.get(0)?;
                let value = if record.get::<Option<i64>>(1)?.is_some() {
                    Some(row(&record)?)
                } else {
                    None
                };
                if requested == id {
                    break value;
                }
                pending.insert(requested, value);
            };
            let Some(account) = account else {
                continue;
            };
            if let Some(route) = self.key_route(rank, &account, key.target.as_deref(), false)
                && !self.reserve(rank, route.finish())?
            {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

struct Selection {
    candidate: ProbeCandidate,
    model: String,
    before: Option<Value>,
}

// A sweep skips unavailable targets. Manual probes return the reason,
// distinguishing an empty model list from a temporary lack of Keys.
enum ProbePlan {
    Ready(Box<Selection>),
    Skip(Error),
}

impl ProbePlan {
    fn required(self) -> Result<Selection> {
        match self {
            Self::Ready(choice) => Ok(*choice),
            Self::Skip(reason) => Err(reason),
        }
    }

    fn no_model() -> Self {
        Self::Skip(Error::bad("该渠道没有可测试的对话模型"))
    }

    fn exhausted(ch: &Value) -> Self {
        if ch["private"] != true {
            // Published models exist, but no stored Key can serve them.
            Self::Skip(no_route())
        } else {
            // Static mounts expose only the models available from their Keys.
            Self::no_model()
        }
    }
}

async fn select(
    app: &App,
    channel: Option<String>,
    aid: Option<i64>,
    b: &Value,
    requested: String,
    deadline: Option<Instant>,
) -> Result<ProbePlan> {
    let worker = app.clone();
    let online_only = b["online_only"] == true;
    let override_endpoint = !matches!(text(&b["endpoint"]), "" | "auto");
    let selection = json!({"versions":b["versions"],"pool_kind":b["pool_kind"]});
    app.db
        .run(move |c| {
            check_deadline(deadline)?;
            let snapshot = c.unchecked_transaction()?;
            let c = &*snapshot;
            check_query_budget(c, deadline)?;
            let channels::ProbeChannel {
                channel: mut ch,
                providers,
                transport,
            } = if let Some(id) = aid {
                pool::test_probe_channel(c, id, &selection)?
            } else {
                channels::load_for_probe(c, channel.as_deref().ok_or_else(Error::missing)?)?
            };
            if override_endpoint
                && (aid.is_some()
                    || ch["type"] != "openai"
                    || ch["private"] == true
                    || int(&ch["shared_key"]) != 0)
            {
                return Err(Error::bad("此渠道仅支持自动检测"));
            }
            if ch["plugin_blocked"] == true {
                return Err(Error::bad("渠道插件未启用"));
            }
            if online_only && ch["disabled"] == true {
                return Err(Error::bad("渠道已下线"));
            }
            // Only an explicit admin test may probe an offline channel.
            ch["disabled"] = json!(false);
            let (candidate, model) = if aid.is_none() && requested.is_empty() {
                let mut models = test_models(&ch).peekable();
                let Some(&first) = models.peek() else {
                    return Ok(ProbePlan::no_model());
                };
                // Injected accounts can restrict models even on a keyless mount.
                // Resolve the source once, including a decision to use inventory.
                let injected = edition::current()
                    .channels
                    .filter(|_| ch["private"] == true)
                    .and_then(|ext| ext.accounts(&ch));
                if injected.is_some() || channels::key_inventory_channel(&ch) {
                    let models = models.collect::<Vec<_>>();
                    let Some(choice) = default_key_probe(
                        &worker,
                        c,
                        &ch,
                        transport,
                        &models,
                        injected.as_deref(),
                        deadline,
                    )?
                    else {
                        return Ok(ProbePlan::exhausted(&ch));
                    };
                    choice
                } else {
                    let audience = RouteFor::MountedProbe(None, deadline);
                    let candidate = probe_candidate(&worker, c, audience, first, [&ch])?
                        .ok_or_else(no_route)?;
                    (candidate, first.to_owned())
                }
            } else {
                let model = if requested.is_empty() {
                    let Some(id) = test_models(&ch).next() else {
                        return Ok(ProbePlan::no_model());
                    };
                    id.to_owned()
                } else if !api_fields::has(&ch["models"], &requested)
                    || !channels::chat_model(&ch, &requested)
                {
                    return Err(Error::bad("该渠道不支持此模型"));
                } else if api_fields::has(&ch["paused_models"], &requested) {
                    return Err(Error::bad("该模型已暂停"));
                } else {
                    requested
                };
                let candidate =
                    probe_candidate(&worker, c, RouteFor::AdminTest(aid), &model, [&ch])?
                        .ok_or_else(no_route)?;
                (candidate, model)
            };
            let before = if candidate.permit.is_ok() {
                check_query_budget(c, deadline)?;
                Some(probe_snapshot(
                    c,
                    &candidate.route,
                    &model,
                    Some(&providers),
                )?)
            } else {
                None
            };
            check_deadline(deadline)?;
            snapshot.commit()?;
            Ok(ProbePlan::Ready(Box::new(Selection {
                candidate,
                model,
                before,
            })))
        })
        .await
}

pub(crate) async fn manual(
    app: &App,
    channel: Option<String>,
    aid: Option<i64>,
    b: &Value,
) -> Result<Value> {
    app.admit_growth()?;
    let stream = b["stream"] == true;
    if aid.is_some() && stream {
        return Err(Error::bad("账号测试只支持非流式"));
    }
    let endpoint = match b.get("endpoint") {
        None | Some(Value::Null) => "auto",
        Some(Value::String(v)) if matches!(v.as_str(), "auto" | "chat" | "responses") => v,
        _ => return Err(Error::bad("不支持的测试端点")),
    };
    let requested = text(&b["model"]).trim().to_owned();
    let prompt = if aid.is_some() {
        "hi"
    } else {
        b["prompt"].as_str().unwrap_or(DEFAULT_PROMPT)
    };
    if prompt.chars().count() > 500 {
        return Err(Error::bad("提示词过长"));
    }
    let choice = select(app, channel, aid, b, requested, None)
        .await?
        .required()?;
    run_probe(
        app,
        choice,
        ProbeTarget {
            aid,
            online_only: b["online_only"] == true,
            deadline: None,
        },
        prompt,
        endpoint,
        stream,
    )
    .await
}

struct ProbeTarget {
    aid: Option<i64>,
    online_only: bool,
    deadline: Option<Instant>,
}

fn failure_report(error: &Error, message: &str) -> Value {
    let mut report = json!({"ok":false,"error_code":error.0.as_u16(),"error":message});
    if let Some(until) = cooldown::deadline(error) {
        report["retry_until"] = json!(until);
    }
    report
}

async fn run_probe(
    app: &App,
    choice: Selection,
    target: ProbeTarget,
    prompt: &str,
    endpoint: &str,
    stream: bool,
) -> Result<Value> {
    check_deadline(target.deadline)?;
    let Selection {
        candidate,
        model,
        mut before,
    } = choice;
    let (mut r, _permit) = candidate.permitted()?;
    let start = Instant::now();
    let end = start + Duration::from_secs(30);
    let renewal = prepare_renewal(&mut r, Some(target.deadline.map_or(end, |d| d.min(end))));
    let max = if target.aid.is_some() { 256 } else { 32 };
    let options = ProbeOptions {
        model: &model,
        before: before.as_ref(),
        target: Some(&target),
        endpoint,
        stream,
    };
    let mut report = match tokio::time::timeout_at(
        end.into(),
        probe(app, &r, prompt, max, options, renewal.clone()),
    )
    .await
    {
        Ok(Ok(v)) => v,
        Ok(Err(e)) if matches!(e.0.as_u16(), 401..=403 | 429) => {
            failure_report(&e, &format!("上游返回 HTTP {}", e.0.as_u16()))
        }
        Ok(Err(e)) => json!({"ok":false,"error":e.1}),
        Err(_) => json!({"ok":false,"error":"测试超时（30 秒）"}),
    };
    check_deadline(target.deadline)?;
    if let Some(expected) = before.as_mut() {
        accept_renewal(&mut r, expected, renewal, report["ok"] == true)?;
    }
    report["elapsed_ms"] = json!(start.elapsed().as_millis() as i64);
    report["model"] = json!(model);
    report["channel"] = json!(r.name);
    report["identity"] = json!(r.identity);
    app.db
        .run(move |c| record_probe(c, &r, &model, target, before.as_ref(), report))
        .await
}

pub(super) fn probe_snapshot(
    c: &Connection,
    r: &Route,
    model: &str,
    providers: Option<&Value>,
) -> Result<Value> {
    Ok(probe_state(c, r, model, providers)?.0)
}

fn probe_state(
    c: &Connection,
    r: &Route,
    model: &str,
    providers: Option<&Value>,
) -> Result<(Value, Value)> {
    let mut snapshot = if r.injected {
        let mount = channels::probe_source(c, &r.name)?
            .filter(|ch| ch["private"] == true)
            .ok_or_else(|| Error::conflict("挂载渠道已变化，请重新读取"))?;
        json!({"mount":mount})
    } else if r.provider == "gpt" {
        return pool::native::probe_state(c, r.aid, Some(model));
    } else {
        pool::key_probe_state(c, r.aid, false, providers)?
    };
    // A private mount can depend on a configured provider as well as the
    // actual transport selected by the extension. Only track relevant plugins.
    if let Some(mount) = snapshot.get("mount") {
        let required = [
            channels::requires_provider(mount).then(|| text(&mount["type"])),
            channels::transport_provider(mount, &r.provider),
        ];
        let mut states = Value::Null;
        for id in required.into_iter().flatten() {
            let state = market::selected_provider_state(c, id, providers)?;
            if state["enabled"] != true {
                return Err(Error::conflict("测试期间供应商插件已变化"));
            }
            states[id] = state;
        }
        if !states.is_null() {
            snapshot["provider_states"] = states;
        }
    }
    Ok((snapshot, Value::Null))
}

fn mounted_inventory_matches(
    c: &Connection,
    ch: &Value,
    state: &Value,
    r: &Route,
    model: &str,
) -> Result<bool> {
    // The snapshot already accounts for this probe's own credential renewal.
    // Resolve only the endpoint again: extension hooks can depend on routing
    // settings or adapter state absent from the raw mount definition.
    let credentials = ChannelCredentials::new(ch, "chat");
    if !channels::chat_model(ch, model)
        || credentials.transport.unwrap_or(credentials.channel_type) != r.provider
        || route_url(ch, "chat", credentials.ext) != r.url
        || uses_responses(ch, "chat", credentials.transport) != r.responses_upstream
    {
        return Ok(false);
    }
    if ch["type"] != "gpt" {
        return Ok(channels::key_target(ch, &state["routes"], model) == Some(r.mapped.as_str()));
    }
    if r.provider == "gpt" {
        return Ok(native_target(&state["gpt_settings"], "chat", model) == r.mapped);
    }
    // A site transport on a GPT mount uses the ordinary inventory snapshot,
    // which does not include the account's native model policy.
    let row = one(c, "SELECT meta FROM accounts WHERE id=?", [r.aid])?;
    let meta = decode(&row["meta"], Value::Null);
    Ok(pool::native::visible(&meta).iter().any(|id| id == model)
        && !pool::native::delegated(c, r.aid, model)?
        && native_target(&meta["gpt_settings"], "chat", model) == r.mapped)
}

fn probe_source_matches(
    c: &Connection,
    mut ch: Value,
    state: &Value,
    r: &Route,
    model: &str,
    audience: RouteFor<'_>,
) -> Result<bool> {
    // Mirror explicit offline channel selection after normalizing the mount.
    ch["disabled"] = json!(false);
    // An explicit inventory test bypasses only the injected account source.
    let Some(mut accounts) = edition::current()
        .channels
        .filter(|_| !matches!(audience, RouteFor::AdminTest(Some(_))))
        .and_then(|ext| ext.accounts(&ch))
    else {
        return Ok(!r.injected && mounted_inventory_matches(c, &ch, state, r, model)?);
    };
    // Some([]) also replaces inventory, as does a matching injected ID.
    if !r.injected {
        return Ok(false);
    }
    accounts.retain(|a| a["id"].as_i64() == Some(r.aid) && text(&a["identity"]) == r.identity);
    let mut found = false;
    visit_routes(
        c,
        RouteFor::Recheck(&accounts, matches!(audience, RouteFor::Monitor)),
        model,
        "chat",
        [ch],
        |current| {
            found = current.secret == r.secret
                && current.sealed == r.sealed
                && current.provider == r.provider
                && current.proxy == r.proxy
                && current.url == r.url
                && current.responses_upstream == r.responses_upstream
                && current.mapped == r.mapped;
            !found
        },
    )?;
    Ok(found)
}

// Some credential rotations and live HTTP rejections update the inventory
// directly. Take row locks before the final snapshot in a writing transaction.
// Lock a native child and its authorization owner in the same order.
pub(super) fn lock_probe_accounts(
    tx: &Connection,
    r: &Route,
    before: Option<&Value>,
) -> Result<()> {
    if tx.is_postgres() && !r.injected {
        let owner = before.and_then(|s| s["owner_id"].as_i64()).unwrap_or(r.aid);
        let mut stmt = tx.prepare_cached(
            "SELECT id FROM accounts WHERE id=? OR id=? ORDER BY id FOR NO KEY UPDATE",
        )?;
        let mut locked = stmt.query([r.aid, owner])?;
        while locked.next_row()?.is_some() {}
    }
    Ok(())
}

pub(super) fn check_probe(
    tx: &Connection,
    r: &Route,
    model: &str,
    audience: RouteFor<'_>,
    online_only: bool,
    before: Option<&Value>,
) -> Result<()> {
    let conflict = || Error::conflict("测试期间账号、渠道或模型已变化");
    if !r.injected && r.provider == "gpt" && pool::native::delegated(tx, r.aid, model)? {
        return Err(conflict());
    }
    if let Some(expected) = before {
        let (mut current, models) = probe_state(tx, r, model, None)?;
        if expected != &current {
            return Err(conflict());
        }
        let mut mount = if current["channel"]["private"] == true {
            let mut ch = current["channel"].take();
            ch["models"] = models;
            ch
        } else {
            current["mount"].take()
        };
        if !mount.is_null() {
            let plugin = current["provider_states"].get(text(&mount["type"]));
            channels::normalize_probe(tx, &mut mount, plugin)?;
            if (online_only && mount["disabled"] == true)
                || !api_fields::has(&mount["models"], model)
                || api_fields::has(&mount["paused_models"], model)
                || !probe_source_matches(tx, mount, &current, r, model, audience)?
            {
                return Err(conflict());
            }
            return Ok(());
        }
    }
    let rule = &channels::policies_for(tx, &[model])?[model];
    if rule["deleted"] == true
        || channels::model_paused(rule, &r.name)
        || (online_only && api_fields::has(&setting(tx, "disabled_channels", json!([]))?, &r.name))
    {
        return Err(conflict());
    }
    Ok(())
}

fn record_probe(
    c: &Connection,
    r: &Route,
    model: &str,
    target: ProbeTarget,
    before: Option<&Value>,
    mut report: Value,
) -> Result<Value> {
    let ProbeTarget {
        aid,
        online_only,
        deadline,
    } = target;
    check_deadline(deadline)?;
    let check = |tx: &Connection| {
        check_query_budget(tx, deadline)?;
        check_probe(tx, r, model, RouteFor::AdminTest(aid), online_only, before)?;
        check_query_budget(tx, deadline)
    };
    let code = report["error_code"].as_u64();
    // A channel probe may use a stored account without recording its history.
    // Only HTTP failures need to update that account.
    if r.injected || (aid.is_none() && code.is_none()) {
        read_snapshot(c, check)?;
        return Ok(report);
    }
    let save = |tx: &Connection| {
        check_query_budget(tx, deadline)?;
        lock_probe_accounts(tx, r, before)?;
        check(tx)?;
        let at = now();
        if let Some(code) = code {
            update_failure(tx, r, code as u16, int(&report["retry_until"]))?;
        } else {
            let passed = report["ok"] == true;
            update_result(
                tx,
                r,
                text(&report["error"]),
                if passed { "active" } else { "" },
                0,
            )?;
        }
        if let Some(id) = aid {
            report["account_id"] = json!(id);
            report["prompt"] = json!("hi");
            if report["ok"] != true {
                report["status_after"] =
                    one(tx, "SELECT status FROM accounts WHERE id=?", [id])?["status"].clone();
            }
            tx.execute(
                "INSERT INTO pool_test_results(account_id,created_at,model,result) VALUES(?,?,?,?)",
                params![id, at, model, report.to_string()],
            )?;
        }
        Ok(report)
    };
    let Some(end) = deadline else {
        return write(c, save);
    };
    // Dropping the batch future does not cancel a blocking database job.
    // Expiry after taking the lock or running the UPDATE must roll it back.
    let result = c.with_write_lock_timeout(end.saturating_duration_since(Instant::now()), |tx| {
        let report = save(&tx)?;
        check_query_budget(&tx, deadline)?;
        check_deadline(deadline)?;
        tx.commit()?;
        Ok(report)
    });
    if result.is_err() {
        check_deadline(deadline)?;
    }
    result
}

pub(crate) async fn due(app: &App) -> Result<()> {
    if app.admit_growth().is_err() {
        return Ok(());
    }
    let plans=app.db.run(|c|write(c,|tx|{
        let at=now();
        let plans=rows(tx,"SELECT p.account_id,p.model,p.interval_seconds FROM pool_test_plans p JOIN accounts a ON a.id=p.account_id
            WHERE p.enabled=1 AND p.next_run<=?
            ORDER BY p.next_run LIMIT 20",[at])?;
        for p in &plans{
            tx.execute("UPDATE pool_test_plans SET next_run=? WHERE account_id=?",params![at+int(&p["interval_seconds"]).max(300),int(&p["account_id"])])?;
        }
        Ok(plans)
    })).await?;
    if plans.is_empty() {
        return Ok(());
    }
    let worker = app.clone();
    tokio::spawn(async move {
        stream::iter(plans).for_each_concurrent(3,|mut p|{
            let app=worker.clone();
            async move {
                let aid=int(&p["account_id"]);
                p["online_only"]=json!(true);
                let report=manual(&app,None,Some(aid),&p).await.unwrap_or_else(|e|json!({"ok":false,"error":e.1}));
                if let Err(e)=app.db.run(move|c|{
                    c.execute("UPDATE pool_test_plans SET last_run=?,last_result=? WHERE account_id=? AND model=? AND enabled=1",
                        params![now(),report.to_string(),aid,text(&p["model"])])?;
                    Ok(())
                }).await{eprintln!("Could not record scheduled probe: {e}");}
            }
        }).await;
    });
    Ok(())
}

async fn generate(app: &App, r: &Route, prompt: &str) -> Result<Vec<Value>> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let payload = json!({"input":prompt,"tools":[{"type":"image_generation","quality":"low","output_format":"png"}],"tool_choice":{"type":"image_generation"}});
    let session_id = super::codex_cache_session(r, "admin-image-diagnostic");
    let res = codex::start(app, r, &json!({}), Some(&payload), false, &session_id, None).await?;
    let result = codex::collect(res).await?;
    let mut images = Vec::new();
    for item in result["output"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|i| i["type"] == "image_generation_call")
    {
        let encoded = text(&item["result"]);
        let pixels = STANDARD
            .decode(encoded)
            .map_err(|_| Error::upstream("上游图片编码无效"))?;
        let mime = if pixels.starts_with(b"\x89PNG\r\n\x1a\n") {
            "image/png"
        } else if pixels.starts_with(b"\xff\xd8\xff") {
            "image/jpeg"
        } else if pixels.starts_with(b"RIFF") && pixels.get(8..12) == Some(&b"WEBP"[..]) {
            "image/webp"
        } else {
            return Err(Error::upstream("上游返回的图片格式无效"));
        };
        images.push(json!({"b64_json":encoded,"mime_type":mime}));
    }
    if images.is_empty() {
        return Err(Error::upstream("上游未返回图片"));
    }
    Ok(images)
}
pub(crate) async fn image(app: &App, id: i64, b: &Value) -> Result<Response> {
    app.admit_growth()?;
    use axum::response::sse::{Event, KeepAlive, Sse};
    let prompt = required(b, "prompt")?.to_owned();
    if prompt.chars().count() > 2000 {
        return Err(Error::bad("提示词过长"));
    }
    let Selection {
        candidate,
        model,
        before,
    } = select(app, None, Some(id), b, text(&b["model"]).to_owned(), None)
        .await?
        .required()?;
    let (route, permit) = candidate.permitted()?;
    if route.provider != "gpt" || route.policy["image_tool"] == "disabled" {
        return Err(Error::bad("请使用支持图片工具的原生账号"));
    }
    let worker = app.clone();
    let online_only = b["online_only"] == true;
    let events = async_stream::stream! {
        let start=Instant::now();
        yield Ok::<Event,std::convert::Infallible>(Event::default().event("progress").data(json!({"message":"正在准备生图"}).to_string()));
        let _permit=permit;
        let result=generate(&worker,&route,&prompt).await;
        let mut info=json!({"ok":result.is_ok(),"kind":"image","account_id":id,"model":model,"prompt":prompt,"elapsed_ms":start.elapsed().as_millis()});
        if let Err(ref e)=result{info["error"]=json!(e.1);}
        let stored=info.to_string();
        if let Err(error) = worker.db.run(move|c|write(c,|tx|{
            lock_probe_accounts(tx,&route,before.as_ref())?;
            check_probe(tx,&route,&model,RouteFor::AdminTest(Some(id)),online_only,before.as_ref())?;
            tx.execute("INSERT INTO pool_test_results(account_id,created_at,model,result) VALUES(?,?,?,?)",params![id,now(),model,stored])?;
            Ok(())
        })).await{
            info["ok"]=json!(false);
            if error.0==StatusCode::CONFLICT {
                info["error_code"]=json!(409);
                info["error"]=json!(error.1);
            }else{
                info["error"]=json!("保存测试结果失败");
            }
        }else if let Ok(images)=result{info["images"]=Value::Array(images)}
        yield Ok(Event::default().event("result").data(info.to_string()));
    };
    Ok((
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::HeaderName::from_static("x-accel-buffering"), "no"),
        ],
        Sse::new(events).keep_alive(KeepAlive::new().interval(Duration::from_secs(10))),
    )
        .into_response())
}

/// Batch health check: every channel's first eligible chat model, 4 concurrent,
/// 15s per channel. Results never echo keys or account identity; the reply
/// snippet is already secret-redacted by ping(). Disabled / non-chat
/// channels are reported as skipped instead of being probed. Circuit-open
/// channels ARE probed (explicit-channel routing bypasses the breaker),
/// but the result does not mutate breaker state — recovery is either the
/// half-open probe on real traffic or the manual reset button.
pub(crate) async fn health_check_all(app: &App) -> Result<Value> {
    app.admit_growth()?;
    let targets = app
        .db
        .run(|c| {
            read_snapshot(c, |c| {
                let circuits = channels::circuits(c)?;
                let channels = channels::load(c)?;
                Ok(channels
                    .into_iter()
                    .map(|ch| {
                        let name = text(&ch["name"]);
                        let model = test_models(&ch).next().unwrap_or_default();
                        (
                            name.to_owned(),
                            model.to_owned(),
                            ch["disabled"] == false,
                            channels::circuit_view(&circuits[name], now()),
                        )
                    })
                    .collect::<Vec<_>>())
            })
        })
        .await?;
    let started = Instant::now();
    let mut results = stream::iter(targets)
        .map(|(name, mut model, eligible, circuit)| {
            let app = app.clone();
            async move {
                if !eligible || model.is_empty() {
                    return json!({"channel":name,"model":model,"ok":false,"skipped":true,
                        "error":if eligible {"无可测试的对话模型"} else {"渠道已下线或非对话渠道，跳过"},
                        "circuit":circuit});
                }
                let deadline = Instant::now() + Duration::from_secs(15);
                let report = tokio::time::timeout_at(deadline.into(), async {
                    let choice = match select(&app,Some(name.clone()),None,&json!({"online_only":true}),String::new(),Some(deadline)).await? {
                        ProbePlan::Ready(choice) => *choice,
                        ProbePlan::Skip(reason) => {
                            model.clear();
                            return Ok(json!({"ok":false,"skipped":true,"error":reason.1}));
                        }
                    };
                    model.clone_from(&choice.model);
                    let target = ProbeTarget { aid: None, online_only: true, deadline: Some(deadline) };
                    run_probe(&app,choice,target,DEFAULT_PROMPT,"auto",false).await
                }).await;
                let mut out = match report {
                    Ok(Ok(mut v)) => {
                        if let Some(obj) = v.as_object_mut() {
                            obj.remove("identity");
                        }
                        v
                    }
                    Ok(Err(e)) => json!({"ok":false,"error":e.1}),
                    Err(_) => json!({"ok":false,"error":"测活超时（15 秒）"}),
                };
                out["channel"] = json!(name);
                out["model"] = json!(model);
                out["circuit"] = circuit;
                out
            }
        })
        .buffer_unordered(4)
        .collect::<Vec<_>>()
        .await;
    results.sort_by(|a, b| text(&a["channel"]).cmp(text(&b["channel"])));
    let passed = results.iter().filter(|r| r["ok"] == true).count();
    let skipped = results.iter().filter(|r| r["skipped"] == true).count();
    Ok(json!({"ok":true,"total":results.len(),"passed":passed,
        "failed":results.len() - passed - skipped,"skipped":skipped,
        "elapsed_ms":started.elapsed().as_millis() as i64,
        "checked_at":now(),"results":results}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monitor_usage_requires_measured_reads_and_total_input() {
        for raw in [
            json!({"prompt_tokens":100, "prompt_tokens_details":{"cached_tokens":40}}),
            json!({"input_tokens":100, "input_tokens_details":{"cached_tokens":40}}),
            json!({"input_tokens":50,"cache_read_input_tokens":40,"cache_creation_input_tokens":10}),
            json!({"prompt_tokens":100,"prompt_cache_hit_tokens":40,"prompt_cache_miss_tokens":60}),
        ] {
            assert_eq!(
                monitor_usage(&raw),
                Some(json!({"input_tokens":100,"cache_read_tokens":40}))
            );
        }
        assert_eq!(
            monitor_usage(
                &json!({"prompt_tokens":100,"prompt_tokens_details":{"cached_tokens":0}})
            ),
            Some(json!({"input_tokens":100,"cache_read_tokens":0}))
        );
        for raw in [
            json!({"prompt_tokens":100}),
            json!({"total_tokens":100,"prompt_tokens_details":{"cached_tokens":30}}),
            json!({"prompt_tokens":0,"prompt_tokens_details":{"cached_tokens":0}}),
            json!({"prompt_tokens":100,"prompt_tokens_details":{"cached_tokens":101}}),
            json!({"prompt_tokens":100,"prompt_tokens_details":{"cached_tokens":-1}}),
        ] {
            assert!(monitor_usage(&raw).is_none());
        }
    }

    #[tokio::test]
    async fn streaming_probe_collects_text_parts_and_reasoning_alias() {
        let frame = json!({"choices":[{"delta":{"content":[{"type":"text","text":"pong"}],
            "reasoning_content":null,"reasoning":"reason"}}],"usage":{"prompt_tokens":100,"prompt_cache_hit_tokens":70}});
        let end = json!({"choices":[],"usage":{"completion_tokens":2}});
        let response = axum::http::Response::new(reqwest::Body::from(format!(
            "data: {frame}\n\ndata: {end}\n\ndata: [DONE]\n\n"
        )));
        let reply = chat_events(response.into()).await.unwrap();
        assert_eq!(
            reply["usage"],
            json!({"prompt_tokens":100,"prompt_cache_hit_tokens":70,"completion_tokens":2})
        );
        assert_eq!(reply["choices"][0]["message"]["content"], "pong");
        assert_eq!(
            reply["choices"][0]["message"]["reasoning_content"],
            "reason"
        );
    }

    #[tokio::test]
    async fn ranked_injected_probe_skips_quota_for_missing_credentials() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let app = crate::gateway::tests::gateway_test_app(&dir.path().join("probe.db"));
        // The selection connection has no usage table. Neither a missing
        // credential nor an unverified model should require a quota query.
        let c = Connection::open_in_memory()?;
        let ch = json!({"name":"east","type":"openai","models":["alpha","beta"]});
        let models = ["alpha", "beta"];
        let accounts = [
            json!({"id":1,"quota_limit":1}),
            json!({"id":2,"api_key":"mock","quota_limit":1,
                "routing_meta":{"shared_by":7,"probe_model":"beta"}}),
            json!({"id":3,"api_key":"unlimited"}),
        ];
        let credentials = ChannelCredentials::new(&ch, "chat");
        let mut probe = KeyProbe::new(&app, &c, credentials, &models, None, now());
        probe.try_injected(&ModelOrder::new(&ch, &models), &accounts)?;
        let (rank, candidate) = probe.choice.unwrap();
        assert_eq!((rank, candidate.route.aid), (0, 3));
        Ok(())
    }

    #[test]
    fn sqlite_first_key_does_not_evaluate_later_quota() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("../schema.sql"))?;
        // Use an integer sum that overflows only if SQLite visits Key 2.
        c.execute_batch(
            "INSERT INTO accounts(channel,identity,status,quota_limit)
                VALUES('west','a','active',0),('west','b','active',1);
            CREATE TEMP TABLE usage_logs(id INTEGER PRIMARY KEY,upstream_account_id INTEGER,
                created_at INTEGER,account_cost INTEGER);
            INSERT INTO usage_logs VALUES(1,2,10,9223372036854775807),(2,2,10,1);",
        )?;
        let mut args = vec![json!([1, 2]), json!(false)];
        let limits = pool::quota_conditions_at(&mut args, 10);
        let mut stmt = c.prepare_cached(&probe_credentials_sql(false, &limits))?;
        let mut rows = stmt.query(crate::storage::params_from_iter(args.iter().map(bind)))?;
        assert_eq!(rows.next_row()?.unwrap().get::<i64>(0)?, 1);
        assert!(rows.next_row().is_err());
        Ok(())
    }

    #[test]
    fn sparse_probes_batch_across_models_and_stop_after_the_first_permit() -> Result<()> {
        let mut ranks = (0..1000).map(|n| vec![n + 1]).collect::<Vec<_>>();
        let mut batches = 0;
        let mut seen = Vec::new();
        assert!(probe_batches(&mut ranks, &mut 32, false, |batch| {
            batches += 1;
            seen.extend_from_slice(batch);
            Ok(true)
        })?);
        assert_eq!(batches, 32);
        assert_eq!(
            seen,
            (0..1000).map(|n| (n, n as i64 + 1)).collect::<Vec<_>>()
        );

        let mut ranks = vec![vec![9, 8], (0..100).collect()];
        assert!(!probe_batches(&mut ranks, &mut 32, false, |batch| {
            assert_eq!(batch.len(), 32);
            assert_eq!(batch[..3], [(0, 9), (0, 8), (1, 0)]);
            Ok(false)
        })?);
        let mut pg = vec![(0..100_000).collect()];
        let mut sizes = Vec::new();
        assert!(probe_batches(&mut pg, &mut 32, true, |batch| {
            sizes.push(batch.len());
            Ok(true)
        })?);
        assert_eq!(sizes.iter().sum::<usize>(), 100_000);
        assert_eq!(&sizes[..5], &[32, 128, 512, 2048, 4096]);
        assert_eq!(sizes.len(), 28);
        assert!(check_deadline(Some(Instant::now())).is_err());
        Ok(())
    }

    fn channel_fixture(c: &Connection) -> Result<Route> {
        c.execute_batch(include_str!("../schema.sql"))?;
        c.execute_batch(
            r#"
            INSERT INTO channels(name,base_url,models)
            VALUES('west','https://fixture.invalid/v1','["alpha"]');
            INSERT INTO accounts(channel,identity,secret,status,account_type)
            VALUES('west','fixture','{"api_key":"mock"}','active','apikey');
        "#,
        )?;
        Ok(routes(
            c,
            RouteFor::AdminTest(None),
            "alpha",
            "chat",
            channels::load(c)?,
        )?
        .pop()
        .unwrap())
    }

    #[test]
    fn batch_failure_stops_waiting_at_deadline_and_preserves_account() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("probe.db");
        let c = Connection::open(&path)?;
        c.busy_timeout(Duration::from_millis(4321))?;
        let r = channel_fixture(&c)?;
        let before = probe_snapshot(&c, &r, "alpha", None)?;
        let record = |end| {
            let target = ProbeTarget {
                aid: None,
                online_only: true,
                deadline: Some(end),
            };
            record_probe(
                &c,
                &r,
                "alpha",
                target,
                Some(&before),
                json!({"ok":false,"error_code":403}),
            )
        };
        let state = || {
            one(
                &c,
                "SELECT status,last_check,last_error FROM accounts WHERE id=?",
                [r.aid],
            )
        };
        let original = state()?;
        let writer = Connection::open(&path)?;
        let tx = writer.write_transaction()?;
        let start = Instant::now();
        assert!(record(start + Duration::from_millis(40)).is_err());
        assert!(start.elapsed() < Duration::from_secs(2));
        tx.commit()?;
        assert_eq!(scalar(&c, "PRAGMA busy_timeout", [])?, 4321);
        // A blocking job still queued when the timer fired cannot write either.
        assert_eq!(record(start).unwrap_err().1, "测活超时（15 秒）");
        assert_eq!(state()?, original);
        record(Instant::now() + Duration::from_secs(5))?;
        assert_eq!(state()?["status"], "cooldown");
        assert_eq!(scalar(&c, "PRAGMA busy_timeout", [])?, 4321);
        Ok(())
    }

    #[test]
    fn channel_probe_rechecks_without_waiting_for_a_writer() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("probe.db");
        let c = Connection::open(&path)?;
        c.busy_timeout(Duration::ZERO)?;
        let r = channel_fixture(&c)?;
        let before = probe_snapshot(&c, &r, "alpha", None)?;
        let record = |report| {
            let target = ProbeTarget {
                aid: None,
                online_only: true,
                deadline: None,
            };
            record_probe(&c, &r, "alpha", target, Some(&before), report)
        };
        let changes = c.total_changes();
        let writer = Connection::open(&path)?;
        let tx = writer.write_transaction()?;
        tx.execute("UPDATE accounts SET status='cooldown' WHERE id=?", [r.aid])?;
        let success = json!({"ok":true,"reply":"hi"});
        assert_eq!(record(success.clone())?, success);
        assert_eq!(c.total_changes(), changes);
        tx.commit()?;
        assert_eq!(record(success).unwrap_err().0, StatusCode::CONFLICT);
        Ok(())
    }

    #[test]
    fn dedicated_shared_probe_rechecks_channel_and_model_before_writing() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("../schema.sql"))?;
        c.execute_batch(r#"
            INSERT INTO channels(name,type,base_url,models,shared_key)
            VALUES('donated','openai','https://fixture.invalid/v1','["alpha"]',1);
            INSERT INTO accounts(channel,identity,secret,meta,status,account_type)
            VALUES('donated','fixture','{"api_key":"mock"}',
              '{"shared_by":1,"shared_key":1,"shared_models":["alpha"],"model_routes":{"alpha":"alpha"}}','active','apikey');
        "#)?;
        let candidates = || {
            routes(
                &c,
                RouteFor::AdminTest(Some(1)),
                "alpha",
                "chat",
                channels::load(&c)?,
            )
        };
        let r = candidates()?.pop().unwrap();
        assert!(r.shared);
        let state = || {
            one(
                &c,
                "SELECT status,last_check,last_error FROM accounts WHERE id=1",
                [],
            )
        };
        let original = state()?;
        let before = probe_snapshot(&c, &r, "alpha", None)?;
        let record = |online, aid| {
            record_probe(
                &c,
                &r,
                "alpha",
                ProbeTarget {
                    aid,
                    online_only: online,
                    deadline: None,
                },
                Some(&before),
                json!({"ok":false,"error_code":403}),
            )
        };
        // The same bytes as a JSON string are no longer a list of verified
        // aliases. A late 403 must not cool down the account or add history.
        c.execute(
            "UPDATE accounts SET meta=json_set(meta,'$.shared_models',?) WHERE id=1",
            [r#"["alpha"]"#],
        )?;
        assert!(matches!(candidates(), Err(e) if e.0 == StatusCode::SERVICE_UNAVAILABLE));
        assert_eq!(record(false, Some(1)).unwrap_err().0, StatusCode::CONFLICT);
        assert_eq!(state()?, original);
        assert_eq!(scalar(&c, "SELECT count(*) FROM pool_test_results", [])?, 0);
        c.execute(
            "UPDATE accounts SET meta=json_set(meta,'$.shared_models',json('[]')) WHERE id=1",
            [],
        )?;
        assert_eq!(record(true, Some(1)).unwrap_err().0, StatusCode::CONFLICT);
        c.execute(r#"UPDATE accounts SET meta=json_set(meta,'$.shared_models',json('["alpha"]')) WHERE id=1"#, [])?;
        assert_eq!(probe_snapshot(&c, &r, "alpha", None)?, before);
        channels::set_disabled(&c, "donated", true)?;
        assert_eq!(record(true, None).unwrap_err().0, StatusCode::CONFLICT);
        channels::set_disabled(&c, "donated", false)?;
        c.execute("INSERT INTO catalog_changes(kind,target,actor_id,after_json,created_at) VALUES('model','alpha',1,?,1)",
            [json!({"disabled_channels":["donated"]}).to_string()])?;
        assert_eq!(record(false, Some(1)).unwrap_err().0, StatusCode::CONFLICT);
        assert_eq!(state()?, original);
        assert_eq!(scalar(&c, "SELECT count(*) FROM pool_test_results", [])?, 0);
        Ok(())
    }
}
