//! OpenAI-compatible forwarding. Never keep a database connection across network I/O.
use crate::protocol::{Bridge, Wire};
mod codex;
pub(crate) mod cooldown;
pub(crate) mod diagnostics;
mod progress;
use crate::wallet::observation::valid_upstream_id;
pub(crate) mod responses;
pub(crate) mod scheduler;

pub(crate) mod socket;
pub(crate) mod stored_chat;
pub(crate) mod usage;
use crate::storage::Connection;
use crate::{
    db::*,
    wallet::{Identity, Outcome, Ticket},
    *,
};
use axum::body::Body;
use bytes::Bytes;
use futures_util::StreamExt;
use rusqlite::params;
use std::{cmp::Reverse, sync::Once, time::Instant};
use tokio::sync::mpsc;
pub(crate) use usage::fill_missing as fill_usage;

// Count reservations for admission, but not in the pool's recent timestamps.
// Each guard owns one interchangeable marker in its account's bucket.
const PENDING_PROBE: i64 = i64::MIN;

struct ProbeRpm {
    limits: Arc<Mutex<HashMap<String, Vec<i64>>>>,
    key: String,
    settled: Once,
}

impl ProbeRpm {
    // A cloned route may retry or race cancellation. Only the first outcome
    // changes the bucket, under the same lock as live request admission.
    fn settle(&self, dispatched_at: impl FnOnce() -> Option<i64>) {
        self.settled.call_once(|| {
            if let Ok(mut limits) = self.limits.lock()
                && let Some(hits) = limits.get_mut(&self.key)
                && let Some(index) = hits.iter().rposition(|&hit| hit == PENDING_PROBE)
            {
                if let Some(at) = dispatched_at() {
                    hits[index] = at;
                } else {
                    hits.remove(index);
                    if hits.is_empty() {
                        limits.remove(&self.key);
                    }
                }
            }
        });
    }
}

struct Permit {
    app: App,
    key: String,
    pending_probe: Option<Arc<ProbeRpm>>,
}
impl Permit {
    fn acquire(app: &App, key: String, cap: i64) -> Result<Self> {
        let mut active = app.active.lock().map_err(|_| Error::internal())?;
        let count = active.entry(key.clone()).or_default();
        if cap > 0 && *count >= cap {
            return Err(Error::limited());
        }
        *count += 1;
        Ok(Self {
            app: app.clone(),
            key,
            pending_probe: None,
        })
    }
}
impl Drop for Permit {
    fn drop(&mut self) {
        if let Some(probe) = &self.pending_probe {
            probe.settle(|| None);
        }
        if let Ok(mut active) = self.app.active.lock()
            && let Some(n) = active.get_mut(&self.key)
        {
            *n -= 1;
            if *n <= 0 {
                active.remove(&self.key);
            }
            if self.key.starts_with("account:") {
                self.app.scheduler.wake(&self.key);
            }
        }
    }
}
// The same map also holds login, registration and redemption limits. Purge
// expired buckets once per maintenance tick, outside the request hot path.
pub(crate) fn prune_throttles(limits: &mut HashMap<String, Vec<i64>>, at: i64) {
    limits.retain(|key, hits| {
        let window = match key.split(':').next() {
            Some("rpm" | "pool" | "mcp") => 60,
            _ => 3600, // longest non-gateway window; each caller trims its own hits
        };
        hits.iter().any(|t| *t > at - window)
            || (key.starts_with("pool:") && hits.contains(&PENDING_PROBE))
    });
}
pub fn throttle(app: &App, key: String, limit: i64) -> Result<()> {
    record_hit(app, key, limit, now(), false)
}
fn record_hit(app: &App, key: String, limit: i64, at: i64, pending: bool) -> Result<()> {
    if limit <= 0 {
        return Ok(());
    }
    let pool = key.starts_with("pool:");
    let mut map = app.throttle.lock().map_err(|_| Error::internal())?;
    let history = map.entry(key).or_default();
    history.retain(|x| *x > at - 60 || (pool && *x == PENDING_PROBE));
    if history.len() as i64 >= limit {
        return Err(Error::limited());
    }
    history.push(if pending { PENDING_PROBE } else { at });
    Ok(())
}
#[derive(Clone)]
#[cfg_attr(test, derive(Default))]
pub struct Route {
    provider: String,
    policy: Value,
    probe_rpm: Option<Arc<ProbeRpm>>,
    dispatch: Option<Arc<Dispatch>>,
    mounted_renewal: Option<Arc<std::sync::OnceLock<diagnostics::MountedRenewal>>>,
    pub base: String,
    sealed: bool,
    shared: bool,
    pub identity: String,
    pub name: String,
    pub url: String,
    pub proxy: String,
    pub mapped: String,
    pub secret: String,
    pub(crate) headers: Value,
    param_override: Value,
    // chat_path ends in /responses: a responses-only upstream behind a plain
    // openai channel; request/response are translated chat<->Responses.
    responses_upstream: bool,
    pub timeout: u64,
    pub aid: i64,
    injected: bool,
    channel_tier: (i64, bool),
    account_priority: i64,
    codex_session: String,
    concurrency: i64,
    rpm: i64,
    multiplier: Option<f64>,
}

// A credential refresh, plugin handshake or session negotiation can outlast
// the original booking check. Only live model calls carry a second check.
struct Dispatch {
    app: App,
    ticket: Ticket,
    client: tokio::sync::watch::Sender<()>,
}

// Inventory IDs are global. A mounted credential's ID belongs to one
// channel, which may itself contain a colon.
#[derive(Clone, Copy)]
pub(crate) enum AccountBucket<'a> {
    Inventory(i64),
    Injected(&'a str, i64),
}
impl<'a> AccountBucket<'a> {
    fn key(self, prefix: &str) -> String {
        match self {
            Self::Inventory(id) => format!("{prefix}:{id}"),
            Self::Injected(name, id) => format!("{prefix}:injected:{name}:{id}"),
        }
    }
    pub(crate) fn active_key(self) -> String {
        self.key("account")
    }
    pub(crate) fn rpm_key(self) -> String {
        self.key("pool")
    }
    pub(crate) fn from_active(key: &'a str) -> Option<Self> {
        let value = key.strip_prefix("account:")?;
        if let Some(s) = value.strip_prefix("injected:") {
            let (name, id) = s.rsplit_once(':')?;
            Some(Self::Injected(name, id.parse().ok()?))
        } else {
            Some(Self::Inventory(value.parse().ok()?))
        }
    }
}

impl Route {
    fn native_chat(&self) -> bool {
        channels::native_chat_protocol(&self.provider)
    }

    pub async fn check_dispatch(&self) -> Result<()> {
        let Some(dispatch) = &self.dispatch else {
            return Ok(());
        };
        tokio::select! {
            biased;
            _ = dispatch.client.closed() => Err(Error::bad("客户端已断开").with_code("dispatch_cancelled")),
            result = dispatch.ticket.recheck_meter(&dispatch.app) => result,
        }
    }

    fn account_bucket(&self) -> AccountBucket<'_> {
        if self.injected {
            AccountBucket::Injected(&self.name, self.aid)
        } else {
            AccountBucket::Inventory(self.aid)
        }
    }

    pub fn mark_probe_dispatched(&self) {
        if let Some(probe) = &self.probe_rpm {
            probe.settle(|| Some(now()));
        }
    }

    pub async fn send_request(
        &self,
        builder: reqwest::RequestBuilder,
    ) -> reqwest::Result<reqwest::Response> {
        let (client, request) = builder.build_split();
        let request = request?;
        self.mark_probe_dispatched();
        client.execute(request).await
    }
}

// Zero-weight channels are fallback candidates within their priority tier.
fn route_rank(priority: i64, weight: i64, draw: f64) -> (Reverse<i64>, bool, u64) {
    let rank = -(-draw).ln_1p() / weight.max(1) as f64;
    (Reverse(priority), weight == 0, rank.to_bits())
}

enum RouteFor<'a> {
    User(&'a Value, Option<&'a str>),
    AdminTest(Option<i64>),
    MountedProbe(Option<&'a [Value]>, Option<Instant>),
    MountedMonitor(Option<&'a [Value]>, i64),
    // Revalidate a dispatched credential without charging subsequent usage
    // against the original admission decision.
    Recheck(&'a [Value], bool),
    Monitor,
}

fn check_model(c: &Connection, who: &Identity, model: &str) -> Result<()> {
    if who.allows(model) {
        let row = one(
            c,
            "SELECT after_json FROM catalog_changes WHERE kind='model' AND target=? ORDER BY id DESC LIMIT 1",
            [model],
        )?;
        if row.is_null()
            || (!row["after_json"].is_null()
                && !channels::excluded(
                    &decode(&row["after_json"], Value::Null)["excluded_groups"],
                    &who.group,
                ))
        {
            return Ok(());
        }
    }
    Err(Error::forbidden("没有该模型的访问权限"))
}

fn routes(
    c: &Connection,
    audience: RouteFor<'_>,
    model: &str,
    kind: &str,
    candidates: impl IntoIterator<Item = Value>,
) -> Result<Vec<Route>> {
    let user = matches!(audience, RouteFor::User(..));
    let mut out = vec![];
    visit_routes(c, audience, model, kind, candidates, |route| {
        out.push(route);
        true
    })?;
    if user && channels::circuit_enabled(c)? {
        let at = now();
        let states = channels::circuits(c)?;
        out.retain(|r| {
            channels::circuit_gate(&states[&r.name], at) != channels::CircuitGate::Block
        });
    }
    if out.is_empty() {
        return Err(no_route());
    }
    Ok(out)
}

fn no_route() -> Error {
    Error::new(StatusCode::SERVICE_UNAVAILABLE, "暂无可用上游账号".into())
}

// A PostgreSQL cursor cannot run nested queries on its own connection.
// For ordinary and shared Keys, guard usage sums with cheap membership tests.
// Rust still checks the full route, including verified donations.
fn postgres_route_limits(
    args: &mut Vec<Value>,
    ch: &Value,
    group: Option<&Value>,
    model: &str,
    at: i64,
) -> String {
    let mut param = |value| {
        args.push(value);
        format!("?{}", args.len())
    };
    let groups = if let Some(group) = group {
        let id = param(group["id"].clone());
        format!(
            "CASE WHEN json_valid(group_ids) THEN
            (group_ids::jsonb @> jsonb_build_array({id}::bigint)
              OR ({id}::bigint=0 AND group_ids::jsonb='[]'::jsonb)) ELSE FALSE END"
        )
    } else {
        "TRUE".into()
    };
    let inherited = param(json!(
        channels::key_target(ch, &Value::Null, model).is_some()
    ));
    let key = param(json!(model));
    let comparison = if int(&ch["shared_key"]) != 0 {
        "IS NOT NULL".to_owned()
    } else {
        let target = param(json!(channels::channel_target(ch, model)));
        format!("= {target}")
    };
    // Object selections are already parsed. Only legacy JSON encoded as
    // a string needs validation before the cast.
    let limits = pool::quota_conditions_at(args, at);
    format!(
        " AND CASE WHEN {}
        THEN CASE WHEN {groups} AND CASE
            WHEN selection.model_routes IS NULL THEN {inherited}
            WHEN jsonb_typeof(base.raw_routes)='object'
                THEN (base.raw_routes ->> {key}::text) {comparison}
            WHEN jsonb_typeof(base.raw_routes)='string' AND json_valid(selection.model_routes)
                THEN (selection.model_routes::jsonb ->> {key}::text) {comparison}
            ELSE FALSE END THEN TRUE {limits} ELSE FALSE END
        ELSE TRUE END",
        *pool::HAS_LIMITS
    )
}

// Match the text JSON adapter's boolean conversions without serializing and
// reparsing a document for each field. The fields here are static SQL names.
fn route_flag(field: &str) -> String {
    format!(
        "(CASE doc->'{field}' WHEN 'true'::jsonb THEN '1'
        WHEN 'false'::jsonb THEN '0' ELSE doc->>'{field}' END)"
    )
}

// Keep flags before the ordered probe window. OFFSET 0 keeps PostgreSQL from
// expanding the metadata and credential parses at each reference.
fn postgres_route_source(source: &str) -> String {
    let donated = format!("coalesce({},'') NOT IN ('','0')", route_flag("shared_by"));
    let verification = sharing::postgres_verification("?5", &donated);
    let paused = route_flag("admin_paused");
    let shared = route_flag("shared_key");
    let confirmed = route_flag("cost_rate_confirmed");
    format!(
        "(SELECT * FROM {source}) base
         CROSS JOIN LATERAL (
             SELECT doc->'model_routes' raw_routes,{verification} verification,
                    {confirmed}::bigint cost_rate_confirmed,
                    CASE WHEN json_valid(base.secret) THEN base.secret::jsonb END credential
             FROM (SELECT CASE WHEN json_valid(base.meta) THEN base.meta::jsonb END doc
                   OFFSET 0) parsed
             WHERE coalesce({paused}::bigint,0)=0 AND (NOT ({donated}) OR ?4)
               AND coalesce({shared}::bigint,0)=?5 AND (?5=0 OR coalesce(base.proxy_id,0)=0)
             OFFSET 0
         ) selected"
    )
}

// Keep successors of the first limited account in order. SQLite can flush
// inside a streaming read. PostgreSQL native routes wait for a closed cursor.
fn visit_deferred_accounts(
    c: &Connection,
    pending: &mut Vec<(AccountRoute<'_>, bool)>,
    at: i64,
    deadline: Option<Instant>,
    visit: &mut impl FnMut(Route) -> Result<bool>,
) -> Result<bool> {
    // A PostgreSQL native cursor can defer the entire remaining inventory.
    // Bound the work between deadline checks without changing live batches.
    let mut pending = pending.drain(..);
    while !pending.as_slice().is_empty() {
        let size = if deadline.is_some() {
            pending.len().min(256)
        } else {
            pending.len()
        };
        let ids = pending.as_slice()[..size]
            .iter()
            .filter_map(|(route, limited)| limited.then_some(route.credential.aid))
            .collect::<Vec<_>>();
        let blocked = if ids.is_empty() {
            Default::default()
        } else {
            diagnostics::check_query_budget(c, deadline)?;
            pool::over_limit_ids(c, &ids, at)?
        };
        for (route, _) in pending.by_ref().take(size) {
            diagnostics::check_deadline(deadline)?;
            if !blocked.contains(&route.credential.aid) && !visit(route.finish())? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

const ACCOUNT_ORDER: &str = "priority,last_used_at,last_check,id";
const READY_ACCOUNT: &str = "(coalesce(proxy_id,0)=0 OR EXISTS(SELECT 1 FROM pool_proxies p WHERE p.id=base.proxy_id AND p.enabled=1 AND p.url!=''))
    AND temp_until<=?2 AND upstream_until<=?2 AND (auto_pause_on_expired=0 OR account_expires_at=0 OR account_expires_at>?2)";
const ACCOUNT_FLAGS: &str = concat!(
    "coalesce(json_extract(meta,'$.admin_paused'),0)=0 AND (NOT (",
    sharing::donated_sql!("meta"),
    ") OR ?4) AND coalesce(json_extract(meta,'$.shared_key'),0)=?5 AND (?5=0 OR coalesce(proxy_id,0)=0)"
);

// Both credential queries use the same proxy, account and secret projection.
// Ranked probes have already checked the account and its mapping, so they
// need neither routing metadata nor the original model selection.
fn credential_columns(private: &str, parsed: bool) -> String {
    let (rate, api_key, magpie) = if parsed {
        (
            "base.cost_rate_confirmed",
            "CASE WHEN jsonb_typeof(credential->'api_key')='string' THEN nullif(credential->>'api_key','') END",
            "CASE WHEN jsonb_typeof(credential->'magpie')='string' THEN credential->>'magpie' END",
        )
    } else {
        (
            "json_extract(meta,'$.cost_rate_confirmed')",
            pool::STATIC_KEY_SQL,
            "CASE WHEN json_type(secret,'$.magpie')='text' THEN json_extract(secret,'$.magpie') END",
        )
    };
    format!(
        "id,identity,priority,concurrency,rate_multiplier,base_rpm,
        {rate} cost_rate_confirmed,
        coalesce({api_key},case when {private} then token end) api_key,
        {magpie} magpie,
        proxy_id,(SELECT url FROM pool_proxies p WHERE p.id=base.proxy_id AND p.enabled=1) proxy"
    )
}

// Decide from the actual transport. Native HTTP and WebSocket requests load
// credentials by inventory ID. Managed plugin refreshes write back by ID.
// An explicit site adapter owns its own credential handling.
fn account_provider<'a>(
    channel_type: &'a str,
    transport: Option<&'a str>,
    injected: bool,
    sealed: bool,
) -> Option<&'a str> {
    let provider = transport.unwrap_or(channel_type);
    if injected && (provider == "gpt" || (sealed && provider.starts_with("mp-"))) {
        return None;
    }
    Some(provider)
}

// Only routes that have passed group, model, contribution and credential
// checks enter a quota query. Keep adapter order across duplicate IDs, and
// don't delay an unlimited first candidate behind later limited accounts.
struct InjectedBatch<'a> {
    db: &'a Connection,
    channel: &'a str,
    accounts: &'a [Value],
    at: i64,
    deadline: Option<Instant>,
    pending: Vec<(usize, usize, AccountRoute<'a>)>,
    size: usize,
}
impl<'a> InjectedBatch<'a> {
    fn new(
        db: &'a Connection,
        channel: &'a str,
        accounts: &'a [Value],
        at: i64,
        deadline: Option<Instant>,
        single_probe: bool,
    ) -> Self {
        Self {
            db,
            channel,
            accounts,
            at,
            deadline,
            pending: Vec::new(),
            size: if single_probe {
                1
            } else {
                diagnostics::INITIAL_QUOTA_BATCH
            },
        }
    }

    fn push(
        &mut self,
        index: usize,
        rank: usize,
        route: AccountRoute<'a>,
        mut visit: impl FnMut(usize, Route) -> Result<bool>,
    ) -> Result<bool> {
        if self.pending.is_empty() && !pool::has_limits(&self.accounts[index]) {
            return visit(rank, route.finish());
        }
        self.pending.push((index, rank, route));
        if self.pending.len() < self.size {
            return Ok(true);
        }
        self.flush(visit)
    }

    fn flush(&mut self, mut visit: impl FnMut(usize, Route) -> Result<bool>) -> Result<bool> {
        if self.pending.is_empty() {
            return Ok(true);
        }
        diagnostics::check_query_budget(self.db, self.deadline)?;
        let blocked = pool::injected_over_limits(
            self.db,
            self.channel,
            self.pending
                .iter()
                .map(|(index, _, _)| &self.accounts[*index]),
            self.at,
        )?;
        if self.size == 1 {
            self.size = diagnostics::INITIAL_QUOTA_BATCH;
        } else if self.db.is_postgres() && self.pending.len() == self.size {
            self.size = (self.size * 4).min(256);
        }
        for (position, (_, rank, route)) in self.pending.drain(..).enumerate() {
            diagnostics::check_deadline(self.deadline)?;
            if !blocked.contains(&position) && !visit(rank, route.finish())? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

struct AccountCredential<'a> {
    aid: i64,
    provider: &'a str,
    sealed: bool,
    ext: Option<&'static dyn edition::Channels>,
    transport: Option<&'static str>,
}

// A quota batch can outlive the current SQL row. Keep its account fields
// but borrow the channel until we know the route will actually be visited.
struct AccountRoute<'a> {
    ch: &'a Value,
    kind: &'a str,
    credential: AccountCredential<'a>,
    mapped: String,
    policy: Value,
    injected: bool,
    identity: String,
    proxy: String,
    secret: String,
    priority: i64,
    concurrency: i64,
    rpm: i64,
    multiplier: Option<f64>,
}

// Resolve adapter policy once for this normalized channel, across quota batches.
struct ChannelCredentials<'a> {
    channel: &'a Value,
    kind: &'a str,
    channel_type: &'a str,
    ext: Option<&'static dyn edition::Channels>,
    transport: Option<&'static str>,
    needs_key: bool,
    plugin: bool,
}

impl<'a> ChannelCredentials<'a> {
    fn new(channel: &'a Value, kind: &'a str) -> Self {
        let transport = edition::current()
            .channels
            .filter(|_| channel["private"] == true)
            .and_then(|e| e.transport(channel));
        Self::with_transport(channel, kind, transport)
    }

    fn with_transport(channel: &'a Value, kind: &'a str, transport: Option<&'static str>) -> Self {
        let ext = edition::current()
            .channels
            .filter(|_| channel["private"] == true);
        let channel_type = text(&channel["type"]);
        Self {
            channel,
            kind,
            channel_type,
            ext,
            transport,
            needs_key: channel_type != "gpt" && ext.is_none_or(|e| e.needs_key(channel)),
            plugin: channels::magpie_channel(channel),
        }
    }

    fn credential(&self, account: &Value, injected: bool) -> Option<AccountCredential<'a>> {
        let aid = account["id"].as_i64()?;
        let sealed = account["magpie"].is_string();
        let provider = account_provider(self.channel_type, self.transport, injected, sealed)?;
        if (self.plugin && (self.kind != "chat" || int(&account["proxy_id"]) != 0))
            || (sealed && (!self.plugin || text(&account["magpie"]).is_empty()))
            || (!sealed && self.needs_key && text(&account["api_key"]).is_empty())
        {
            return None;
        }
        Some(AccountCredential {
            aid,
            provider,
            sealed,
            ext: self.ext,
            transport: self.transport,
        })
    }

    fn route(
        &self,
        account: &Value,
        mapped: String,
        policy: Value,
        injected: bool,
    ) -> Option<AccountRoute<'a>> {
        let credential = self.credential(account, injected)?;
        let key = if credential.sealed {
            "magpie"
        } else {
            "api_key"
        };
        Some(AccountRoute {
            ch: self.channel,
            kind: self.kind,
            credential,
            mapped,
            policy,
            injected,
            identity: text(&account["identity"]).into(),
            proxy: text(&account["proxy"]).into(),
            secret: text(&account[key]).into(),
            priority: int(&account["priority"]),
            concurrency: int(&account["concurrency"]),
            rpm: int(&account["base_rpm"]),
            multiplier: pool::account_multiplier(
                &account["rate_multiplier"],
                injected || account["cost_rate_confirmed"] == 1,
            ),
        })
    }
}

// Catalog membership uses the same adapter credential rules as dispatch,
// without allocating routes or consulting transient quota state.
pub(crate) fn injected_credential_filter(ch: &Value) -> impl Fn(&Value) -> bool + '_ {
    let credentials = ChannelCredentials::new(ch, text(&ch["kind"]));
    move |account| credentials.credential(account, true).is_some()
}

fn route_url(ch: &Value, kind: &str, ext: Option<&dyn edition::Channels>) -> String {
    if let Some(url) = ext.and_then(|e| e.url(kind)) {
        return url.to_owned();
    }
    format!(
        "{}/{}",
        text(&ch["base_url"]).trim_end_matches('/'),
        match kind {
            "embeddings" => "embeddings",
            "image" if ch["type"] == "openai" => "images/generations",
            "compact" => "responses/compact",
            "transcription" => "audio/transcriptions",
            _ => text(&ch["chat_path"]).trim_start_matches('/'),
        }
    )
}

fn uses_responses(ch: &Value, kind: &str, transport: Option<&str>) -> bool {
    kind == "chat"
        && ch["type"] == "openai"
        && transport.is_none()
        && text(&ch["chat_path"])
            .trim()
            .trim_end_matches('/')
            .ends_with("/responses")
}

fn native_policy(meta: &Value) -> Value {
    let mut policy = meta["gpt_settings"].clone();
    if meta["quota_dimension"] == "spark" {
        policy["image_tool"] = json!("disabled");
    }
    policy
}

fn native_target<'a>(policy: &'a Value, kind: &str, model: &'a str) -> &'a str {
    let compact = if kind == "compact" {
        policy["compact_model_mapping"][model].as_str()
    } else {
        None
    };
    compact
        .or_else(|| policy["model_mapping"][model].as_str())
        .unwrap_or(model)
}

impl AccountRoute<'_> {
    fn finish(self) -> Route {
        let (ch, kind) = (self.ch, self.kind);
        let AccountCredential {
            aid,
            provider,
            sealed,
            ext,
            transport,
        } = self.credential;
        let timeout = match int(&ch["timeout"]) {
            0 => channels::DEFAULT_TIMEOUT_SECS,
            t => t.clamp(1, 3600) as u64,
        };
        Route {
            provider: provider.into(),
            probe_rpm: None,
            dispatch: None,
            mounted_renewal: None,
            base: text(&ch["base_url"]).into(),
            sealed,
            identity: self.identity,
            shared: int(&ch["shared_key"]) != 0,
            proxy: self.proxy,
            name: text(&ch["name"]).into(),
            url: route_url(ch, kind, ext),
            mapped: self.mapped,
            policy: self.policy,
            secret: self.secret,
            headers: ch["headers"].clone(),
            param_override: ch["param_override"].clone(),
            responses_upstream: uses_responses(ch, kind, transport),
            timeout,
            aid,
            injected: self.injected,
            channel_tier: (int(&ch["priority"]), int(&ch["weight"]) == 0),
            account_priority: self.priority,
            codex_session: String::new(),
            concurrency: if self.concurrency > 0 {
                self.concurrency
            } else {
                int(&ch["key_concurrency"])
            },
            rpm: self.rpm,
            multiplier: self.multiplier,
        }
    }
}

// Live requests keep the whole failover order. A diagnostic probe needs only
// one permit and can stop before loading any more account credentials.
fn visit_routes<T: std::borrow::Borrow<Value>>(
    c: &Connection,
    audience: RouteFor<'_>,
    model: &str,
    kind: &str,
    candidates: impl IntoIterator<Item = T>,
    mut visit: impl FnMut(Route) -> bool,
) -> Result<()> {
    // Explicit admin tests may spend a contributed key's upstream quota.
    // Automatic model monitoring must never use these keys.
    let (group, test_account, allow_shared) = match audience {
        RouteFor::User(id, _) => (Some(id), None, kind == "chat"),
        RouteFor::AdminTest(id) => (None, id, kind == "chat"),
        RouteFor::MountedProbe(..) | RouteFor::Recheck(_, false) => (None, None, kind == "chat"),
        RouteFor::Monitor | RouteFor::MountedMonitor(..) | RouteFor::Recheck(_, true) => {
            (None, None, false)
        }
    };
    let deadline = match audience {
        RouteFor::MountedProbe(_, deadline) => deadline,
        _ => None,
    };
    diagnostics::check_deadline(deadline)?;
    // Eligibility and quota checks can outlive a sweep's outer future.
    // Check again immediately before the visitor reserves a permit.
    let mut visit = |route| {
        diagnostics::check_deadline(deadline)?;
        Ok(visit(route))
    };
    let mut chs = candidates
        .into_iter()
        .filter(|item| {
            let r = item.borrow();
            edition::current()
                .channels
                .is_none_or(|e| e.supports(r, kind, model))
                && channels::model_kind(r, model)
                    == match kind {
                        "embeddings" | "compact" | "predictions" => "chat",
                        "transcription" => "speech",
                        _ => kind,
                    }
                && r["disabled"] == false
                && (kind != "compact" || matches!(text(&r["type"]), "openai" | "gpt"))
                && (r["type"] != "gpt" || matches!(kind, "chat" | "compact"))
                && (kind == "chat" || !channels::native_chat_protocol(text(&r["type"])))
                && (int(&r["shared_key"]) == 0 || (allow_shared && sharing::supports_protocol(r)))
                && api_fields::has(&r["models"], model)
                && !api_fields::has(&r["paused_models"], model)
        })
        .collect::<Vec<_>>();
    // Circuit gating happens only after account eligibility is known, so an
    // account-less half-open channel can never consume a probe lease.
    // Exponential races give a weighted permutation within a priority tier.
    chs.sort_by_cached_key(|item| {
        let r = item.borrow();
        // Parallel first turns can arrive before either one has settled.
        let draw = match audience {
            RouteFor::User(_, Some(key)) => scheduler::channel_draw(key, text(&r["name"])),
            _ => rand::random(),
        };
        route_rank(int(&r["priority"]), int(&r["weight"]), draw)
    });
    let at = match audience {
        RouteFor::MountedMonitor(_, at) => at,
        _ => now(),
    };
    for item in chs {
        let ch = item.borrow();
        let private = ch["private"] == true;
        // A mounted diagnostic has already resolved its account source for
        // all models. None means inventory and Some([]) means no candidates.
        let fetched;
        let injected = if let RouteFor::Recheck(accounts, _) = audience {
            Some(accounts)
        } else if let RouteFor::MountedProbe(accounts, _) | RouteFor::MountedMonitor(accounts, _) =
            audience
        {
            accounts
        } else {
            fetched = edition::current()
                .channels
                .filter(|_| private && test_account.is_none())
                .and_then(|e| e.accounts(ch));
            fetched.as_deref()
        };
        let assigned = if injected.is_none() && ch["type"] == "gpt" {
            diagnostics::check_query_budget(c, deadline)?;
            pool::native::assigned_parents(c, model)?
        } else {
            Default::default()
        };
        let postgres = injected.is_none() && c.is_postgres();
        let batch_native = postgres && ch["type"] == "gpt";
        let batch_stock = injected.is_none() && !postgres;
        // A sparse selection may have only one eligible account. Try its
        // quota before walking the tail, then batch subsequent candidates.
        let mut batch_size = if group.is_some() { 256 } else { 1 };
        let mut deferred = Vec::new();
        let mut stmt;
        let mut pending = None;
        let mut cursor = None;
        let mut prefix = Vec::new();
        let mut buffered = if let Some(list) = injected {
            list.iter()
        } else {
            let include_unassigned = group.is_none_or(|g| g["id"] == 0);
            let mut args = vec![
                ch["name"].clone(),
                json!(at),
                json!(test_account),
                json!(allow_shared && sharing::supports_protocol(ch)),
                json!(int(&ch["shared_key"])),
                json!(private),
                json!(edition::current().legacy_accounts),
                json!(include_unassigned),
            ];
            // A combined OR prevents SQLite from proving the partial
            // schedule index applies. Keep the same parameter positions.
            let scope = if test_account.is_some() {
                "id=?3"
            } else {
                "status='active' AND ?3 IS NULL"
            };
            let source = format!(
                "accounts base WHERE channel=?1 AND {scope}
                AND (?8 OR group_ids<>'[]') AND {READY_ACCOUNT}"
            );
            let (source, selection, join, limits) = if postgres && !batch_native {
                // Match json_extract(text,text) for booleans and embedded JSON
                // strings. Share the text projection with the quota guard.
                (
                    postgres_route_source(&source),
                    "selection.model_routes",
                    "CROSS JOIN LATERAL (
                        SELECT CASE base.raw_routes WHEN 'true'::jsonb THEN '1'
                            WHEN 'false'::jsonb THEN '0' ELSE base.raw_routes #>> '{}' END model_routes
                        OFFSET 0) selection",
                    postgres_route_limits(&mut args, ch, group, model, at),
                )
            } else {
                (
                    format!("{source} AND {ACCOUNT_FLAGS}"),
                    "json_extract(meta,'$.model_routes') model_routes",
                    "",
                    String::new(),
                )
            };
            let fields = credential_columns("?6", postgres && !batch_native);
            let verification = if batch_native {
                "NULL".to_owned()
            } else if postgres {
                "base.verification".to_owned()
            } else {
                sharing::probe_meta_sql(false)
            };
            let columns = format!("SELECT {fields},group_ids,{selection},{},quota_reset_log_id,
                CASE WHEN channel='gpt' AND ((?7 AND (token IS NOT NULL OR json_type(secret,'$.access_token')='text' OR json_type(secret,'$.refresh_token')='text')) OR json_type(secret,'$.native')='text' OR json_type(meta,'$.parent_account_id')='integer') THEN meta ELSE {verification} END routing_meta", *pool::QUOTA_COLUMNS);
            let query = |window: &str| {
                format!(
                    "{columns} FROM (SELECT * FROM {source} {window}) base {join}
                    WHERE TRUE {limits} ORDER BY {ACCOUNT_ORDER}"
                )
            };
            let sql = if postgres && group.is_none() && test_account.is_none() {
                // Try an ordered prefix before evaluating usage for the rest.
                const FIRST: usize = 16;
                diagnostics::check_query_budget(c, deadline)?;
                prefix = rows(
                    c,
                    &query(&format!("ORDER BY {ACCOUNT_ORDER} LIMIT {FIRST}")),
                    crate::storage::params_from_iter(args.iter().map(bind)),
                )?;
                query(&format!("ORDER BY {ACCOUNT_ORDER} OFFSET {FIRST}"))
            } else {
                query("")
            };
            diagnostics::check_deadline(deadline)?;
            stmt = c.prepare_cached(&sql)?;
            pending = Some((&mut stmt, args));
            prefix.iter()
        };

        let credentials = ChannelCredentials::new(ch, kind);
        let mut selections = channels::selections::SelectionCache::default();
        let mut injected_batch = injected
            .filter(|_| !matches!(audience, RouteFor::Recheck(..)))
            .map(|accounts| {
                InjectedBatch::new(
                    c,
                    text(&ch["name"]),
                    accounts,
                    at,
                    deadline,
                    group.is_none(),
                )
            });
        // Advance the position even when eligibility checks skip a credential.
        for index in 0.. {
            diagnostics::check_deadline(deadline)?;
            let loaded;
            let account = if let Some(account) = buffered.next() {
                account
            } else {
                if let Some((stmt, args)) = pending.take() {
                    if !visit_deferred_accounts(c, &mut deferred, at, deadline, &mut visit)? {
                        return Ok(());
                    }
                    diagnostics::check_query_budget(c, deadline)?;
                    cursor =
                        Some(stmt.query(crate::storage::params_from_iter(args.iter().map(bind)))?);
                }
                let Some(data) = &mut cursor else { break };
                let Some(record) = data.next_row()? else {
                    break;
                };
                loaded = row(&record)?;
                &loaded
            };
            let groups = decode(&account["group_ids"], Value::Null);
            if group.is_some_and(|g| !pool::permits(g, &groups)) {
                continue;
            }
            let native = ch["type"] == "gpt";
            let mut policy = Value::Null;
            let routes = selections.routes(&account["model_routes"]);
            let Some(target) = channels::key_target(ch, routes, model) else {
                continue;
            };
            if (!native || injected.is_some())
                && let Some(meta) = sharing::probe_meta(ch, account)
                && (!allow_shared
                    || !sharing::supports_protocol(ch)
                    || !sharing::verified_model(&meta, model, target))
            {
                continue;
            }
            let mut mapped = target.to_owned();
            if native {
                if !account["routing_meta"].is_string()
                    || ch["name"] != "gpt"
                    || assigned.contains(&int(&account["id"]))
                {
                    continue;
                }
                let meta = decode(&account["routing_meta"], json!({}));
                if !pool::native::visible(&meta).iter().any(|s| s == model) {
                    continue;
                }
                policy = native_policy(&meta);
                if kind == "compact" && policy["compact_mode"] == "disabled" {
                    continue;
                }
                mapped = native_target(&policy, kind, model).to_owned();
            }
            let Some(route) = credentials.route(account, mapped, policy, injected.is_some()) else {
                continue;
            };
            if let Some(batch) = &mut injected_batch {
                if !batch.push(index, 0, route, |_, route| visit(route))? {
                    return Ok(());
                }
                continue;
            }
            let limited = (batch_native || batch_stock) && pool::has_limits(account);
            if limited || !deferred.is_empty() {
                deferred.push((route, limited));
                if batch_stock && deferred.len() == batch_size {
                    if !visit_deferred_accounts(c, &mut deferred, at, deadline, &mut visit)? {
                        return Ok(());
                    }
                    batch_size = batch_size.max(diagnostics::INITIAL_QUOTA_BATCH);
                }
            } else if !visit(route.finish())? {
                return Ok(());
            }
        }
        drop(cursor);
        if let Some(batch) = &mut injected_batch
            && !batch.flush(|_, route| visit(route))?
        {
            return Ok(());
        }
        if !visit_deferred_accounts(c, &mut deferred, at, deadline, &mut visit)? {
            return Ok(());
        }
    }
    Ok(())
}

#[test]
fn routes_inherit_channel_timeout_only_when_unset_or_zero() -> Result<()> {
    let c = Connection::open_in_memory()?;
    let accounts = [json!({"id":1,"api_key":"fixture"})];
    let mut ch = json!({
        "name":"east","type":"openai","disabled":false,"kind":"chat","models":["alpha"]
    });
    for (setting, expected) in [
        (None, 660),
        (Some(0), 660),
        (Some(180), 180),
        (Some(900), 900),
    ] {
        if let Some(seconds) = setting {
            ch["timeout"] = json!(seconds);
        }
        let mut actual = None;
        visit_routes(
            &c,
            RouteFor::MountedProbe(Some(&accounts), None),
            "alpha",
            "chat",
            [&ch],
            |route| {
                actual = Some(route.timeout);
                false
            },
        )?;
        assert_eq!(actual, Some(expected), "timeout={setting:?}");
    }
    Ok(())
}

#[test]
fn probes_try_the_first_limited_account_before_batching_sparse_successors() -> Result<()> {
    let ch = json!({
        "name":"east","type":"openai","disabled":false,"kind":"chat","models":["alpha"],
        "base_url":"https://example.invalid/v1/","chat_path":"/responses",
        "headers":{"x-test":"fixture"},"param_override":{"temperature":0.5}
    });
    let injected = (1..=68)
        .map(|id| {
            let mut key = json!({"id":id,"api_key":"fixture","quota_limit":1});
            if (2..=65).contains(&id) {
                key["model_routes"] = json!({});
            }
            key
        })
        .collect::<Vec<_>>();
    let group = json!({"id":1});
    for audience in [
        RouteFor::AdminTest(None),
        RouteFor::Monitor,
        RouteFor::MountedProbe(Some(&injected), None),
        RouteFor::User(&group, None),
    ] {
        let live = matches!(audience, RouteFor::User(..));
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("schema.sql"))?;
        c.execute_batch(
            r#"WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM seq WHERE n<68)
               INSERT INTO accounts(id,channel,identity,secret,status,group_ids,quota_limit,meta)
               SELECT n,'east','fixture-'||n,'{"api_key":"fixture"}','active','[1]',1,
                      CASE WHEN n BETWEEN 2 AND 65 THEN '{"model_routes":{}}' ELSE '{}' END
               FROM seq"#,
        )?;
        let mut seen = Vec::new();
        visit_routes(&c, audience, "alpha", "chat", [&ch], |route| {
            assert_eq!(route.headers, ch["headers"]);
            assert_eq!(route.param_override, ch["param_override"]);
            assert_eq!(route.url, "https://example.invalid/v1/responses");
            assert_eq!(route.timeout, 660);
            assert!(route.responses_upstream);
            seen.push(route.aid);
            // A probe sees the first change when continuing past a busy
            // credential. The second change comes after the rest were batched.
            if matches!(route.aid, 1 | 67) {
                let next = if route.aid == 1 { 66 } else { 68 };
                c.execute(
                    "INSERT INTO usage_logs(user_id,channel,model,created_at,upstream_account_id,account_cost,pricing_snapshot)
                     VALUES(1,'east','alpha',1,?,1,?)",
                    params![
                        (!route.injected).then_some(next),
                        json!({"injected_account_id":next.to_string()}).to_string()
                    ],
                )
                .unwrap();
            }
            true
        })?;
        if live {
            assert_eq!(seen, [1, 66, 67, 68]);
        } else {
            assert_eq!(seen, [1, 67, 68]);
        }
    }
    Ok(())
}

#[test]
fn injected_routes_read_quota_once_after_the_first_eligible_limited_key() -> Result<()> {
    let c = Connection::open_in_memory()?;
    let ch = json!({
        "name":"east","type":"openai","disabled":false,"kind":"chat","models":["alpha"]
    });
    let accounts = [
        json!({"api_key":"missing","quota_limit":1}),
        json!({"id":"0","api_key":"string","quota_limit":1}),
        json!({"id":u64::MAX,"api_key":"overflow","quota_limit":1}),
        json!({"id":1,"quota_limit":1}),
        json!({"id":2,"api_key":"mock","quota_limit":1,"model_routes":{}}),
        json!({"id":3,"api_key":"unlimited"}),
        json!({"id":0,"api_key":"zero","quota_limit":1}),
        json!({"id":7,"api_key":"blocked","quota_limit":1}),
        json!({"id":7,"api_key":"allowed","quota_limit":2}),
        json!({"id":8,"api_key":"last","quota_limit":1}),
    ];
    let mut seen = Vec::new();
    visit_routes(
        &c,
        RouteFor::MountedProbe(Some(&accounts), None),
        "alpha",
        "chat",
        [&ch],
        |route| {
            // No usage table until the unlimited candidate has been visited.
            if route.aid == 3 {
                // Accounts 1 and 2 lack a credential or a matching model.
                // Summing either one's irrelevant history would overflow.
                c.execute_batch(
                    r#"CREATE TEMP TABLE usage_logs(id,upstream_account_id,channel,
                          created_at,account_cost,pricing_snapshot);
                       INSERT INTO usage_logs VALUES
                          (3,NULL,'east',1,9223372036854775807,'{"injected_account_id":"1"}'),
                          (4,NULL,'east',1,1,'{"injected_account_id":"1"}'),
                          (5,NULL,'east',1,9223372036854775807,'{"injected_account_id":"2"}'),
                          (6,NULL,'east',1,1,'{"injected_account_id":"2"}');
                       INSERT INTO usage_logs VALUES(1,NULL,'east',1,1,'{"injected_account_id":"7"}')"#,
                )
                .unwrap();
            } else if route.aid == 7 {
                // A second query would incorrectly exclude the last candidate.
                c.execute_batch(
                    r#"INSERT INTO usage_logs VALUES(2,NULL,'east',1,1,'{"injected_account_id":"8"}')"#,
                )
                .unwrap();
            }
            seen.push(route.secret);
            true
        },
    )?;
    assert_eq!(seen, ["unlimited", "zero", "allowed", "last"]);
    Ok(())
}

async fn route_client(app: &App, route: &Route) -> Result<reqwest::Client> {
    if route.shared {
        outbound::public_client(&outbound::base(&route.url)?).await
    } else {
        proxies::client(app, &route.proxy)
    }
}
type Sender = mpsc::Sender<std::io::Result<Bytes>>;

// An in-band failure can follow valid output. Check it before converting
// frames or trusting any later completion marker.
fn check_provider_error(v: &Value) -> Result<()> {
    let failure = protocol::sse::failure_event(text(&v["type"]));
    let status = text(&v["status"]);
    let response_status = text(&v["response"]["status"]);
    if failure == Some("response.cancelled")
        || matches!(status, "cancelled" | "canceled")
        || matches!(response_status, "cancelled" | "canceled")
    {
        return Err(in_band_error(
            Error::upstream("上游取消了响应"),
            &Value::Null,
        ));
    }
    let detail = [&v["error"], &v["response"]["error"]]
        .into_iter()
        .find(|e| !e.is_null());
    if detail.is_some()
        || failure.is_some()
        || matches!(status, "error" | "failed")
        || matches!(response_status, "error" | "failed")
    {
        return Err(in_band_error(
            Error::upstream("上游返回错误"),
            detail.unwrap_or(v),
        ));
    }
    Ok(())
}

fn check_choice(choice: &Value) -> Result<()> {
    let detail = [
        &choice["error"],
        &choice["message"]["error"],
        &choice["delta"]["error"],
    ]
    .into_iter()
    .find(|e| !e.is_null());
    if detail.is_some()
        || matches!(
            text(&choice["finish_reason"]),
            "error" | "failed" | "cancelled" | "canceled"
        )
    {
        return Err(in_band_error(
            Error::upstream("上游生成失败"),
            detail.unwrap_or(choice),
        ));
    }
    Ok(())
}

fn choice_parts<'a>(choice: &'a Value, msg: &'a Value) -> impl Iterator<Item = &'a str> {
    protocol::reply_text(msg)
        .chain([protocol::reply_reasoning(msg), text(&choice["text"])])
        .chain(
            protocol::reply_functions(msg)
                .flat_map(|(_, function)| [text(&function["name"]), text(&function["arguments"])]),
        )
}

fn other_chat_output(msg: &Value) -> bool {
    let present = |v: &Value| !text(v).trim().is_empty();
    present(&msg["audio"]["data"])
        || present(&msg["audio"]["transcript"])
        || msg["tool_calls"].as_array().is_some_and(|tools| {
            tools
                .iter()
                .any(|tool| present(&tool["custom"]["name"]) || present(&tool["custom"]["input"]))
        })
        || msg["content"].as_array().is_some_and(|parts| {
            parts.iter().any(|part| {
                present(&part["image_url"]["url"])
                    || present(&part["audio"]["data"])
                    || part["type"] == "output_audio" && present(&part["data"])
            })
        })
}

fn native_only_output(item: &Value) -> bool {
    if !item["error"].is_null() || matches!(text(&item["status"]), "failed" | "cancelled") {
        return false;
    }
    match text(&item["type"]) {
        "message" => other_chat_output(item),
        "reasoning" => !text(&item["encrypted_content"]).trim().is_empty(),
        // A regular function_call was already counted by the Chat decoder.
        "" | "function_call" => false,
        kind if kind.ends_with("_call") && item["status"] == "completed" => true,
        _ => item.as_object().is_some_and(|fields| {
            fields.iter().any(|(key, value)| {
                !matches!(key.as_str(), "id" | "type" | "status" | "role")
                    && match value {
                        Value::String(s) => !s.trim().is_empty(),
                        Value::Array(a) => !a.is_empty(),
                        Value::Object(o) => !o.is_empty(),
                        _ => false,
                    }
            })
        }),
    }
}

struct RequestState {
    lookup_nonce: Option<String>,
    delivered_choices: std::collections::HashSet<u64>,
    usage_trace: Option<usage::Trace>,
    cache_writes: usage::CacheWrites,
    binding: Option<(scheduler::Session, scheduler::Target)>,
    continuation: Option<responses::History>,
    shared: bool,
    app: App,
    ticket: Ticket,
    started: Instant,
    upstream_deadline: tokio::time::Instant,
    permit: Permit,
    slot: Permit,
    out: Outcome,
    circuit_token: Option<String>,
    upstream_failure: bool,
}
impl RequestState {
    fn record(&mut self, v: &mut Value) -> Result<()> {
        if let Some(nonce) = &self.lookup_nonce
            && v["metadata"][stored_chat::MARKER].as_str() == Some(nonce)
            && let Some(metadata) = v["metadata"].as_object_mut()
        {
            metadata.remove(stored_chat::MARKER);
        }
        if self.shared
            && let Some(fields) = v.as_object_mut()
        {
            fields.remove("usage");
        }
        if v["usage"].is_object() {
            if self.ticket.stream
                && let Some(trace) = &mut self.usage_trace
            {
                trace.observe(&v["usage"]);
            }
            usage::fill_missing(&mut v["usage"], &self.out.usage);
            self.out.usage = v["usage"].clone();
        }
        check_provider_error(v)?;
        for choice in v["choices"].as_array().into_iter().flatten() {
            check_choice(choice)?;
            let msg = choice.get("delta").unwrap_or(&choice["message"]);
            self.out.output.extend(choice_parts(choice, msg));
        }
        if !self.out.output.is_empty() && self.out.first.is_none() {
            self.out.first = Some(self.started.elapsed().as_millis() as i64);
        }
        if self.out.output.len() > 16 * 1024 * 1024 {
            return Err(Error::upstream("上游内容过长"));
        }
        Ok(())
    }
    // Meter the original upstream reply, but count only choices that survive
    // the response middleware. A repeated SSE index is delivered at most once.
    fn count_choices(&mut self, v: &Value) {
        for (position, choice) in v["choices"].as_array().into_iter().flatten().enumerate() {
            if self.delivered_choices.len() >= self.ticket.units as usize {
                break;
            }
            let msg = choice.get("delta").unwrap_or(&choice["message"]);
            if choice_parts(choice, msg).any(|s| !s.trim().is_empty()) || other_chat_output(msg) {
                let index = choice["index"].as_u64().unwrap_or(position as u64);
                self.delivered_choices.insert(index);
            }
        }
    }
    async fn filter_chat(
        &mut self,
        hooks: &mut market::hooks::Chain,
        v: &mut Value,
        hook: &str,
    ) -> Result<bool> {
        if !hooks.is_empty() {
            let usage = v.get("usage").cloned();
            if !market::hooks::after(&self.app, hooks, v, hook).await {
                return Ok(false);
            }
            if let Some(usage) = usage {
                v["usage"] = usage;
            } else if let Some(fields) = v.as_object_mut() {
                fields.remove("usage");
            }
            check_provider_error(v)?;
            for choice in v["choices"].as_array().into_iter().flatten() {
                check_choice(choice)?;
            }
        }
        self.count_choices(v);
        Ok(true)
    }
    fn record_response(
        &mut self,
        result: &Value,
        delivered: &mut codex::DeliveredOutput,
    ) -> Result<()> {
        // A native item may have no Chat equivalent. Reconcile the final
        // items with the same per-part prefixes used for streaming deltas.
        delivered.complete(result, &mut self.out.output)?;
        self.record(&mut json!({"usage":codex::usage(&result["usage"])}))?;
        // Native clients can receive tools and encrypted reasoning that have
        // no Chat representation. Never count these on a translated route.
        if self.delivered_choices.is_empty()
            && (!self.out.output.trim().is_empty()
                || result["output"]
                    .as_array()
                    .is_some_and(|items| items.iter().any(native_only_output)))
        {
            self.delivered_choices.insert(0);
        }
        Ok(())
    }
    fn apply_cache_writes(&mut self) {
        // Some upstreams return the only measurement in headers, including
        // when the two lifetimes share a single configured write price.
        if !self.shared {
            std::mem::take(&mut self.cache_writes).apply(&mut self.out.usage);
        }
    }
    fn complete_chat(&mut self, bridge: &mut Bridge) -> Result<(String, Value)> {
        self.apply_cache_writes();
        let estimate = if pricing::Usage::output_count(&self.out.usage).is_none() {
            wallet::tokens(&self.out.output)
        } else {
            0
        };
        let result = bridge.complete(&self.out.usage, self.ticket.input, estimate)?;
        if !bridge.has_output() {
            return Err(Error::upstream("上游未返回可转换的回答"));
        }
        Ok(result)
    }
    async fn fail(mut self, mut error: Error) -> Result<Response> {
        if let Some(fault) = error.in_band_channel_fault() {
            self.upstream_failure = fault;
        }
        if !self.shared
            && let Some(usage) = error.take_interrupted_usage()
        {
            self.out.usage = usage;
        }
        self.out.http_status = Some(error.0.as_u16());
        self.out.upstream_http_status = error.upstream_http_status().map(|s| s.as_u16());
        self.out
            .failure_reason
            .get_or_insert_with(|| error.log_reason());
        self.finish("error").await?;
        Err(error)
    }
    fn stream_error(&mut self, error: Error) -> &'static str {
        if let Some(fault) = error.in_band_channel_fault() {
            self.upstream_failure = fault;
        }
        self.out.failure_reason = Some(error.log_reason());
        "error"
    }
    async fn finish(mut self, reason: &'static str) -> Result<()> {
        // Only the settlement copy changes. The hold keeps the requested n.
        if reason == "client_gone" && self.out.partial_units > 0 {
            self.ticket.units = self.out.partial_units;
        } else if !self.delivered_choices.is_empty() {
            self.ticket.units = self.delivered_choices.len() as i64;
        }
        self.out.elapsed = self.started.elapsed().as_millis() as i64;
        self.out.reason = reason;
        if reason != "done" && self.out.failure_reason.is_none() {
            self.out.failure_reason = Some(
                match reason {
                    "client_gone" => "客户端已断开或长时间未接收响应",
                    "idle_timeout" => "等待上游响应超时",
                    "scanner_error" => "上游响应流读取或解析失败",
                    "eof" => "上游在发送结束标记前断开连接",
                    _ => "上游未返回完整的流式结果",
                }
                .into(),
            );
        }
        // Direct replies and interruptions bypass the protocol bridge.
        self.apply_cache_writes();
        let alerts = &self.app.alerts;
        let channel = alerts.target.is_some().then(|| self.out.channel.clone());
        let switched = if reason == "done"
            && let Some((session, target)) = &mut self.binding
        {
            self.app
                .scheduler
                .measured(session, target, &self.out.usage)
        } else {
            None
        };
        let diagnostic = self
            .usage_trace
            .filter(|_| reason == "done")
            .and_then(|trace| trace.report(&self.ticket, &self.out));
        let name = self.out.channel.clone();
        let result = self
            .ticket
            .settle(&self.app.db, &self.app.meters, self.out, switched)
            .await;
        if reason == "done"
            || self.upstream_failure
            || matches!(reason, "eof" | "idle_timeout" | "scanner_error")
        {
            channels::record_circuit(&self.app, name, self.circuit_token.take(), reason == "done")
                .await;
        } else {
            channels::release_probe(&self.app, name, self.circuit_token.take()).await;
        }
        if reason == "done"
            && result.is_ok()
            && let Some((session, target)) = self.binding
        {
            self.app.scheduler.complete(session, target);
        }
        drop((self.permit, self.slot));
        let actual = result?;
        if let Some(diagnostic) = diagnostic {
            eprintln!("[bitapi] cache_usage {diagnostic}");
        }
        if let Some(channel) = channel {
            let t = &self.ticket;
            if matches!(reason, "error" | "eof" | "idle_timeout" | "scanner_error") {
                self.app.alert(
                    "upstream.failed",
                    &channel,
                    "上游请求失败",
                    &format!("渠道 {channel} · 模型 {}", t.model),
                    json!({"channel":channel,"model":t.model,"kind":reason}),
                );
            }
            if alerts.threshold > 0. && actual >= alerts.threshold {
                self.app.alert("usage.expensive",&t.uid.to_string(),"单次大额消费",&format!("模型 {} · 实扣 ${actual:.4}",t.model),
                    json!({"user_id":t.uid,"model":t.model,"channel":channel,"actual_cost":actual,"request_id":t.rid}));
            }
        }
        Ok(())
    }
    async fn stream(
        mut self,
        mut res: reqwest::Response,
        tx: Sender,
        mut bridge: Bridge,
        mut hooks: market::hooks::Chain,
        native: Option<Wire>,
        mut response_usage: codex::StreamUsage,
    ) {
        const SEND_TIMEOUT: Duration = Duration::from_secs(30);
        let names = res.extensions_mut().remove::<codex::Namespaces>();
        let mut stream = res.bytes_stream();
        let mut parser = protocol::sse::Events::default();
        let mut decoder = codex::Decoder::default();
        let mut delivered = codex::DeliveredOutput::default();
        let mut accepted_len = 0;
        let mut accepted_chat = (!hooks.is_empty()).then(String::new);
        let mut remaining = Some(Bytes::new());
        let mut bare_error = false;
        let mut terminal = None;
        let mut reason = 'read: loop {
            let chunk = tokio::select! {
                biased;
                _=tx.closed()=>break "client_gone",
                item=stream.next()=>match item{Some(Ok(bytes))=>bytes,Some(Err(e))=>break if e.is_timeout(){"idle_timeout"}else{"scanner_error"},None=>break "eof"}
            };
            for (offset, &byte) in chunk.iter().enumerate() {
                let event = match parser.push(byte) {
                    Ok(Some(data)) => data,
                    Ok(None) => continue,
                    Err(e) => {
                        self.out.failure_reason = Some(e.log_reason());
                        break 'read "scanner_error";
                    }
                };
                if event.trim() == "[DONE]" {
                    if native.is_some() || self.delivered_choices.is_empty() {
                        break 'read self.stream_error(Error::upstream("上游未返回完整的流式结果"));
                    }
                    break 'read "done";
                }
                let mut value = match serde_json::from_str::<Value>(&event) {
                    Ok(v) if v.is_object() => v,
                    _ => {
                        self.out.failure_reason = Some("上游事件不是有效的 JSON 对象".into());
                        break 'read "scanner_error";
                    }
                };
                let done = if let Some(wire) = native {
                    let status = if self.shared {
                        codex::terminal(&value)
                    } else {
                        response_usage.observe(&mut value).await
                    };
                    let done = match status {
                        Ok(v) => v,
                        Err(e) => {
                            bare_error = value["type"] == "error" && value["response"].is_null();
                            remaining = Some(chunk.slice(offset + 1..));
                            break 'read self.stream_error(e);
                        }
                    };
                    if wire == Wire::Responses {
                        if let Some(names) = &names {
                            names.restore(&mut value)
                        }
                        if value["response"].is_object() {
                            value["response"]["model"] = json!(self.ticket.model)
                        }
                        if done {
                            if let Err(e) = self.record_response(&value["response"], &mut delivered)
                            {
                                break 'read self.stream_error(e);
                            }
                            if self.delivered_choices.is_empty() {
                                break 'read self
                                    .stream_error(Error::upstream("上游未返回有效的回答"));
                            }
                            terminal = Some((codex::frame(&value), value["response"].take()));
                            break 'read "done";
                        }
                        let has_output = delivered.observe(&value, &mut self.out.output);
                        if self.out.output.len() > 16 * 1024 * 1024 {
                            break 'read self.stream_error(Error::upstream("上游内容过长"));
                        }
                        match tokio::time::timeout(
                            SEND_TIMEOUT,
                            tx.send(Ok(Bytes::from(codex::frame(&value)))),
                        )
                        .await
                        {
                            Ok(Ok(())) => {
                                accepted_len = self.out.output.len();
                                if has_output {
                                    self.out.first.get_or_insert_with(|| {
                                        self.started.elapsed().as_millis() as i64
                                    });
                                    self.out.partial_units = 1;
                                }
                                continue;
                            }
                            _ => {
                                remaining = Some(chunk.slice(offset + 1..));
                                break 'read "client_gone";
                            }
                        }
                    }
                    value = match decoder.chat(&value, &self.ticket.model, done) {
                        Ok(Some(v)) => v,
                        Ok(None) => continue,
                        Err(e) => break 'read self.stream_error(e),
                    };
                    done
                } else {
                    false
                };
                let start = self.out.output.len();
                if let Err(e) = self.record(&mut value) {
                    break 'read self.stream_error(e);
                }
                if value.get("model").is_some() {
                    value["model"] = json!(self.ticket.model);
                }
                let forward = match self.filter_chat(&mut hooks, &mut value, "onEvent").await {
                    Ok(forward) => forward,
                    Err(e) => break 'read self.stream_error(e),
                };
                if self.delivered_choices.is_empty()
                    && (done
                        || forward
                            && self.ticket.units == 1
                            && !text(&value["choices"][0]["finish_reason"]).is_empty())
                {
                    break 'read self.stream_error(Error::upstream("上游未返回有效的回答"));
                }
                if !forward {
                    if done {
                        break 'read "done";
                    }
                    continue;
                }
                let item = match bridge.feed(&value) {
                    Ok(s) if s.is_empty() && done => break 'read "done",
                    Ok(s) if s.is_empty() => continue,
                    Ok(s) => Bytes::from(s),
                    Err(e) => break 'read self.stream_error(e),
                };
                match tokio::time::timeout(SEND_TIMEOUT, tx.send(Ok(item))).await {
                    Ok(Ok(())) => {
                        if bridge.has_output() {
                            accepted_len = self.out.output.len();
                            if let Some(accepted) = &mut accepted_chat {
                                accepted.push_str(&self.out.output[start..]);
                            }
                            self.out.partial_units = self.delivered_choices.len() as i64;
                        }
                    }
                    _ => {
                        // A translated Responses terminal may itself produce
                        // a Chat chunk. Its usage has already been observed.
                        remaining = (!done).then(|| chunk.slice(offset + 1..));
                        break 'read "client_gone";
                    }
                }
                if done {
                    break 'read "done";
                }
            }
        };
        // A full downstream queue can outlive its send timeout. Close it now
        // and never enqueue a final error, even if the tail changes the reason.
        let tx = (reason != "client_gone").then_some(tx);
        if reason == "client_gone" {
            if let Some(accepted) = accepted_chat
                && native != Some(Wire::Responses)
            {
                self.out.output = accepted;
            } else {
                self.out.output.truncate(accepted_len);
            }
        }
        if !self.shared
            && (bare_error || reason == "client_gone" && self.out.partial_units > 0)
            && let Some(remaining) = remaining
        {
            let tail = if native.is_some() {
                usage::Tail::Responses(&mut response_usage)
            } else {
                usage::Tail::Chat(&mut self.out.usage)
            };
            let limit = if bare_error {
                usage::TailLimit::Failed(usize::MAX)
            } else {
                usage::TailLimit::Delivered(self.upstream_deadline)
            };
            if let Err(error) = tail.read(&mut parser, remaining, &mut stream, limit).await
                && !bare_error
            {
                reason = self.stream_error(error);
            }
        }
        drop(stream);
        if reason != "done"
            && let Some(usage) = response_usage.interrupted()
        {
            self.out.usage = usage;
        }
        let completed = if native == Some(Wire::Responses) {
            terminal
        } else if reason == "done" {
            self.complete_chat(&mut bridge)
                .inspect_err(|e| self.out.failure_reason = Some(e.log_reason()))
                .ok()
        } else {
            None
        };
        let reason = if reason == "done" && completed.is_none() {
            "error"
        } else {
            reason
        };
        let history = self.continuation.take();
        let aid = self.out.account;
        let settled = self.finish(reason).await.is_ok();
        let Some(tx) = tx else { return };
        let final_event = if !settled {
            "data: {\"error\":{\"message\":\"计费结算未完成\"}}\n\n".to_owned()
        } else if let Some((events, result)) = completed {
            if let Some(h) = history {
                h.remember(aid, &result).await;
            }
            events
        } else {
            "data: {\"error\":{\"message\":\"上游响应中断\"}}\n\n".to_owned()
        };
        let _ = tokio::time::timeout(SEND_TIMEOUT, tx.send(Ok(Bytes::from(final_event)))).await;
    }
}
#[derive(PartialEq, Eq, Hash)]
enum AccountLimit {
    Concurrency(String),
    Rpm(String),
}
type Reservation = std::result::Result<Permit, (Error, AccountLimit)>;
fn reserve_account(app: &App, route: &Route) -> Reservation {
    let bucket = route.account_bucket();
    let mut slot = Permit::acquire(app, bucket.active_key(), route.concurrency)
        .map_err(|err| (err, AccountLimit::Concurrency(bucket.active_key())))?;
    if route.rpm > 0 {
        let key = bucket.rpm_key();
        record_hit(app, key.clone(), route.rpm, now(), true)
            .map_err(|err| (err, AccountLimit::Rpm(key.clone())))?;
        slot.pending_probe = Some(Arc::new(ProbeRpm {
            limits: app.throttle.clone(),
            key,
            settled: Once::new(),
        }));
    }
    Ok(slot)
}
fn choose(app: &App, routes: impl Iterator<Item = Route>) -> Result<(Route, Permit)> {
    for route in routes {
        if let Ok(ready) = ProbeCandidate::reserve(app, route).permitted() {
            return Ok(ready);
        }
    }
    Err(Error::limited().with_log_reason("暂无可分配的上游并发或请求额度"))
}

// Admission and failover both claim a circuit lease in the caller's transaction.
// An account limit skips one candidate. A denied lease skips its entire channel
// and drops the provisional slot (including the undispatched RPM reservation).
fn choose_and_claim(
    tx: &Connection,
    app: &App,
    routes: Vec<Route>,
) -> Result<(Route, Permit, Option<String>)> {
    let mut options = routes.into_iter();
    let mut blocked = std::collections::HashSet::new();
    loop {
        let (route, slot) = choose(app, options.by_ref().filter(|r| !blocked.contains(&r.name)))?;
        let (allowed, token) = channels::claim_probe(tx, &route.name)?;
        if allowed {
            return Ok((route, slot, token));
        }
        blocked.insert(route.name);
    }
}

// Load the catalog under the shared business lock before serializing payments.
// Eligibility, quota, replay and wallet decisions still run after the row locks.
// A retry has an existing reservation: claim_probe locks the circuit row and
// bind_lookup conditionally updates that exact hold. Neither changes a balance.
fn with_route_catalog<T>(
    c: &Connection,
    payer: Option<i64>,
    f: impl FnOnce(&Connection, Vec<Value>) -> Result<T>,
) -> Result<T> {
    let tx = if payer.is_some_and(|uid| uid <= 0) {
        // Team reservations still require the cross-account write lock.
        c.write_transaction()?
    } else {
        c.routing_transaction()?
    };
    let catalog = channels::load(&tx)?;
    if let Some(uid) = payer.filter(|uid| *uid > 0) {
        tx.lock_payer(uid)?;
    }
    let result = f(&tx, catalog)?;
    tx.commit()?;
    Ok(result)
}

#[derive(Clone)]
struct RouteRequirements {
    is_image_edit: bool,
    needs_tools: bool,
    legacy_functions: bool,
    gemini_history: bool,
    gemini_tools: bool,
    translation_error: Option<Error>,
}
impl RouteRequirements {
    fn candidates(
        &self,
        tx: &Connection,
        worker: &App,
        q: &Call,
        audience: RouteFor<'_>,
        kind: &str,
        catalog: Vec<Value>,
    ) -> Result<Vec<Route>> {
        let model = required(&q.body, "model")?;
        let mut choices = routes(tx, audience, model, kind, catalog)?;
        choices.retain(|r| worker.scheduler.injected_ready(r));
        if choices.is_empty() {
            return Err(no_route());
        }
        if self.is_image_edit {
            choices.retain(|r| matches!(r.provider.as_str(), "openai" | "image"));
            if choices.is_empty() {
                return Err(Error::bad("该模型暂无支持图生图的渠道"));
            }
        }
        let image_tool = q.body["tools"]
            .as_array()
            .is_some_and(|a| a.iter().any(|t| t["type"] == "image_generation"));
        if self.needs_tools {
            choices.retain(|r| {
                (r.provider != "gemini" || self.gemini_tools)
                    && edition::current()
                        .channels
                        .is_none_or(|e| e.tools(&r.provider))
            });
            if choices.is_empty() {
                return Err(Error::bad("该模型没有支持原生工具的渠道"));
            }
        }
        choices.retain(|r| {
            r.provider != "gpt"
                || ((r.policy["cli_only"] != true || q.path.starts_with("/backend-api/codex/"))
                    && (q.upstream_ws.is_none()
                        || matches!(text(&r.policy["ws_mode"]), "ctx_pool" | "passthrough"))
                    && (!image_tool || r.policy["image_tool"] != "disabled"))
        });
        if let Some(e) = &self.translation_error {
            choices.retain(|r| r.provider == "gpt" || r.responses_upstream);
            if choices.is_empty() {
                return Err(e.clone());
            }
        }
        if self.gemini_history {
            choices.retain(|r| r.provider == "gemini");
            if choices.is_empty() {
                return Err(Error::bad("含 Gemini 签名的历史消息需要使用 Gemini 渠道"));
            }
        }
        // Messages' top-level cache_control is not part of translated Chat.
        // Check it even when the model has no separate cache-write tariff.
        if kind == "chat" && !choices.is_empty() {
            choices.retain(|r| r.provider != "gemini" || cache_ttl(q, &r.param_override).is_none());
            if choices.is_empty() {
                return Err(Error::bad("Gemini 不支持指定缓存写入时长"));
            }
        }
        if self.legacy_functions {
            choices.retain(|r| !r.responses_upstream && r.provider != "gpt" && !r.native_chat());
            if choices.is_empty() {
                return Err(Error::bad("该模型没有支持旧版函数调用的渠道"));
            }
        }
        if kind == "chat" && int(&q.body["n"]) > 1 {
            choices.retain(|r| {
                !r.responses_upstream
                    && r.provider != "gpt"
                    && !r.native_chat()
                    && edition::current()
                        .channels
                        .is_none_or(|e| e.multiple_choices(&r.provider))
            });
            if choices.is_empty() {
                return Err(Error::bad("该模型没有支持多份回答的渠道"));
            }
        }

        // Messages requires a real output limit. Include the adapter's
        // fallback in the quote and in the retry budget comparison.
        if kind == "chat" && channels::output_cap(&q.body).is_none() {
            for route in &mut choices {
                if route.provider == "anthropic-messages"
                    && channels::output_cap(&route.param_override).is_none()
                {
                    route.param_override["max_tokens"] = json!(anthropic::DEFAULT_MAX_TOKENS);
                }
            }
        }
        Ok(choices)
    }
}

// A rejection can arrive long after admission. Rebuild the remaining routes
// under the same transaction as the circuit claim, using the current inventory
// and permissions without acquiring a second user permit or wallet hold.
async fn choose_probe(
    app: &App,
    pending: &mut std::collections::HashSet<scheduler::Target>,
    previous: &Route,
    request: &Invocation,
    ticket: &Ticket,
    requirements: &RouteRequirements,
    track: bool,
) -> Result<(Route, Permit, Option<String>, Option<String>)> {
    if pending.is_empty() || request.client.is_closed() {
        return Err(no_route());
    }
    ticket.recheck_meter(app).await?;
    let mut remaining = std::mem::take(pending);
    let worker = app.clone();
    let q = request.call.clone();
    let client = request.client.clone();
    let owner = (ticket.uid, ticket.kid, int(&ticket.group["id"]));
    let check_ttl = ticket.price["price_rules"]["cache_write_1h_price"].is_number();
    let overrides = previous.param_override.clone();
    let unbounded = unbounded_native(previous, &q, "chat");
    let requirements = requirements.clone();
    let tracked = track.then(|| ticket.clone());
    let (route, slot, token, rest, lookup) = app
        .db
        .run(move |c| {
            with_route_catalog(c, None, |tx, catalog| {
                let who = Identity::load(tx, &q, &worker)?;
                if owner != (who.uid, who.kid, int(&who.group["id"])) {
                    return Err(Error::conflict("请求身份或分组已改变"));
                }
                let model = required(&q.body, "model")?;
                check_model(tx, &who, model)?;
                let hint = cache_session_key(&q, &who);
                let key = crate::sha256_hex(format!("{hint}:{model}"));
                let mut choices = requirements.candidates(
                    tx,
                    &worker,
                    &q,
                    RouteFor::User(&who.group, Some(&key)),
                    "chat",
                    catalog,
                )?;
                choices.retain(|r| {
                    remaining.contains(&scheduler::Target::from(r))
                        && unbounded_native(r, &q, "chat") == unbounded
                        && same_budget(&overrides, &r.param_override, check_ttl.then_some(&*q))
                });
                if choices.is_empty() {
                    return Err(no_route());
                }
                prefer_cache_session(&mut choices, &hint, None, Some(model));
                worker.scheduler.order(&worker, &mut choices, key, None)?;
                let (route, slot, token) = choose_and_claim(tx, &worker, choices)?;
                let lookup = if let Some(ticket) = &tracked {
                    worker.stored_chat.bind(tx, ticket, &route, &q.body, true)?
                } else {
                    None
                };
                // A disconnect while waiting for the database must
                // roll back the lease and provisional account RPM.
                if client.is_closed() {
                    return Err(Error::bad("客户端已断开"));
                }
                remaining.remove(&scheduler::Target::from(&route));
                Ok((route, slot, token, remaining, lookup))
            })
        })
        .await?;
    // The blocking transaction may have committed just before disconnect.
    // Release its lease without starting or counting a second attempt.
    if request.client.is_closed() {
        channels::release_probe(app, route.name, token).await;
        return Err(Error::bad("客户端已断开"));
    }
    *pending = rest;
    Ok((route, slot, token, lookup))
}

// Only translate known provider codes. A free-form message may echo the
// prompt, credentials or account details, even in an otherwise valid reply.
fn provider_reason(error: &Value) -> Option<&'static str> {
    [&error["code"], &error["type"]]
        .into_iter()
        .find_map(|v| match text(v) {
            "context_length_exceeded" | "prompt_too_long" => Some("输入超出模型上下文长度限制"),
            "model_not_found" => Some("上游找不到所选模型"),
            "content_filter" | "content_policy_violation" => Some("上游内容审核未通过"),
            "insufficient_quota" | "billing_hard_limit_reached" => Some("上游账号额度不足"),
            "rate_limit_exceeded" | "rate_limit_error" => Some("上游请求频率超限"),
            "invalid_api_key" | "authentication_error" => Some("上游身份验证失败"),
            "permission_denied" | "permission_error" => Some("上游拒绝访问该资源"),
            "overloaded_error" => Some("上游服务过载"),
            "invalid_request_error" => Some("上游拒绝请求参数"),
            _ => None,
        })
}
fn provider_error(error: Error, detail: &Value) -> Error {
    match provider_reason(detail) {
        Some(reason) => error.with_log_reason(reason),
        None => error,
    }
}
fn in_band_error(error: Error, detail: &Value) -> Error {
    let error = provider_error(error, detail);
    let fault = [&detail["code"], &detail["type"], &detail["status"]]
        .into_iter()
        .any(|v| {
            matches!(
                text(v),
                "server_error" | "internal_server_error" | "overloaded_error"
            ) || (500..600).contains(&int(v))
        });
    error.with_in_band_channel_fault(fault)
}
pub async fn http_failure(res: reqwest::Response, error: Error) -> Error {
    let mut error = error.with_upstream_http_status(res.status());
    let status = res.status().as_u16();
    if status == 429 {
        error = error.with_retry_until(cooldown::from_headers(res.headers(), now()));
    }
    let Ok(Ok(raw)) = tokio::time::timeout(
        Duration::from_millis(200),
        outbound::read_response_limit(res, 32 * 1024),
    )
    .await
    else {
        return error;
    };
    if let Ok(body) = serde_json::from_slice::<Value>(&raw) {
        if status == 429 && error.retry_until().is_none() {
            error = error.with_retry_until(cooldown::from_body(&body, now()));
        }
        if let Some(reason) = provider_reason(&body["error"]) {
            return error.with_log_reason(format!("上游返回 HTTP {status}，{reason}"));
        }
    }
    error
}
async fn native_chat_request(app: &App, r: &Route, body: &Value) -> Result<reqwest::Response> {
    let client = proxies::client(app, &r.proxy)?;
    r.check_dispatch().await?;
    if r.provider == "anthropic-messages" {
        return anthropic::send(client, r, body).await;
    }
    let model = channels::gemini_model(&r.mapped)?;
    let stream = body["stream"] == true;
    let action = if stream {
        "streamGenerateContent"
    } else {
        "generateContent"
    };
    let mut url = outbound::base(&r.base)?;
    url.path_segments_mut()
        .map_err(|_| Error::bad("Gemini 上游地址无效"))?
        .pop_if_empty()
        .push("models")
        .push(&format!("{model}:{action}"));
    if stream {
        url.query_pairs_mut().append_pair("alt", "sse");
    }
    let request = client
        .post(url)
        .header("x-goog-api-key", &r.secret)
        .timeout(Duration::from_secs(r.timeout))
        .json(&gemini::payload(body)?);
    let request = channels::with_native_headers(request, &r.headers)?;
    let response = r
        .send_request(request)
        .await
        .map_err(|_| Error::upstream("Gemini 上游不可用"))?;
    if !response.status().is_success() {
        let error = Error::new(response.status(), "Gemini 请求失败".into());
        return Err(http_failure(response, error).await);
    }
    // The adapter emits a synthetic Chat response. Keep the operation and
    // request ID without retaining the tenant's prefix or mapped model.
    let mut trace = UpstreamTrace::from_response(&response);
    trace.endpoint = Some(format!("/models/{{model}}:{action}"));
    let mut chat = gemini::convert(response, &r.mapped, stream).await?;
    chat.extensions_mut().insert(trace);
    Ok(chat)
}

async fn plugin(
    app: &App,
    r: &Route,
    body: &Value,
    renewal: Option<market::Renewal>,
) -> Result<reqwest::Response> {
    market::send(
        app,
        market::Request {
            id: &r.provider,
            channel: &r.name,
            base: &r.base,
            aid: r.aid,
            secret: &r.secret,
            sealed: r.sealed,
            renewal,
            body,
            timeout: r.timeout,
        },
        r,
    )
    .await
}
fn stream_required(status: u16, body: &[u8]) -> bool {
    if status != 400 && status != 422 {
        return false;
    }
    let Ok(v) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    let code = text(&v["error"]["code"]).to_ascii_lowercase();
    let message = text(&v["error"]["message"]).to_ascii_lowercase();
    // "upstream is required" describes a different problem. A substring
    // match there would submit the request a second time without cause.
    let explicit = |s: &str, phrase: &str| {
        let boundary = |c: char| !c.is_ascii_alphanumeric() && c != '_';
        s.match_indices(phrase).any(|(i, _)| {
            s[..i].chars().next_back().is_none_or(boundary)
                && s[i + phrase.len()..].chars().next().is_none_or(boundary)
        })
    };
    ["stream_required", "stream required"]
        .iter()
        .any(|phrase| explicit(&code, phrase))
        || [
            "stream_required",
            "stream is required",
            "stream must be true",
            "streaming is required",
        ]
        .iter()
        .any(|phrase| explicit(&message, phrase))
}

enum Upload<'a> {
    Audio(&'a audio::Upload),
    ImageEdit(&'a image_edit::Upload),
}

// A stream-required retry reuses the dispatched account's permit, RPM and
// hold. Look up its current eligibility without claiming another candidate.
fn retry_route_available(
    tx: &Connection,
    app: &App,
    route: &Route,
    model: &str,
    audience: RouteFor<'_>,
    online_only: bool,
) -> Result<bool> {
    let mut target = channels::load_for_probe(tx, &route.name)?;
    if target.channel["plugin_blocked"] == true {
        return Ok(false);
    }
    if !online_only {
        // Explicit admin tests can include an offline channel.
        target.channel["disabled"] = json!(false);
    }
    let mut found = false;
    visit_routes(tx, audience, model, "chat", [target.channel], |current| {
        found = current.aid == route.aid
            && current.injected == route.injected
            && current.identity == route.identity
            && current.secret == route.secret
            && current.provider == route.provider
            && current.mapped == route.mapped
            && current.url == route.url
            && current.proxy == route.proxy
            && current.headers == route.headers
            && current.param_override == route.param_override
            && current.responses_upstream == route.responses_upstream
            && current.timeout == route.timeout
            && current.shared == route.shared
            && current.multiplier == route.multiplier
            && app.scheduler.injected_ready(&current);
        !found
    })?;
    Ok(found)
}

struct LiveAttempt<'a> {
    request: &'a Invocation,
    ticket: &'a Ticket,
    probe_token: Option<&'a str>,
    check_after_queue: bool,
}

impl LiveAttempt<'_> {
    async fn can_retry(&self, app: &App, route: &Route) -> Result<bool> {
        if self.request.client.is_closed() {
            return Ok(false);
        }
        let route = route.clone();
        let worker = app.clone();
        let call = self.request.call.clone();
        let owner = (
            self.ticket.uid,
            self.ticket.kid,
            int(&self.ticket.group["id"]),
        );
        let token = self.probe_token.map(str::to_owned);
        let allowed = app
            .db
            .run(move |c| {
                read_snapshot(c, |tx| {
                    let who = Identity::load(tx, &call, &worker)?;
                    if owner != (who.uid, who.kid, int(&who.group["id"])) {
                        return Ok(false);
                    }
                    let model = required(&call.body, "model")?;
                    check_model(tx, &who, model)?;
                    if channels::circuit_enabled(tx)? {
                        let state = &channels::circuits(tx)?[&route.name];
                        let at = now();
                        // A half-open lease belongs to one in-flight attempt.
                        let owns_lease = token.is_some()
                            && token.as_deref() == state["probe_token"].as_str()
                            && at >= int(&state["open_until"])
                            && at - int(&state["probe_claimed_at"]) < channels::CIRCUIT_PROBE_LEASE;
                        if !owns_lease
                            && channels::circuit_gate(state, at) != channels::CircuitGate::Allow
                        {
                            return Ok(false);
                        }
                    }
                    retry_route_available(
                        tx,
                        &worker,
                        &route,
                        model,
                        RouteFor::User(&who.group, None),
                        true,
                    )
                })
            })
            .await;
        if !matches!(allowed, Ok(true)) || self.request.client.is_closed() {
            return Ok(false);
        }
        // The account eligibility read may itself have waited for a connection.
        self.ticket.recheck_meter(app).await?;
        Ok(!self.request.client.is_closed())
    }
}

// Share the exact transport and bounded stream-required retry with admin
// probes. A different HTTP status is handled by the ordinary routing path.
async fn compatible_request<F: Future<Output = Result<bool>>, C: Future<Output = ()>>(
    app: &App,
    route: &Route,
    url: &str,
    mut payload: Value,
    upload: Option<Upload<'_>>,
    stream_retry: Option<(F, C)>,
    limit: usize,
) -> Result<reqwest::Response> {
    let client = route_client(app, route).await?;
    let build = |body: &Value| {
        let req = client
            .post(url)
            .bearer_auth(&route.secret)
            .timeout(Duration::from_secs(route.timeout));
        let req = match &upload {
            Some(Upload::Audio(audio)) => req.multipart(audio.form(&route.mapped)?),
            Some(Upload::ImageEdit(edit)) => req.multipart(edit.form(&route.mapped, body)?),
            None => req.json(body),
        };
        channels::with_headers(req, &route.headers)
    };
    let failure = |e: reqwest::Error| {
        Error::upstream(if e.is_timeout() {
            "上游请求超时"
        } else {
            "无法连接上游"
        })
    };
    if route.shared {
        route.check_dispatch().await?;
    }
    let res = route
        .send_request(build(&payload)?)
        .await
        .map_err(failure)?;
    let status = res.status();
    if payload["stream"] == true || !matches!(status.as_u16(), 400 | 422) {
        return Ok(res);
    }
    let Some((recheck, disconnected)) = stream_retry else {
        return Ok(res);
    };
    let trace = UpstreamTrace::from_response(&res);
    // The upstream has already rejected this attempt. Its error body is
    // needed only to decide whether an attached client can retry.
    let raw = tokio::select! {
        biased;
        _ = disconnected => Vec::new(),
        body = outbound::read_response_limit(res, 64 * 1024) => body.unwrap_or_default(),
    };
    if !stream_required(status.as_u16(), &raw) || !recheck.await? {
        // The original response is gone. Preserve the upstream status
        // without retaining or reflecting any provider credentials.
        return Ok(axum::http::Response::builder()
            .status(status)
            .extension(trace)
            .body(reqwest::Body::from(raw))
            .unwrap()
            .into());
    }
    payload["stream"] = json!(true);
    if !payload["stream_options"].is_object() {
        payload["stream_options"] = json!({});
    }
    payload["stream_options"]["include_usage"] = json!(true);
    let res = route
        .send_request(build(&payload)?)
        .await
        .map_err(failure)?;
    if !res.status().is_success() {
        return Ok(res);
    }
    let mut trace = UpstreamTrace::from_response(&res);
    trace.retry_usage = usage::Trace::for_route(route);
    let reply = codex::collect_chat(
        res,
        limit,
        payload["n"].as_u64().unwrap_or(1),
        trace.retry_usage.as_mut(),
    )
    .await?;
    Ok(axum::http::Response::builder()
        .extension(trace)
        .header("content-type", "application/json")
        .body(reqwest::Body::from(reply.to_string()))
        .unwrap()
        .into())
}

fn cache_session_key(call: &Call, who: &Identity) -> String {
    let hint = call.body["prompt_cache_key"]
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .or_else(|| {
            ["session_id", "x-session-id", "x-codex-session-id"]
                .iter()
                .map(|name| call.header(name).trim())
                .find(|value| !value.is_empty())
        })
        .unwrap_or_default();
    // Reuse the authenticated Responses scope even when the client supplies a shared hint.
    crate::sha256_hex(format!("{}:{hint}", responses::scope(call, who)))
}

fn codex_cache_session(route: &Route, session: &str) -> String {
    crate::sha256_hex(format!("{}:{session}", route.aid))
}

fn prefer_cache_session(
    choices: &mut [Route],
    session: &str,
    preferred: Option<i64>,
    chat_model: Option<&str>,
) {
    // routes() already orders channels and account priorities. Only break ties within a tier.
    for tier in
        choices.chunk_by_mut(|a, b| a.name == b.name && a.account_priority == b.account_priority)
    {
        if tier[0].provider == "gpt" {
            for route in tier.iter_mut() {
                route.codex_session = codex_cache_session(route, session);
            }
            tier.sort_by(|a, b| b.codex_session.cmp(&a.codex_session));
        } else if let Some(model) = chat_model
            && tier.len() > 1
            && (tier[0].provider == "openai" || tier[0].native_chat())
        {
            // Rendezvous hashing keeps the preferred account and the fallback order
            // stable across last_used_at changes, without storing any prompt data.
            tier.sort_by_cached_key(|r| {
                Reverse(crate::sha256_hex(format!("{}:{session}:{model}", r.aid)))
            });
        }
    }
    // A previous_response_id can only continue on its original account.
    if let Some(id) = preferred {
        choices.sort_by_key(|r| r.aid != id);
    }
}

// Never expose a configured host, tenant prefix, credentials or query string.
// Synthetic responses have no observable upstream path or request ID.
#[derive(Clone, Default)]
struct UpstreamTrace {
    endpoint: Option<String>,
    id: Option<String>,
    retry_usage: Option<usage::Trace>,
    cache_writes: usage::CacheWrites,
}
impl UpstreamTrace {
    fn from_response(res: &reqwest::Response) -> Self {
        if let Some(trace) = res.extensions().get::<Self>() {
            return trace.clone();
        }
        let path = res.url().path().trim_end_matches('/');
        let endpoint = [
            "/chat/completions",
            "/responses/compact",
            "/responses",
            "/messages",
            "/embeddings",
            "/images/generations",
            "/images/edits",
            "/audio/speech",
            "/audio/transcriptions",
            "/videos/generations",
            "/predictions",
        ]
        .iter()
        .find_map(|suffix| {
            let prefix = path.strip_suffix(suffix)?;
            let version = ["/backend-api/codex", "/v1beta", "/v1", "/v2"]
                .into_iter()
                .find(|v| prefix.ends_with(v))
                .unwrap_or("");
            Some(format!("{version}{suffix}"))
        });
        let id = [
            "x-request-id",
            "request-id",
            "x-amzn-requestid",
            "x-ms-request-id",
        ]
        .into_iter()
        .filter_map(|key| res.headers().get(key)?.to_str().ok())
        .find(|s| valid_upstream_id(s))
        .map(str::to_owned);
        Self {
            endpoint,
            id,
            retry_usage: None,
            cache_writes: usage::CacheWrites::from_headers(res.headers()),
        }
    }
}

async fn send_attempt(
    app: &App,
    route: &mut Route,
    live: LiveAttempt<'_>,
    image_edit: Option<&image_edit::Upload>,
    wire: Wire,
    kind: &str,
    mut attempt: Value,
) -> Result<reqwest::Response> {
    let cx = &live.request.call;
    app.admit_growth()?;
    if route.shared
        || route.provider == "gpt"
        || route.provider.starts_with("site-")
        || route.provider.starts_with("mp-")
    {
        route.dispatch = Some(Arc::new(Dispatch {
            app: app.clone(),
            ticket: live.ticket.clone(),
            client: live.request.client.clone(),
        }));
    } else if live.check_after_queue {
        // Rebooking and selecting a replacement account can both wait on
        // the write lock after the last successful fallback probe.
        tokio::select! {
            biased;
            _ = live.request.client.closed() => return Err(Error::bad("客户端已断开").with_code("dispatch_cancelled")),
            result = live.ticket.recheck_meter(app) => result?,
        }
    }
    if route.provider.starts_with("site-") {
        if image_edit.is_some() {
            return Err(Error::bad("当前上游渠道不支持图生图"));
        }
        if !route.injected {
            route.mounted_renewal = Some(Default::default());
        }
        return edition::current()
            .channels
            .ok_or_else(Error::missing)?
            .send(app, route, &attempt)
            .await;
    }
    if route.provider == "gpt" {
        if image_edit.is_some() {
            return Err(Error::bad("当前上游渠道不支持图生图"));
        }
        return codex::start(
            app,
            route,
            &attempt,
            (wire == Wire::Responses || kind == "compact").then_some(&attempt),
            kind == "compact",
            &route.codex_session,
            cx.upstream_ws.as_ref(),
        )
        .await;
    }
    if route.native_chat() {
        return native_chat_request(app, route, &attempt).await;
    }
    if route.provider.starts_with("mp-") {
        if image_edit.is_some() {
            return Err(Error::bad("当前上游渠道不支持图生图"));
        }
        let renewal = route.sealed.then(|| market::Renewal::new(None));
        let result = plugin(app, route, &attempt, renewal.clone()).await;
        // A retry has its own route. Apply this rejection only to the
        // credential used by the current attempt, even after a refresh.
        if let Some(secret) = renewal.and_then(|v| v.for_result(result.is_ok())) {
            route.secret = secret;
        }
        return result;
    }
    if route.responses_upstream {
        attempt = if wire == Wire::Responses {
            codex::raw_responses_request(attempt)
        } else {
            codex::responses_request(&attempt)?
        };
    }
    let url = if image_edit.is_some() {
        image_edit::edit_url(&route.url, &route.base)
    } else {
        route.url.clone()
    };
    let upload = cx
        .audio
        .as_ref()
        .map(Upload::Audio)
        .or_else(|| image_edit.map(Upload::ImageEdit));
    compatible_request(
        app,
        route,
        &url,
        attempt,
        upload,
        (kind == "chat" && !route.responses_upstream)
            .then(|| (live.can_retry(app, route), live.request.client.closed())),
        64 * 1024 * 1024,
    )
    .await
}

// The native WebSocket and compact transports omit the output limit. A
// request without a positive client or channel limit is also unbounded.
// Re-evaluate this for each retry before allowing it to reuse the same hold.
fn unbounded_native(route: &Route, cx: &Call, kind: &str) -> bool {
    route.provider == "gpt"
        && (kind == "compact"
            || cx.upstream_ws.is_some()
            || channels::output_cap(&cx.body).is_none()
                && channels::output_cap(&route.param_override).is_none())
}

// Select the same top-level options as Ticket::reserve, before translating
// between the Messages and Chat/Responses spellings.
fn cache_ttl(cx: &Call, overrides: &Value) -> Option<&'static str> {
    let mut options = json!({});
    for key in ["prompt_cache_options", "cache_control"] {
        if let Some(value) = overrides.get(key).or_else(|| cx.body.get(key)) {
            options[key] = value.clone();
        }
    }
    pricing::cache_write_ttl(&options, &cx.path)
}

// Resolve aliases before merging: a channel override in either spelling
// takes precedence over both client fields. An explicit null clears it.
fn requested_effort<'a>(cx: &'a Call, overrides: &'a Value) -> Option<&'a Value> {
    let native = cx.path.ends_with("/responses") || cx.path.ends_with("/responses/compact");
    if !native && !matches!(cx.path.as_str(), "/v1/chat/completions" | "/v1/messages") {
        return None;
    }
    let pick = |body: &'a Value| {
        let flat = body.get("reasoning_effort");
        let nested = body["reasoning"].get("effort");
        let (first, second) = if native {
            (nested, flat)
        } else {
            (flat, nested)
        };
        first.filter(|v| !v.is_null()).or(second).or(first)
    };
    pick(overrides)
        .or_else(|| overrides.get("reasoning").filter(|v| v.is_null()))
        .or_else(|| pick(&cx.body))
}

fn apply_effort(body: &mut Value, effort: Option<&Value>, raw_responses: bool) {
    let Some(effort) = effort else { return };
    if raw_responses || body["reasoning"].is_object() {
        if effort.is_null() {
            if let Some(options) = body["reasoning"].as_object_mut() {
                options.remove("effort");
            }
        } else if body["reasoning"].is_null() || body["reasoning"].is_object() {
            body["reasoning"]["effort"] = effort.clone();
        }
    }
    if raw_responses || effort.is_null() {
        if let Some(fields) = body.as_object_mut() {
            fields.remove("reasoning_effort");
        }
    } else {
        body["reasoning_effort"] = effort.clone();
    }
}

fn forward_cache_ttl(attempt: &mut Value, messages: bool, ttl: &str) {
    let (key, other) = if messages {
        ("cache_control", "prompt_cache_options")
    } else {
        ("prompt_cache_options", "cache_control")
    };
    if let Some(fields) = attempt.as_object_mut() {
        fields.remove(other);
    }
    if !attempt[key].is_object() {
        attempt[key] = if messages {
            json!({"type":"ephemeral"})
        } else {
            json!({"mode":"implicit"})
        };
    }
    attempt[key]["ttl"] = json!(ttl);
}

// A retry uses the same hold. Reuse it only when the override preserves
// the inputs, output allowance and price dimensions reserved at admission.
fn same_budget(a: &Value, b: &Value, cache_request: Option<&Call>) -> bool {
    a == b
        || cache_request
            .is_none_or(|cx| cache_ttl(cx, a).unwrap_or("5m") == cache_ttl(cx, b).unwrap_or("5m"))
            // Explicit null clears a client's declaration, omission preserves it.
            && wallet::INPUT_FIELDS
                .into_iter()
                .chain(channels::TOKEN_CAPS)
                .chain(["reasoning_effort", "reasoning", "size"])
                .all(|k| a.get(k) == b.get(k))
}

struct Invocation {
    call: Arc<Call>,
    reserved: bool,
    client: tokio::sync::watch::Sender<()>,
    task: tokio::sync::watch::Receiver<bool>,
}

enum Booking<T> {
    Ready(T),
    Wait(scheduler::Waiter),
    CheckStorage,
}

fn dispatch_blocked(error: &Error) -> bool {
    matches!(
        error.code(),
        Some("meter_unavailable" | "storage_capacity" | "dispatch_cancelled")
    )
}

async fn forward(
    app: App,
    request: &mut Invocation,
    kind: &'static str,
    rid: String,
) -> Result<Response> {
    let cx = Arc::get_mut(&mut request.call).ok_or_else(Error::internal)?;
    if kind == "compact" && !cx.body["input"].is_array() && !cx.body["input"].is_string() {
        return Err(Error::bad("缺少 input"));
    }
    if kind == "embeddings" {
        let i = &cx.body["input"];
        if !(i.as_str().is_some_and(|s| !s.is_empty())
            || i.as_array().is_some_and(|a| !a.is_empty()))
        {
            return Err(Error::bad("input 不能为空"));
        }
    }
    if !cx.body["stream"].is_null()
        && (!cx.body["stream"].is_boolean() || cx.body["stream"] == true && kind != "chat")
    {
        return Err(Error::bad("stream 参数无效"));
    }
    required(&cx.body, "model")?;
    let wire = Wire::for_path(&cx.path);
    if kind == "chat" && wire != Wire::Chat && int(&cx.body["n"]) > 1 {
        return Err(Error::bad("多份回答仅支持 Chat Completions 接口"));
    }
    let mut continuation = if wire == Wire::Responses || kind == "compact" {
        Some(responses::prepare(&app, cx).await?)
    } else {
        None
    };
    let scope = continuation
        .as_ref()
        .map(|v| (v.scope.clone(), v.preferred));
    // A middleware or channel override cannot grant storage consent.
    let requested_lookup = app.stored_chat.enabled()
        && kind == "chat"
        && cx.path == "/v1/chat/completions"
        && stored_chat::accepts_marker(&cx.body);
    let mut hooks = if wire == Wire::Chat && kind == "chat" {
        market::hooks::before(&app, cx).await?
    } else {
        vec![]
    };
    let track = requested_lookup && hooks.is_empty() && stored_chat::accepts_marker(&cx.body);
    // Zero means no requested ceiling. Drop it before translation so it
    // cannot replace a positive alias or become a literal upstream limit.
    if matches!(kind, "chat" | "compact")
        && let Some(fields) = cx.body.as_object_mut()
    {
        for key in channels::TOKEN_CAPS {
            if fields
                .get(key)
                .is_some_and(|v| v.is_null() || v.as_i64() == Some(0))
            {
                fields.remove(key);
            }
        }
    }
    let (body, translation_error) = match wire.request(&cx.body) {
        Ok(v) => (v, None),
        Err(e)
            if wire == Wire::Responses
                && (cx.body["input"].is_array() || cx.body["input"].is_string()) =>
        {
            (json!({"stream":cx.body["stream"]==true}), Some(e))
        }
        Err(e) => return Err(e),
    };
    if translation_error.is_none()
        && kind == "chat"
        && !body["messages"].as_array().is_some_and(|a| !a.is_empty())
    {
        return Err(Error::bad("messages 不能为空"));
    }
    let needs_tools = cx.body["tools"].as_array().is_some_and(|v| !v.is_empty())
        || cx.body["tool_choice"].is_object()
        || kind == "chat" && protocol::needs_tool_history(&body);
    let image_edit = cx.image_edit.take();
    let history = if translation_error.is_some() {
        &cx.body
    } else {
        &body
    };
    let requirements = RouteRequirements {
        is_image_edit: image_edit.is_some(),
        needs_tools,
        gemini_history: kind == "chat" && protocol::has_gemini_history(history),
        gemini_tools: needs_tools && gemini::tools_compatible(&body),
        translation_error,
        legacy_functions: kind == "chat" && wire == Wire::Chat && protocol::legacy_functions(&body),
    };
    let admission = requirements.clone();
    // Count the same system message, tool arguments and tool results as
    // /v1/messages/count_tokens. Keep the original body for rates and caps.
    let body = Arc::new(body);
    let messages = (wire == Wire::Messages).then(|| body.clone());
    let cx = request.call.clone();
    let q = cx.clone();
    let worker = app.clone();
    // The caller owns the sole receiver. A blocking reservation cannot be
    // aborted from outside: its transaction may already have committed.
    let client = request.client.clone();
    let connected = move || {
        if client.is_closed() {
            return Err(Error::bad("客户端已断开"));
        }
        Ok(())
    };
    // Ordinary calls still use one blocking task. A blocking audit or a busy
    // conversation yields the connection before waiting and rechecks admission.
    let (check, mut next, mut reserve) = app
        .db
        .reserve(move |c| {
            connected()?;
            let who = Identity::load(c, &q, &worker)?;
            if let Some((expected, _)) = &scope {
                responses::check(&q, &who, expected)?;
            }
            check_model(c, &who, required(&q.body, "model")?)?;
            let check = guard::prepare(&worker, c, &who, &q, &rid)?;
            let payer = if who.team.is_null() { who.uid } else { 0 };
            let mut first = true;
            let mut counted_user = None;
            let mut reserve = move |c: &Connection, may_wait: bool, fallback: bool| {
                connected()?;
                if first {
                    who.renew_bound(c)?;
                    first = false;
                }
                let mut empty = false;
                let mut check_storage = false;
                let result = with_route_catalog(c, Some(payer), |tx, catalog| {
                    connected()?;
                    worker.admit_growth()?;
                    let who = Identity::load(tx, &q, &worker)?;
                    if tx.is_postgres() && payer > 0 && (payer != who.uid || !who.team.is_null()) {
                        return Err(Error::conflict("密钥所属账户已改变"));
                    }
                    let model = required(&q.body, "model")?;
                    check_model(tx, &who, model)?;
                    let conversation = matches!(kind, "chat" | "compact").then(|| {
                        let hint = cache_session_key(&q, &who);
                        let key = crate::sha256_hex(format!("{hint}:{model}"));
                        (hint, key)
                    });
                    let mut choices = admission
                        .candidates(
                            tx,
                            &worker,
                            &q,
                            RouteFor::User(
                                &who.group,
                                conversation.as_ref().map(|(_, k)| k.as_str()),
                            ),
                            kind,
                            catalog,
                        )
                        .inspect_err(|e| empty = e.0 == StatusCode::SERVICE_UNAVAILABLE)?;
                    let preferred = if let Some((expected, preferred)) = &scope {
                        responses::check(&q, &who, expected)?;
                        *preferred
                    } else {
                        None
                    };
                    // Keep eligibility errors (including unavailable routes)
                    // ahead of replay detection. Check under the same payer
                    // lock as Ticket::reserve, before consuming slots or RPM.
                    if who.uid > 0 && wallet::request_exists(tx, who.uid, &rid)? {
                        return Err(Error::duplicate_request());
                    }
                    let mut session =
                        if let Some((hint, key)) = conversation.filter(|_| !choices.is_empty()) {
                            prefer_cache_session(
                                &mut choices,
                                &hint,
                                preferred,
                                (kind == "chat").then_some(model),
                            );
                            Some(
                                worker
                                    .scheduler
                                    .order(&worker, &mut choices, key, preferred)?,
                            )
                        } else {
                            None
                        };
                    let permit = Permit::acquire(&worker, format!("user:{}", who.uid), who.limit)
                        .map_err(|e| e.with_log_reason("已达到用户并发上限"))?;
                    let pinned = session.as_ref().is_some_and(scheduler::Session::pinned);
                    if pinned
                        && may_wait
                        && let Some(waiter) = worker.scheduler.wait_if_busy(&worker, &choices[0])?
                    {
                        return Ok(Booking::Wait(waiter));
                    }
                    connected()?;
                    // The storage fallback re-enters admission for the same
                    // logical request. It must not consume a second user hit.
                    if counted_user != Some(who.uid) {
                        throttle(&worker, format!("rpm:{}", who.uid), who.rpm)
                            .map_err(|e| e.with_log_reason("已达到用户每分钟请求上限"))?;
                        counted_user = Some(who.uid);
                    }
                    // A busy candidate can become available during another
                    // attempt. Keep only original identities, never stale routes.
                    let mut pending = if kind == "chat" && choices.len() > 1 {
                        choices.iter().map(scheduler::Target::from).collect()
                    } else {
                        std::collections::HashSet::new()
                    };
                    let (route, slot, probe_token) = choose_and_claim(tx, &worker, choices)?;
                    if !pending.is_empty() {
                        pending.remove(&scheduler::Target::from(&route));
                    }
                    let override_params = route
                        .param_override
                        .as_object()
                        .is_some_and(|o| !o.is_empty())
                        && q.audio.is_none();
                    let mut adjusted;
                    let effort = requested_effort(&q, &route.param_override);
                    let final_body = if override_params || effort.is_some() {
                        adjusted = q.body.clone();
                        if override_params {
                            channels::apply_param_override(&mut adjusted, &route.param_override);
                        }
                        apply_effort(&mut adjusted, effort, false);
                        &adjusted
                    } else {
                        &q.body
                    };
                    let mut translated;
                    let input_body = match messages.as_deref() {
                        Some(body) if override_params => {
                            translated = body.clone();
                            channels::apply_param_override(&mut translated, &route.param_override);
                            &translated
                        }
                        Some(body) => body,
                        None => final_body,
                    };
                    connected()?;
                    let t = Ticket::reserve(
                        tx,
                        &q,
                        &who,
                        wallet::BillableRequest {
                            final_body,
                            input: wallet::estimate_input(input_body),
                            kind,
                            unbounded_native: unbounded_native(&route, &q, kind),
                        },
                        rid.clone(),
                    )?;
                    if !fallback && t.probe_pending(tx).is_err() {
                        check_storage = true;
                        return Err(wallet::meter_unavailable());
                    }
                    if let Some(s) = &mut session
                        && t.uid > 0
                        && t.group["billing_policy"] == "balance"
                        && t.price["billing_mode"] == "token"
                    {
                        s.subsidy = wallet::subsidy::policy(tx)?;
                    }
                    let lookup = if track
                        && !session
                            .as_ref()
                            .is_some_and(scheduler::Session::may_subsidize)
                    {
                        worker.stored_chat.bind(tx, &t, &route, &q.body, false)?
                    } else {
                        None
                    };
                    connected()?;
                    Ok(Booking::Ready((
                        t,
                        fallback,
                        permit,
                        pending,
                        route,
                        slot,
                        probe_token,
                        session,
                        lookup,
                    )))
                });
                // A failed pending write invalidates this entire booking.
                // Roll it back before probing either disk or awaiting HTTP.
                if check_storage {
                    return Ok(Booking::CheckStorage);
                }
                if empty && worker.alerts.target.is_some() {
                    let model = text(&q.body["model"]);
                    worker.alert(
                        "pool.empty",
                        model,
                        "无可用上游账号",
                        &format!("请检查模型 {model} 的渠道与号池"),
                        json!({"model":model}),
                    );
                }
                result
            };
            let next = if check.is_none() {
                Some(reserve(c, true, false)?)
            } else {
                None
            };
            Ok((check, next, reserve))
        })
        .await?;
    if let Some(job) = check {
        tokio::select! {
            biased;
            _ = request.client.closed() => return Err(Error::bad("客户端已断开")),
            result = guard::inspect(&app, job) => result?,
        }
    }
    let started = Instant::now();
    let deadline = tokio::time::Instant::now() + scheduler::WAIT;
    let mut fallback = false;
    let (
        ticket,
        rebooked,
        permit,
        mut pending,
        mut route,
        mut slot,
        mut probe_token,
        mut session,
        mut lookup,
    ) = loop {
        let step = if let Some(step) = next.take() {
            step
        } else {
            let checked = std::mem::take(&mut fallback);
            let (step, retry) = app
                .db
                .reserve(move |c| {
                    let step = reserve(c, tokio::time::Instant::now() < deadline, checked)?;
                    Ok((step, reserve))
                })
                .await?;
            reserve = retry;
            step
        };
        match step {
            Booking::Ready(ready) => break ready,
            Booking::CheckStorage => {
                tokio::select! {
                    biased;
                    _ = request.client.closed() => return Err(Error::bad("客户端已断开")),
                    result = app.meters.probe_fallback() => result?,
                }
                fallback = true;
            }
            Booking::Wait(mut waiter) => tokio::select! {
                biased;
                _ = request.client.closed() => return Err(Error::bad("客户端已断开")),
                _ = tokio::time::timeout_at(deadline, &mut waiter.rx) => {}
            },
        }
    };
    // From here on only the ticket can publish usage, including on settlement retry.
    request.reserved = true;
    // A blocking commit can outlive the caller. Keep the request ID reserved
    // but release the unused hold and probe before counting an account hit.
    if request.client.is_closed() {
        let released = ticket.release_before_dispatch(&app.db).await;
        channels::release_probe(&app, route.name, probe_token).await;
        released?;
        return Err(Error::bad("客户端已断开"));
    }
    const MAX_ATTEMPTS: usize = 5;
    let mut attempts = Vec::new();
    let mut upstream_failure = false;
    let mut trace;
    let mut upstream_deadline;
    let response = loop {
        let mut attempt =
            if (route.responses_upstream || route.provider == "gpt") && wire == Wire::Responses {
                cx.body.clone()
            } else {
                (*body).clone()
            };
        if cx.session_uid.is_some() {
            for field in ["api_key_id", "project_id", "request_id", "subscription_id"] {
                if let Some(obj) = attempt.as_object_mut() {
                    obj.remove(field);
                }
            }
        }
        if ticket.stream
            && !route.responses_upstream
            && !(route.provider == "gpt" && wire == Wire::Responses)
            && (attempt["stream_options"].is_null() || attempt["stream_options"].is_object())
            && attempt["stream_options"].get("include_usage").is_none()
        {
            attempt["stream_options"]["include_usage"] = json!(true);
        }
        attempt["model"] = json!(route.mapped);
        channels::apply_param_override(&mut attempt, &route.param_override);
        apply_effort(
            &mut attempt,
            requested_effort(&cx, &route.param_override),
            kind == "compact"
                || wire == Wire::Responses && (route.responses_upstream || route.provider == "gpt"),
        );
        if let Some(nonce) = &lookup {
            attempt["metadata"][stored_chat::MARKER] = json!(nonce);
        }
        if let Some(ttl) = ticket.price["_dimensions"]["cache_write_requested_ttl"].as_str() {
            forward_cache_ttl(&mut attempt, route.provider == "anthropic-messages", ttl);
        }
        // Queueing and prior rejected attempts do not consume this route's
        // timeout. Disconnecting must not grant it a fresh timeout either.
        upstream_deadline = tokio::time::Instant::now() + Duration::from_secs(route.timeout);
        let result = send_attempt(
            &app,
            &mut route,
            LiveAttempt {
                request,
                ticket: &ticket,
                probe_token: probe_token.as_deref(),
                check_after_queue: rebooked || !attempts.is_empty(),
            },
            image_edit.as_ref(),
            wire,
            kind,
            attempt,
        )
        .await;
        if let Err(error) = &result
            && dispatch_blocked(error)
        {
            // No model dispatch on this attempt. In particular a local 503
            // must not open the provider circuit or trigger another attempt.
            channels::release_probe(&app, route.name, probe_token).await;
            ticket.release_before_dispatch(&app.db).await?;
            return Err(error.clone());
        }
        trace = result
            .as_ref()
            .map(UpstreamTrace::from_response)
            .unwrap_or_default();
        let (status, error, failed_response) = match result {
            Ok(r) if r.status().is_success() => break Ok(r),
            Ok(r) if r.status() == StatusCode::TOO_MANY_REQUESTS => (
                429,
                http_failure(r, Error::upstream("上游返回 HTTP 429")).await,
                None,
            ),
            Ok(r) => (
                r.status().as_u16(),
                Error::upstream(format!("上游返回 HTTP {}", r.status().as_u16())),
                Some(r),
            ),
            Err(e) => (e.0.as_u16(), e, None),
        };
        diagnostics::rejected(&app, &route, status, cooldown::deadline(&error)).await;
        // Only fail over on an explicit rejection before output. A transport
        // error or interrupted stream may already have produced billable tokens.
        let unavailable = status == 503
            && failed_response.is_some()
            && route.provider == "openai"
            && !route.responses_upstream
            && continuation.as_ref().is_none_or(|h| h.preferred.is_none());
        let retryable = attempts.len() + 1 < MAX_ATTEMPTS
            && (matches!(status, 401..=403 | 429) || unavailable)
            && kind == "chat";
        // Record this attempt before rebuilding the candidates so a newly
        // opened channel cannot be retried via another account.
        if unavailable {
            channels::record_circuit(&app, route.name.clone(), probe_token.take(), false).await;
        } else if retryable && probe_token.is_some() {
            // A credential rejection says nothing about channel health.
            // Let another Key compete for the half-open probe on this channel.
            channels::release_probe(&app, route.name.clone(), probe_token.take()).await;
        }
        if retryable {
            let next = choose_probe(
                &app,
                &mut pending,
                &route,
                request,
                &ticket,
                &requirements,
                track
                    && !session
                        .as_ref()
                        .is_some_and(scheduler::Session::may_subsidize),
            )
            .await;
            if let Err(err) = &next
                && dispatch_blocked(err)
            {
                // The previous upstream explicitly refused this attempt and
                // we cannot dispatch a replacement. Its probe is already free.
                ticket.release_before_dispatch(&app.db).await?;
                return Err(err.clone());
            }
            if let Ok((other, acquired, token, next_lookup)) = next {
                if !unavailable && let Some(s) = &mut session {
                    s.credential_rejected(&route);
                }
                attempts.push(json!({
                    "channel":route.name, "status":status,
                    "id":route.aid.to_string(), "injected":route.injected
                }));
                route = other;
                lookup = next_lookup;
                slot = acquired;
                probe_token = token;
                continue;
            }
        }
        upstream_failure = status >= 500 && !unavailable;
        break Err(match failed_response {
            Some(res) => http_failure(res, error).await,
            None => error,
        });
    };
    drop(image_edit);
    if response.is_ok()
        && let Some(s) = &mut session
    {
        s.prepare(&cx, &route);
    }
    let upstream_responses = route.responses_upstream;
    let native = (route.provider == "gpt" || upstream_responses).then_some(wire);
    // Bind only an accepted attempt. A rejection may still select a different account.
    let mut observed = codex::StreamUsage::default();
    if response.is_ok() && (native.is_some() || kind == "compact") {
        observed
            .start(&app, &ticket, &route, trace.id.as_deref())
            .await;
    }
    let mut ctx = RequestState {
        lookup_nonce: lookup,
        delivered_choices: Default::default(),
        cache_writes: trace.cache_writes,
        usage_trace: if kind == "chat" {
            trace
                .retry_usage
                .or_else(|| usage::Trace::for_route(&route))
        } else {
            None
        },
        binding: session.map(|s| (s, scheduler::Target::from(&route))),
        continuation: continuation.take(),
        shared: route.shared,
        app,
        ticket,
        started,
        upstream_deadline,
        permit,
        slot,
        out: Outcome {
            attempts,
            partial_units: 0,
            reason: "error",
            failure_reason: None,
            http_status: None,
            upstream_http_status: None,
            user_agent: logging::field(cx.header("user-agent")),
            upstream_endpoint: trace.endpoint,
            upstream_request_id: trace.id,
            elapsed: 0,
            first: None,
            output: String::new(),
            usage: Value::Null,
            channel: route.name.clone(),
            account: route.aid,
            injected: route.injected,
            multiplier: route.multiplier,
        },
        circuit_token: probe_token,
        upstream_failure,
    };
    let mut res = match response {
        Ok(v) => v,
        Err(e) => return ctx.fail(e).await,
    };
    if ctx.ticket.stream {
        res = match codex::identify(res, 64 * 1024 * 1024).await {
            Ok(v) => v,
            Err(e) => {
                ctx.upstream_failure = true;
                return ctx.fail(e).await;
            }
        };
    }
    if ctx.ticket.stream {
        let sse = codex::is_event_stream(&res);
        if native.is_some() && !sse {
            let names = res.extensions_mut().remove::<codex::Namespaces>();
            let v = match codex::collect_tracked(res, &mut observed).await {
                Ok(v) => v,
                Err(e) => {
                    ctx.upstream_failure = true;
                    return ctx.fail(e).await;
                }
            };
            let kind = if v["status"] == "incomplete" {
                "response.incomplete"
            } else {
                "response.completed"
            };
            let event = json!({"type":kind,"response":v});
            res = axum::http::Response::builder()
                .header("content-type", "text/event-stream")
                .body(reqwest::Body::from(codex::frame(&event)))
                .unwrap()
                .into();
            if let Some(names) = names {
                res.extensions_mut().insert(names);
            }
        } else if !sse {
            return ctx.fail(Error::upstream("上游未返回事件流")).await;
        }
        let (tx, rx) = mpsc::channel(12);
        let bridge = Bridge::new(wire, &cx.body, &ctx.ticket.model);
        // Register the stream before its parent returns, even if the runtime
        // does not poll the child until after Axum has drained its connections.
        let task = request.task.clone();
        tokio::spawn(async move {
            ctx.stream(res, tx, bridge, hooks, native, observed).await;
            drop(task);
        });
        return Ok((
            [
                (header::CONTENT_TYPE, "text/event-stream"),
                (header::CACHE_CONTROL, "no-cache"),
                (header::HeaderName::from_static("x-accel-buffering"), "no"),
            ],
            Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(rx)),
        )
            .into_response());
    }
    let names = res.extensions_mut().remove::<codex::Namespaces>();
    let collect_responses = native.is_some() && kind != "compact";
    let mut v = if collect_responses {
        match codex::collect_tracked(res, &mut observed).await {
            Ok(v) => v,
            Err(e) => {
                ctx.upstream_failure = true;
                return ctx.fail(e).await;
            }
        }
    } else {
        let mime = res
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let raw = match outbound::read_response(res).await {
            Ok(raw) => raw,
            Err(e) => {
                ctx.upstream_failure = true;
                return ctx.fail(e).await;
            }
        };
        if kind == "speech" && audio::valid_speech(&mime, &raw) {
            ctx.finish("done").await?;
            return Ok(([(header::CONTENT_TYPE, mime)], raw).into_response());
        }
        match serde_json::from_slice::<Value>(&raw) {
            Ok(v) if v.is_object() => v,
            _ => {
                return ctx.fail(Error::upstream("上游返回格式错误")).await;
            }
        }
    };
    let direct = native == Some(Wire::Responses);
    if let Some(names) = names {
        names.restore(&mut v)
    }
    let invalid_compact = if kind == "compact" {
        let valid = codex::validate_result(&v).is_ok()
            && v["output"].as_array().is_some_and(|a| !a.is_empty());
        observed.observe_result(&v, valid).await;
        !valid
    } else {
        false
    };
    if collect_responses && !direct {
        v = match codex::completion(&v) {
            Ok(v) => v,
            Err(e) => return ctx.fail(e).await,
        };
    }
    let recorded = if direct {
        ctx.record_response(&v, &mut codex::DeliveredOutput::default())
    } else {
        ctx.record(&mut v)
    };
    if recorded.is_err()
        // A speech request succeeds only in the binary response path above.
        || kind == "speech"
        || kind == "predictions" && v["predictions"].is_null() && v["data"].is_null()
        || kind == "transcription" && !v["text"].is_string()
        || invalid_compact
        || kind == "chat" && !direct && !v["choices"].as_array().is_some_and(|a| !a.is_empty())
        || matches!(kind, "image" | "embeddings" | "video")
            && !v["data"].as_array().is_some_and(|a| !a.is_empty())
    {
        let mut error = Error::upstream("上游返回空结果或错误");
        if let Err(cause) = recorded {
            if let Some(fault) = cause.in_band_channel_fault() {
                ctx.upstream_failure = fault;
            }
            ctx.out.failure_reason = Some(cause.log_reason());
        } else {
            error = error.with_log_reason("上游返回空结果或缺少必要字段");
        }
        return ctx.fail(error).await;
    }
    if matches!(kind, "image" | "video") {
        let delivered = v["data"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| {
                ["url", "b64_json"]
                    .iter()
                    .any(|field| !text(&item[*field]).trim().is_empty())
            })
            .count() as i64;
        if delivered == 0 {
            return ctx.fail(Error::upstream("上游未返回有效的媒体结果")).await;
        }
        ctx.ticket.units = ctx.ticket.units.min(delivered);
    }
    if ctx.ticket.price["price_rules"]["image_tokens"].is_object()
        && ctx.ticket.image_usage(&ctx.out.usage).is_none()
    {
        return ctx
            .fail(Error::upstream(
                "上游未返回完整的图片 Token 用量，无法准确计费",
            ))
            .await;
    }
    if v.get("model").is_some() {
        v["model"] = json!(ctx.ticket.model);
    }
    if kind == "chat" {
        if !direct && let Err(e) = ctx.filter_chat(&mut hooks, &mut v, "onResponse").await {
            return ctx.fail(e).await;
        }
        if ctx.delivered_choices.is_empty() {
            return ctx.fail(Error::upstream("上游未返回有效的回答")).await;
        }
    }
    if wire != Wire::Chat && !direct {
        let mut bridge = Bridge::new(wire, &cx.body, &ctx.ticket.model);
        match bridge.feed(&v).and_then(|_| ctx.complete_chat(&mut bridge)) {
            Ok((_, result)) => v = result,
            Err(e) => return ctx.fail(e).await,
        }
    }
    let media =
        (matches!(kind, "image" | "video") && ctx.ticket.team.is_null() && ctx.ticket.uid > 0)
            .then(|| (ctx.app.clone(), ctx.ticket.uid));
    let history = ctx.continuation.take();
    let aid = ctx.out.account;
    ctx.finish("done").await?;
    if let Some(h) = history {
        h.remember(aid, &v).await;
    }
    if let Some((app, uid)) = media {
        privacy::media::publish(&app, uid, &mut v, cx.body["response_format"] == "b64_json").await;
    }
    Ok(Json(v).into_response())
}
pub(crate) async fn handle(app: &App, mut cx: Call) -> Result<Response> {
    let worker = app.clone();
    normalize_auth(&mut cx)?;
    match (cx.method.as_str(), cx.path.as_str()) {
        ("POST", "/v1/messages/count_tokens") => {
            let result=app.db.run(move|c|{
                let who=Identity::load(c,&cx,&worker)?;
                let model=required(&cx.body,"model")?;
                check_model(c,&who,model)?;
                if who.uid!=0 && !keys::available(c,&who.group)?.contains(model){
                    return Err(Error::forbidden("分组未绑定支持此模型的账号"));
                }
                Ok(json!({"input_tokens":wallet::estimate_input(&Wire::Messages.request(&cx.body)?)}))
            }).await?;
            return Ok(Json(result).into_response());
        }
        ("GET", "/v1/models" | "/backend-api/codex/models") => {
            let codex = cx.path.ends_with("codex/models");
            let tag = cx.header("if-none-match").to_string();
            let data = app
                .db
                .run(move |c| {
                    let who = Identity::load(c, &cx, &worker)?;
                    let prices = pricing::list(c)?;
                    let mut models = vec![];
                    for m in keys::available(c, &who.group)? {
                        if who.allows(&m)
                            && (who.uid == 0
                                || !pricing::rate(c, &prices, &m, int(&who.group["id"]))?.is_null())
                        {
                            models.push(
                                json!({"id":m,"object":"model","created":0,"owned_by":"bit-api"}),
                            );
                        }
                    }
                    Ok(models)
                })
                .await?;
            if codex {
                return responses::manifest(data, &tag);
            }
            return Ok(Json(json!({"object":"list","data":data})).into_response());
        }
        _ => (),
    }
    let kind = model_endpoint(&mut cx).ok_or_else(Error::missing)?;
    invoke(app, cx, Ok(kind)).await
}

fn normalize_auth(cx: &mut Call) -> Result<()> {
    if (cx.path.starts_with("/v1/messages")
        || cx.path.starts_with("/backend-api/codex/")
        || cx.path.starts_with("/v1/responses"))
        && cx.header("authorization").is_empty()
        && !cx.header("x-api-key").is_empty()
    {
        let value = format!("Bearer {}", cx.header("x-api-key"));
        cx.headers.insert(
            header::AUTHORIZATION,
            value.parse().map_err(|_| Error::unauthorized())?,
        );
    }
    Ok(())
}

fn model_endpoint(cx: &mut Call) -> Option<&'static str> {
    Some(match (cx.method.as_str(), cx.path.as_str()) {
        (
            "POST",
            "/v1/chat/completions"
            | "/v1/messages"
            | "/v1/responses"
            | "/backend-api/codex/responses",
        ) => "chat",
        ("POST", "/backend-api/codex/responses/compact" | "/v1/responses/compact") => "compact",
        ("POST", "/v1/embeddings") => "embeddings",
        ("POST", "/v1/images/generations" | "/v1/images/edits") => "image",
        ("POST", "/v1/audio/speech") => "speech",
        ("POST", "/v1/audio/transcriptions") => "transcription",
        ("POST", "/v1/videos/generations") => "video",
        _ => edition::current().channels?.endpoint(cx)?,
    })
}

pub(crate) async fn reject_input(app: &App, mut cx: Call, error: Error) -> Result<Response> {
    if model_endpoint(&mut cx).is_none() {
        return Err(error);
    }
    normalize_auth(&mut cx)?;
    invoke(app, cx, Err(error)).await
}

async fn invoke(app: &App, cx: Call, mut kind: Result<&'static str>) -> Result<Response> {
    let rid = match cx.header("x-request-id") {
        "" => crate::identifiers::random_hex::<16>(),
        s if s.len() <= 128
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b)) =>
        {
            s.to_owned()
        }
        _ => {
            if kind.is_ok() {
                kind = Err(Error::bad("无效的请求编号"));
            }
            crate::identifiers::random_hex::<16>()
        }
    };
    // Subscribe before checking the gate. A racing shutdown must either see
    // this worker or reject it before booking, including on an upgraded socket.
    let task = app.gateway_shutdown.subscribe();
    if *task.borrow() {
        return Err(
            Error::new(StatusCode::SERVICE_UNAVAILABLE, "网关正在停服".into()).with_request_id(rid),
        );
    }
    // Do not generate another rejection log when storage itself is exhausted.
    // Already admitted calls still finish and settle, even after a disconnect.
    app.admit_growth()
        .map_err(|e| e.with_request_id(rid.clone()))?;
    let worker = app.clone();
    let id = rid.clone();
    // Dropping the caller cancels queued work. Once admitted, the owned worker
    // still runs to settlement even when the downstream has gone away.
    let (client, _receiver) = tokio::sync::watch::channel(());
    let result = tokio::spawn(async move {
        let started = Instant::now();
        let mut request = Invocation {
            call: Arc::new(cx),
            reserved: false,
            client,
            task,
        };
        let result = match kind {
            Ok(kind) => forward(worker.clone(), &mut request, kind, id.clone()).await,
            Err(error) => Err(error),
        };
        if !request.reserved
            && let Err(error) = &result
            && !error.is_duplicate_request()
            && error.0 != StatusCode::INSUFFICIENT_STORAGE
        {
            let elapsed = started.elapsed().as_millis() as i64;
            let error = error.clone();
            let db = worker.db.clone();
            match db
                .run(move |c| {
                    wallet::record_rejection(c, &worker, &request.call, &id, &error, elapsed)
                })
                .await
            {
                Ok(wallet::Rejection::Duplicate) => return Err(Error::duplicate_request()),
                Ok(_) => {}
                Err(_) => eprintln!("Could not record rejected gateway request"),
            }
        }
        result
    })
    .await
    .map_err(|_| Error::internal())?;
    let mut res = result.map_err(|e| e.with_request_id(rid.clone()))?;
    res.headers_mut()
        .insert("x-request-id", rid.parse().map_err(|_| Error::internal())?);
    Ok(res)
}

async fn prepare_playground(app: &App, cx: &mut Call, user: Value) -> Result<()> {
    if cx.path.ends_with("/chat") {
        if !app
            .db
            .run(|c| Ok(site::published(c)?["features"]["playground"] == true))
            .await?
        {
            return Err(Error::forbidden("在线体验已关闭"));
        }
        if !cx.body.is_object() {
            return Err(Error::bad("请输入对话内容"));
        }
        cx.body["stream"] = json!(true);
        cx.path = "/v1/chat/completions".into();
        return Ok(());
    }
    let body = &cx.body;
    let model = required(body, "model")?;
    let kind = required(body, "kind")?;
    let prompt = required(body, "prompt")?;
    let count = body["n"].as_i64().unwrap_or(1);
    if prompt.chars().count() > 12000 {
        return Err(Error::bad("提示词过长"));
    }
    let catalog = app.db.run(move |c| catalog::media(c, &user)).await?;
    let item = catalog
        .iter()
        .find(|m| m["model"] == model && m["kind"] == kind)
        .ok_or_else(Error::missing)?;
    if count < 1 || count > int(&item["max_n"]) {
        return Err(Error::bad("生成份数不正确"));
    }
    let mut payload = json!({"model":model,"subscription_id":body["subscription_id"]});
    cx.path = match kind {
        "speech" => {
            payload["input"] = json!(prompt);
            payload["voice"] = json!(body["voice"].as_str().unwrap_or("alloy"));
            "/v1/audio/speech"
        }
        "image" | "video" => {
            payload["prompt"] = json!(prompt);
            payload["n"] = json!(count);
            if kind == "image" {
                if let Some(fmt) = body["output_format"].as_str() {
                    if !api_fields::has(&item["formats"], fmt) {
                        return Err(Error::bad("不支持所选格式"));
                    }
                    payload["output_format"] = json!(fmt);
                }
                if let Some(size) = body["size"].as_str() {
                    payload["size"] = json!(size);
                }
                if let Some(upload) = image_edit::from_playground(body)? {
                    cx.image_edit = Some(upload);
                    "/v1/images/edits"
                } else {
                    "/v1/images/generations"
                }
            } else {
                if let Some(spec) = body["video_spec"].as_str() {
                    if !api_fields::has(&item["video_specs"], spec) {
                        return Err(Error::bad("视频规格无效"));
                    }
                    let (size, seconds) = spec
                        .split_once('@')
                        .ok_or_else(|| Error::bad("视频规格无效"))?;
                    payload["size"] = json!(size);
                    payload["seconds"] = json!(
                        seconds
                            .parse::<u64>()
                            .map_err(|_| Error::bad("视频时长无效"))?
                    );
                }
                "/v1/videos/generations"
            }
        }
        _ => return Err(Error::bad("未知的媒体类型")),
    }
    .to_owned();
    cx.body = payload;
    Ok(())
}

pub(crate) async fn playground(app: &App, mut cx: Call, user: Value) -> Result<Response> {
    if let Err(error) = prepare_playground(app, &mut cx, user).await {
        return invoke(app, cx, Err(error)).await;
    }
    if cx.path == "/v1/chat/completions" {
        return handle(app, cx).await;
    }
    let speech = cx.path == "/v1/audio/speech";
    let res = handle(app, cx).await?;
    let (parts, body) = res.into_parts();
    let bytes = to_bytes(body, 64 * 1024 * 1024)
        .await
        .map_err(|_| Error::upstream("媒体过大"))?;
    let data = if speech {
        use base64::Engine;
        let mime = parts
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("audio/mpeg");
        json!([{"mime":mime,"b64_json":base64::engine::general_purpose::STANDARD.encode(bytes)}])
    } else {
        let mut v: Value =
            serde_json::from_slice(&bytes).map_err(|_| Error::upstream("生成结果无效"))?;
        v["data"].take()
    };
    Ok(
        Json(json!({"request_id":parts.headers["x-request-id"].to_str().ok(),"data":data}))
            .into_response(),
    )
}

// Keep the attempted account on a busy result so a batch probe reports
// the model it reached, even when it could not make an upstream call.
struct ProbeCandidate {
    route: Route,
    permit: Reservation,
}
impl ProbeCandidate {
    fn reserve(app: &App, mut route: Route) -> Self {
        let permit = reserve_account(app, &route);
        route.probe_rpm = permit
            .as_ref()
            .ok()
            .and_then(|slot| slot.pending_probe.clone());
        Self { route, permit }
    }

    fn busy(&self) -> bool {
        matches!(&self.permit, Err((e,_)) if e.0 == StatusCode::TOO_MANY_REQUESTS)
    }

    fn permitted(self) -> Result<(Route, Permit)> {
        Ok((self.route, self.permit.map_err(|(err, _)| err)?))
    }
}
fn probe_candidate<T: std::borrow::Borrow<Value>>(
    app: &App,
    c: &Connection,
    audience: RouteFor<'_>,
    model: &str,
    candidates: impl IntoIterator<Item = T>,
) -> Result<Option<ProbeCandidate>> {
    let mut choice = None;
    visit_routes(c, audience, model, "chat", candidates, |route| {
        let candidate = ProbeCandidate::reserve(app, route);
        let busy = candidate.busy();
        choice = Some(candidate);
        busy
    })?;
    Ok(choice)
}

// Check only the buckets which refused a reservation. The highest limit
// must still be reached when several mounted credentials share one bucket.
#[derive(Default)]
struct BusyAccounts {
    concurrency: HashMap<String, i64>,
    rpm: HashMap<String, i64>,
}

fn still_busy(app: &App, busy: &BusyAccounts) -> Result<bool> {
    // Keep a consistent snapshot for mixed refusals. Take the RPM lock only
    // after checking concurrency and skip either lock when it is irrelevant.
    let _active = if busy.concurrency.is_empty() {
        None
    } else {
        let active = app.active.lock().map_err(|_| Error::internal())?;
        if busy
            .concurrency
            .iter()
            .any(|(key, &limit)| active.get(key).copied().unwrap_or(0) < limit)
        {
            return Ok(false);
        }
        Some(active)
    };
    if busy.rpm.is_empty() {
        return Ok(true);
    }
    // record_hit pruned the bucket before refusal and Unavailable::record
    // only accepts the result within the same second.
    let limits = app.throttle.lock().map_err(|_| Error::internal())?;
    Ok(busy.rpm.iter().all(|(key, &limit)| {
        limits
            .get(key)
            .is_some_and(|hits| hits.len() as i64 >= limit)
    }))
}

fn mounted_accounts(ch: &Value) -> Option<Vec<Value>> {
    edition::current()
        .channels
        .filter(|_| ch["private"] == true)
        .and_then(|e| e.accounts(ch))
}

fn monitor_choice<T: std::borrow::Borrow<Value>>(
    app: &App,
    c: &Connection,
    at: i64,
    model: &str,
    candidates: impl IntoIterator<Item = T>,
    injected: Option<&[Value]>,
    busy: &mut BusyAccounts,
) -> Result<std::result::Result<(Route, Permit), &'static str>> {
    let mut selected = None;
    visit_routes(
        c,
        RouteFor::MountedMonitor(injected, at),
        model,
        "chat",
        candidates,
        |route| {
            if !app.scheduler.injected_ready(&route) {
                return true;
            }
            let candidate = ProbeCandidate::reserve(app, route);
            selected = Some(match candidate.permit {
                Err((err, bucket)) if err.0 == StatusCode::TOO_MANY_REQUESTS => {
                    let (entry, limit) = match bucket {
                        AccountLimit::Concurrency(key) => {
                            (busy.concurrency.entry(key), candidate.route.concurrency)
                        }
                        AccountLimit::Rpm(key) => (busy.rpm.entry(key), candidate.route.rpm),
                    };
                    let highest = entry.or_default();
                    *highest = (*highest).max(limit);
                    return true;
                }
                Err((err, _)) => Err(err),
                Ok(permit) => Ok((candidate.route, permit)),
            });
            false
        },
    )?;
    match selected {
        Some(result) => result.map(Ok),
        None if busy.concurrency.is_empty() && busy.rpm.is_empty() => Ok(Err("暂无可用账号")),
        None => Ok(Err("账号繁忙")),
    }
}

// Same-second spend can only narrow an already unavailable selection.
// Revisions cover eligibility changes and corrections that can release quota.
fn monitor_revision(c: &Connection, channel: &str) -> Result<Value> {
    one(
        c,
        "SELECT
        (SELECT revision FROM monitor_inventory WHERE channel=?1) inventory,
        (SELECT revision FROM monitor_inventory WHERE channel='') common_revision",
        [channel],
    )
}

struct Unavailable {
    reason: &'static str,
    observed_at: i64,
    revision: Value,
    busy: BusyAccounts,
    target: channels::ProbeChannel,
    accounts: Option<Vec<Value>>,
}

impl Unavailable {
    fn current(&self, app: &App, tx: &Connection, channel: &str, model: &str) -> Result<bool> {
        if !monitor::tracks(tx, model)? || monitor_revision(tx, channel)? != self.revision {
            return Ok(false);
        }
        let current = monitor::target(tx, channel, model)?;
        if current.as_ref() != Some(&self.target)
            || mounted_accounts(&self.target.channel) != self.accounts
        {
            return Ok(false);
        }
        still_busy(app, &self.busy)
    }

    fn record(
        &self,
        app: &App,
        tx: &Connection,
        channel: &str,
        model: &str,
    ) -> Result<Option<MonitorOutcome>> {
        if now() != self.observed_at
            || !self.current(app, tx, channel, model)?
            || now() != self.observed_at
        {
            return Ok(None);
        }
        let event = store_sample(tx, channel, model, -1, 0, self.reason, &Value::Null)?;
        Ok(Some(MonitorOutcome::Recorded(event)))
    }
}

type MonitorRoute = Box<(Route, Permit, Value)>;
enum MonitorOutcome {
    Ready(MonitorRoute),
    Recorded(Option<i64>),
}
enum MonitorPlan {
    Ready(MonitorRoute),
    Unavailable(Box<Unavailable>),
    Skip,
}
fn select_monitor(
    app: &App,
    c: &Connection,
    channel: &str,
    model: &str,
    at: i64,
) -> Result<MonitorPlan> {
    read_snapshot(c, |tx| {
        if !monitor::tracks(tx, model)? {
            return Ok(MonitorPlan::Skip);
        }
        let Some(target) = monitor::target(tx, channel, model)? else {
            return Ok(MonitorPlan::Skip);
        };
        let accounts = mounted_accounts(&target.channel);
        let mut busy = BusyAccounts::default();
        let choice = monitor_choice(
            app,
            tx,
            at,
            model,
            [&target.channel],
            accounts.as_deref(),
            &mut busy,
        )?;
        Ok(match choice {
            Ok((route, permit)) => {
                let before =
                    diagnostics::probe_snapshot(tx, &route, model, Some(&target.providers))?;
                MonitorPlan::Ready(Box::new((route, permit, before)))
            }
            Err(reason) => MonitorPlan::Unavailable(Box::new(Unavailable {
                reason,
                observed_at: at,
                revision: monitor_revision(tx, channel)?,
                busy,
                target,
                accounts,
            })),
        })
    })
}

fn store_sample(
    tx: &Connection,
    channel: &str,
    model: &str,
    ok: i64,
    elapsed: i64,
    message: &str,
    usage: &Value,
) -> Result<Option<i64>> {
    tx.execute(
        "INSERT INTO model_status(channel,model,ok,latency_ms,error,checked_at,input_tokens,cache_read_tokens)
         VALUES(?,?,?,?,?,?,?,?)",
        params![
            channel, model, ok, elapsed, (!message.is_empty()).then_some(message), now(),
            usage["input_tokens"].as_i64(), usage["cache_read_tokens"].as_i64()
        ],
    )?;
    monitor::incidents::observe(tx, tx.last_insert_rowid())
}

fn prepare_monitor(
    app: &App,
    c: &Connection,
    channel: &str,
    model: &str,
) -> Result<MonitorOutcome> {
    // Cooldowns and rolling quotas can expire without a database write.
    // Rescan once outside the lock if the clock crossed a tick or an
    // eligibility change could have made a credential available.
    for _ in 0..2 {
        let pending = match select_monitor(app, c, channel, model, now())? {
            MonitorPlan::Ready(plan) => return Ok(MonitorOutcome::Ready(plan)),
            MonitorPlan::Skip => break,
            MonitorPlan::Unavailable(pending) => pending,
        };
        if now() != pending.observed_at {
            continue;
        }
        if let Some(outcome) = write(c, |tx| pending.record(app, tx, channel, model))? {
            return Ok(outcome);
        }
    }
    Ok(MonitorOutcome::Recorded(None))
}

/// Health checks share route eligibility, account permits and network settings
/// with live traffic, but are never booked to a customer wallet.
pub(crate) async fn probe(
    app: &App,
    channel: String,
    model: String,
    options: &Value,
) -> Result<()> {
    let worker = app.clone();
    let tag = channel.clone();
    let target = model.clone();
    let cache = options["cache_probe"] == true;
    let expected = cache.then(|| options.clone());
    let first = app
        .db
        .run(move |c| {
            if let Some(expected) = expected
                && !monitor::cache_probe_current(c, &target, &expected)?
            {
                return Ok(MonitorOutcome::Recorded(None));
            }
            prepare_monitor(&worker, c, &tag, &target)
        })
        .await?;
    let source = record_probe_attempt(app, &channel, &model, options, first).await?;
    if let Some((route, before)) = source.filter(|_| cache) {
        // Do not hold a permit or a DB connection over the gap. The second
        // request needs its own reservation on exactly the same upstream.
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        let worker = app.clone();
        let target = model.clone();
        let expected = options.clone();
        let second = app
            .db
            .run(move |c| {
                read_snapshot(c, |tx| {
                    if !monitor::cache_probe_current(tx, &target, &expected)? {
                        return Ok(None);
                    }
                    match diagnostics::check_probe(
                        tx,
                        &route,
                        &target,
                        RouteFor::Monitor,
                        true,
                        Some(&before),
                    ) {
                        Err(e) if e.0 == StatusCode::CONFLICT => return Ok(None),
                        result => result?,
                    }
                    if !retry_route_available(
                        tx,
                        &worker,
                        &route,
                        &target,
                        RouteFor::Monitor,
                        true,
                    )? {
                        return Ok(None);
                    }
                    let candidate = ProbeCandidate::reserve(&worker, route);
                    if candidate.busy() {
                        return Ok(None);
                    }
                    let (route, guard) = candidate.permitted()?;
                    Ok(Some(MonitorOutcome::Ready(Box::new((
                        route, guard, before,
                    )))))
                })
            })
            .await?;
        if let Some(second) = second {
            record_probe_attempt(app, &channel, &model, options, second).await?;
        }
    }
    Ok(())
}

async fn record_probe_attempt(
    app: &App,
    channel: &str,
    model: &str,
    options: &Value,
    outcome: MonitorOutcome,
) -> Result<Option<(Route, Value)>> {
    let (event, source) = match outcome {
        MonitorOutcome::Recorded(event) => (event, None),
        MonitorOutcome::Ready(ready) => {
            let (mut route, guard, mut before) = *ready;
            let started = Instant::now();
            let report = match diagnostics::ping(
                app,
                &mut route,
                &mut before,
                model,
                text(&options["prompt"]),
                int(&options["max_tokens"]),
            )
            .await
            {
                Err(e) if e.0 == StatusCode::CONFLICT => return Ok(None),
                result => result?,
            };
            // Only an upstream 429 supplies a deadline. Keep the permit until
            // the validated cooldown is visible to the next waiting request.
            let retry_until = report["retry_until"].as_i64();
            let cooldown_guard = retry_until.map(|_| guard);
            let (ok, message) = if report["ok"] == true {
                (1, String::new())
            } else {
                // Provider error text can contain credentials or prompt data.
                let message = report["error_code"].as_u64().map_or_else(
                    || "上游请求失败".to_owned(),
                    |code| format!("上游返回 HTTP {code}"),
                );
                (0, message)
            };
            let elapsed = started.elapsed().as_millis() as i64;
            let scheduler = app.scheduler.clone();
            let channel = channel.to_owned();
            let model = model.to_owned();
            app.db
                .run(move |c| {
                    let _guard = cooldown_guard;
                    let mut injected_until = None;
                    let mut success = false;
                    let event = write(c, |tx| {
                        if !monitor::tracks(tx, &model)? {
                            return Ok(None);
                        }
                        diagnostics::lock_probe_accounts(tx, &route, Some(&before))?;
                        match diagnostics::check_probe(
                            tx,
                            &route,
                            &model,
                            RouteFor::Monitor,
                            true,
                            Some(&before),
                        ) {
                            Err(e) if e.0 == StatusCode::CONFLICT => return Ok(None),
                            result => result?,
                        }
                        if let Some(until) = retry_until {
                            if route.injected {
                                injected_until = Some(until);
                            } else {
                                diagnostics::update_failure(tx, &route, 429, until)?;
                            }
                        }
                        success = ok == 1;
                        store_sample(
                            tx,
                            &channel,
                            &model,
                            ok,
                            elapsed,
                            &message,
                            &report["usage"],
                        )
                    })?;
                    if let Some(until) = injected_until {
                        scheduler.cool_injected(&route, until);
                    }
                    Ok((event, success.then_some((route, before))))
                })
                .await?
        }
    };
    if let Some(id) = event {
        monitor::incidents::notify(app, id, None).await?;
    }
    Ok(source)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "disposable PostgreSQL only"]
    async fn reroute_and_independent_payers_share_the_business_lock() -> Result<()> {
        let url = std::env::var("BITAPI_PG_TEST_URL").unwrap();
        let target = crate::test_postgres::test_database(&url).await;
        let owner = Connection::postgres(target.as_str())?;
        crate::storage::schema::create(&owner)?;
        owner.execute_batch(
            "INSERT INTO users(id,email,password_hash,aff_code)
            VALUES(1,'one@example.org','mock','one'),(2,'two@example.org','mock','two')",
        )?;
        let waiter = Connection::postgres(target.as_str())?;
        waiter.execute_batch("SET lock_timeout='80ms'")?;
        let route = |payer| with_route_catalog(&waiter, payer, |_, _| Ok(()));
        let wallet = owner.wallet_transaction(1)?;
        route(None)?;
        route(Some(2))?;
        for payer in [1, 0] {
            assert_eq!(
                route(Some(payer)).unwrap_err().0,
                axum::http::StatusCode::CONFLICT
            );
            assert!(waiter.is_autocommit());
        }
        wallet.rollback()?;
        let admin = owner.write_transaction()?;
        assert_eq!(route(None).unwrap_err().0, axum::http::StatusCode::CONFLICT);
        admin.rollback()?;
        route(Some(1))
    }

    #[test]
    fn retry_budget_distinguishes_cleared_and_inherited_fields() {
        let inherited = json!({});
        for key in [
            "messages",
            "input",
            "instructions",
            "system",
            "tools",
            "functions",
            "function_call",
            "prompt",
            "max_tokens",
            "max_completion_tokens",
            "max_output_tokens",
            "reasoning_effort",
            "reasoning",
            "size",
        ] {
            let cleared = json!({(key):null});
            assert!(!same_budget(&cleared, &inherited, None), "{key}");
            assert!(!same_budget(&inherited, &cleared, None), "{key}");
        }
        assert!(same_budget(
            &json!({"tools":null}),
            &json!({"tools":null,"temperature":0.5}),
            None
        ));
    }

    fn still_unavailable(
        app: &App,
        tx: &Connection,
        channel: &str,
        model: &str,
        reason: &str,
    ) -> Result<bool> {
        let Some(target) = monitor::target(tx, channel, model)? else {
            return Ok(false);
        };
        let mut busy = BusyAccounts::default();
        let choice = monitor_choice(
            app,
            tx,
            now(),
            model,
            [&target.channel],
            mounted_accounts(&target.channel).as_deref(),
            &mut busy,
        )?;
        Ok(matches!(choice, Err(current) if current == reason) && still_busy(app, &busy)?)
    }

    pub(super) fn gateway_test_app(path: &std::path::Path) -> App {
        App::open(gateway_test_config(path)).unwrap()
    }

    async fn seed_chat_gateway(app: &App, url: String) -> Result<()> {
        app.db
            .run(move |c| {
                c.execute_batch(
                    r#"INSERT INTO groups(id,name,billing_policy,key_access) VALUES(57,'drain','free','public');
                       INSERT INTO users(id,email,password_hash,aff_code,group_id)
                       VALUES(57,'drain@example.org','mock','drain',57);
                       INSERT INTO api_keys(user_id,key,route_group_id) VALUES(57,'sk-mock-drain',57);
                       INSERT INTO model_pricing(model_pattern,group_id,billing_mode)
                       VALUES('alpha',57,'free');
                       INSERT INTO accounts(channel,identity,secret,status,group_ids)
                       VALUES('west','test','{"api_key":"mock"}','active','[57]');"#,
                )?;
                c.execute(
                    r#"INSERT INTO channels(name,type,base_url,models)
                       VALUES('west','openai',?,'["alpha"]')"#,
                    [url],
                )?;
                Ok(())
            })
            .await
    }

    fn chat_call(id: &str) -> Call {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            "Bearer sk-mock-drain".parse().unwrap(),
        );
        headers.insert("x-request-id", id.parse().unwrap());
        Call {
            method: "POST".into(),
            path: "/v1/chat/completions".into(),
            q: Default::default(),
            headers,
            ip: "127.0.0.1".parse().unwrap(),
            body: json!({"model":"alpha","messages":[{"role":"user","content":id}]}),
            models: vec![],
            session_uid: None,
            audio: None,
            image_edit: None,
            upstream_ws: None,
        }
    }

    #[tokio::test]
    async fn disconnect_after_commit_releases_the_hold_probe_and_account_rpm() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("commit.db");
        let app = gateway_test_app(&path);
        let mock = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        seed_chat_gateway(&app, format!("http://{}/v1", mock.local_addr().unwrap())).await?;
        let c = Connection::open(&path)?;
        c.execute("UPDATE accounts SET concurrency=1,base_rpm=1", [])?;
        put_setting(
            &c,
            "channel_circuits",
            &json!({"west":{"state":"open","failures":5,"open_until":0}}),
        )?;
        let (client, downstream) = tokio::sync::watch::channel(());
        let mut request = Invocation {
            call: Arc::new(chat_call("cancel")),
            client,
            reserved: false,
            task: app.gateway_shutdown.subscribe(),
        };
        // Poll through booking submission, then withhold the next poll until
        // the database worker has committed and the client has disconnected.
        let lock = c.write_transaction()?;
        let mut job = Box::pin(forward(app.clone(), &mut request, "chat", "cancel".into()));
        assert!(futures_util::poll!(&mut job).is_pending());
        lock.rollback()?;
        let deadline = Instant::now() + Duration::from_secs(5);
        let query = "SELECT count(*) FROM wallet_holds WHERE state=?";
        let count = |state: &str| scalar(&c, query, [state]);
        while count("held")? == 0 {
            assert!(Instant::now() < deadline, "booking not committed");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(channels::circuits(&c)?["west"]["probe_token"].is_string());
        drop(downstream);
        let result = tokio::select! {
            result = job => result,
            _ = mock.accept() => panic!("dispatched after disconnect"),
        };
        assert_eq!(result.unwrap_err().1, "客户端已断开");
        assert!(request.reserved);
        assert!(app.active.lock().unwrap().is_empty());
        assert!(!app.throttle.lock().unwrap().contains_key("pool:1"));
        assert!(channels::circuits(&c)?["west"]["probe_token"].is_null());
        assert_eq!(count("released")?, 1);
        assert_eq!(scalar(&c, "SELECT count(*) FROM usage_logs", [])?, 0);
        let replay = handle(&app, chat_call("cancel")).await.unwrap_err();
        assert!(replay.is_duplicate_request());
        Ok(())
    }

    #[tokio::test]
    async fn busy_primary_rejected_after_a_spill_rebinds_to_the_successful_account() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sticky.db");
        let app = gateway_test_app(&path);
        let mock = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        seed_chat_gateway(&app, format!("http://{}/v1", mock.local_addr().unwrap())).await?;
        let c = Connection::open(&path)?;
        c.execute_batch(
            r#"INSERT INTO accounts(channel,identity,status,group_ids)
                  VALUES('west','b','active','[57]'),('west','c','active','[57]');
               UPDATE accounts SET secret=json_object('api_key',cast(id AS TEXT)),base_rpm=1;"#,
        )?;
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        let limits = app.throttle.clone();
        let upstream = Router::new().route(
            "/v1/chat/completions",
            axum::routing::post(move |headers: HeaderMap| async move {
                let key = headers[header::AUTHORIZATION].to_str().unwrap();
                let id = key.strip_prefix("Bearer ").unwrap().parse::<i64>().unwrap();
                let mut seen = seen.lock().unwrap();
                seen.push(id);
                match seen.len() {
                    2 => {
                        // The bound account's RPM window expires while its
                        // temporary replacement is in flight.
                        limits.lock().unwrap().remove(&format!("pool:{}", seen[0]));
                        StatusCode::SERVICE_UNAVAILABLE.into_response()
                    }
                    3 => StatusCode::TOO_MANY_REQUESTS.into_response(),
                    _ => Json(json!({"choices":[{"message":{"content":"ok"}}]})).into_response(),
                }
            }),
        );
        let mock = tokio::spawn(async move { axum::serve(mock, upstream).await.unwrap() });
        handle(&app, chat_call("bind")).await?;
        handle(&app, chat_call("spill")).await?;
        // Restore every candidate before testing the next turn. RPM and
        // cooldown must not hide a stale binding.
        let reset = "UPDATE accounts SET upstream_until=0 WHERE upstream_until>0";
        assert_eq!(c.execute(reset, [])?, 1);
        app.throttle.lock().unwrap().clear();
        handle(&app, chat_call("again")).await?;
        mock.abort();
        let _ = mock.await;
        let hits = calls.lock().unwrap();
        assert_eq!(hits.len(), 5);
        assert_ne!(hits[0], hits[1]);
        assert_eq!(hits[0], hits[2]);
        assert_ne!(hits[2], hits[3]);
        assert_ne!(hits[1], hits[3]);
        assert_eq!(hits[3], hits[4]);
        let settled = "SELECT count(*) FROM wallet_holds WHERE state='settled'";
        assert_eq!(scalar(&c, settled, [])?, 3);
        Ok(())
    }

    #[tokio::test]
    async fn graceful_shutdown_waits_for_detached_requests_and_late_stream_usage() {
        tokio::time::timeout(Duration::from_secs(15), async {
            for stream in [false, true] {
                check_shutdown_drain(stream).await.unwrap();
            }
        })
        .await
        .unwrap();
    }

    async fn check_shutdown_drain(stream: bool) -> Result<()> {
        use tokio::{net::TcpListener, sync::Notify, time::timeout};

        let dir = tempfile::tempdir().unwrap();
        let app = gateway_test_app(&dir.path().join("drain.db"));
        let mock = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", mock.local_addr().unwrap());
        seed_chat_gateway(&app, url).await?;
        let entered = Arc::new(Notify::new());
        let headers = Arc::new(Notify::new());
        let finish = Arc::new(Notify::new());
        let (start, ready, tail) = (entered.clone(), headers.clone(), finish.clone());
        let upstream = Router::new().route(
            "/v1/chat/completions",
            axum::routing::post(move || async move {
                start.notify_one();
                ready.notified().await;
                let usage = json!({"prompt_tokens":10,"completion_tokens":7});
                if !stream {
                    return Json(json!({"choices":[{"message":{"content":"ok"}}],"usage":usage}))
                        .into_response();
                }
                let chunks = async_stream::stream! {
                    let delta = json!({"choices":[{"delta":{"content":"ok"}}]});
                    yield Ok::<_, std::io::Error>(format!("data: {delta}\n\n"));
                    tail.notified().await;
                    let meter = json!({"choices":[],"usage":usage});
                    yield Ok(format!("data: {meter}\n\ndata: [DONE]\n\n"));
                };
                (
                    [(header::CONTENT_TYPE, "text/event-stream")],
                    Body::from_stream(chunks),
                )
                    .into_response()
            }),
        );
        let mock = tokio::spawn(async move { axum::serve(mock, upstream).await.unwrap() });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (stop, signal) = tokio::sync::oneshot::channel();
        let mut gate = app.gateway_shutdown.subscribe();
        let mut server = tokio::spawn(crate::server::serve_until(
            listener,
            app.clone(),
            async move { signal.await.unwrap() },
        ));
        // Like an upgraded socket, this caller is outside Axum's HTTP drain.
        let mut call = Call {
            method: "POST".into(),
            path: "/v1/responses".into(),
            q: Default::default(),
            headers: Default::default(),
            ip: "127.0.0.1".parse().unwrap(),
            body: json!({"model":"alpha","input":"hi","stream":stream}),
            models: vec![],
            session_uid: None,
            audio: None,
            image_edit: None,
            upstream_ws: stream.then(socket::Session::default),
        };
        call.headers.insert(
            header::AUTHORIZATION,
            "Bearer sk-mock-drain".parse().unwrap(),
        );
        let (worker, first) = (app.clone(), call.clone());
        let mut client = tokio::spawn(async move { handle(&worker, first).await });
        tokio::select! {
            _ = entered.notified() => (),
            result = &mut client => panic!("request ended before dispatch: {result:?}"),
        }
        stop.send(()).unwrap();
        gate.changed().await.unwrap();
        drop(gate);
        assert_eq!(
            handle(&app, call).await.unwrap_err().0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        if stream {
            // The child starts after shutdown. Disconnect only after delivery.
            headers.notify_one();
            let mut body = client.await.unwrap()?.into_body().into_data_stream();
            let first = body.next().await.unwrap().unwrap();
            assert!(
                std::str::from_utf8(&first)
                    .unwrap()
                    .contains("response.output_text.delta")
            );
            drop(body);
        } else {
            client.abort();
            assert!(client.await.unwrap_err().is_cancelled());
        }
        assert!(
            timeout(Duration::from_millis(50), &mut server)
                .await
                .is_err()
        );
        if stream {
            finish.notify_one();
        } else {
            headers.notify_one();
        }
        server.await.unwrap().unwrap();
        mock.abort();
        let _ = mock.await;
        let row = app
            .db
            .run(|c| {
                one(
                    c,
                    "SELECT count(*) n,h.state,u.output_tokens,
                        json_extract(u.pricing_snapshot,'$.end_reason') reason
                     FROM wallet_holds h JOIN usage_logs u ON u.id=h.usage_id",
                    [],
                )
            })
            .await?;
        assert_eq!(row["n"], 1);
        assert_eq!(row["state"], "settled");
        assert_eq!(row["output_tokens"], 7);
        assert_eq!(row["reason"], if stream { "client_gone" } else { "done" });
        Ok(())
    }

    fn gateway_test_config(path: &std::path::Path) -> Config {
        Config {
            bind: "127.0.0.1:0".into(),
            path: path.to_owned(),
            assets: env!("CARGO_MANIFEST_DIR").into(),
            auto_setup: false,
            email: String::new(),
            password: String::new(),
            group: "free".into(),
            jwt: String::new(),
            admin_key: String::new(),
            api_key: String::new(),
            secure: false,
            ttl: 3600,
        }
    }

    fn limited_route(aid: i64) -> Route {
        Route {
            aid,
            rpm: 1,
            ..Default::default()
        }
    }

    #[test]
    fn injected_credentials_follow_the_selected_transport() {
        let injected = |ty, transport, sealed| account_provider(ty, transport, true, sealed);
        assert_eq!(injected("gpt", None, false), None);
        assert_eq!(injected("openai", Some("gpt"), false), None);
        assert_eq!(
            injected("gpt", Some("site-local"), false),
            Some("site-local")
        );
        assert_eq!(injected("mp-test", None, true), None);
        assert_eq!(injected("mp-test", None, false), Some("mp-test"));
        assert_eq!(account_provider("gpt", None, false, false), Some("gpt"));
        assert_eq!(
            account_provider("mp-test", None, false, true),
            Some("mp-test")
        );
    }

    #[tokio::test]
    async fn expired_probe_candidate_skips_native_inventory_and_injected_quota() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let app = gateway_test_app(&dir.path().join("probe.db"));
        // No tables. A stale job must stop before either inventory or usage SQL.
        let c = Connection::open_in_memory()?;
        let accounts = [json!({"id":1,"api_key":"mock","quota_limit":1})];
        for (kind, injected) in [("gpt", None), ("openai", Some(accounts.as_slice()))] {
            let ch = json!({
                "type":kind,"name":kind,"disabled":false,"kind":"chat","models":["alpha"]
            });
            let audience = RouteFor::MountedProbe(injected, Some(Instant::now()));
            let result = probe_candidate(&app, &c, audience, "alpha", [&ch]);
            assert!(matches!(result, Err(e) if e.1 == "测活超时（15 秒）"));
        }
        Ok(())
    }

    #[test]
    fn mounted_probe_stops_between_quota_batches_before_another_reservation() -> Result<()> {
        let c = Connection::open_in_memory()?;
        let ch = json!({
            "name":"east","type":"openai","disabled":false,"kind":"chat","models":["alpha"]
        });
        let accounts = [
            json!({"id":1,"api_key":"first"}),
            json!({"id":2,"api_key":"limited","quota_limit":1}),
            json!({"id":3,"api_key":"last"}),
        ];
        let end = Instant::now() + Duration::from_millis(100);
        let audience = RouteFor::MountedProbe(Some(&accounts), Some(end));
        let mut seen = Vec::new();
        let result = visit_routes(&c, audience, "alpha", "chat", [&ch], |route| {
            seen.push(route.aid);
            // The first permit is busy when the budget runs out. Continuing
            // to the next account would touch the missing usage table.
            std::thread::sleep(end.saturating_duration_since(Instant::now()));
            true
        });
        assert_eq!(seen, [1]);
        assert_eq!(result.unwrap_err().1, "测活超时（15 秒）");
        Ok(())
    }

    #[test]
    fn mounted_probes_skip_inventory_lookups_and_keep_shared_verification() -> Result<()> {
        // No tables: loading stored credentials or delegated parents must fail.
        let c = Connection::open_in_memory()?;
        let mut ch = json!({
            "name":"gpt","type":"gpt","private":true,"disabled":false,
            "kind":"chat","models":["alpha"]
        });
        let collect = |ch: &Value, accounts: &[Value]| {
            let mut ids = Vec::new();
            visit_routes(
                &c,
                RouteFor::MountedProbe(Some(accounts), None),
                "alpha",
                "chat",
                [ch],
                |r| {
                    assert!(r.injected);
                    ids.push(r.aid);
                    true
                },
            )?;
            Ok::<_, Error>(ids)
        };
        let native = json!({
            "id":7,"api_key":"mock",
            "routing_meta":json!({"pool_gpt_manifest":{"models":["alpha"]}}).to_string()
        });
        assert!(collect(&ch, &[native])?.is_empty());
        ch["type"] = json!("openai");
        ch["name"] = json!("shared");
        ch["shared_key"] = json!(1);
        let accounts = [
            json!({"id":7,"api_key":"mock","routing_meta":r#"{"shared_models":["beta"]}"#}),
            json!({"id":8,"api_key":"mock","routing_meta":r#"{"shared_models":["alpha"]}"#}),
        ];
        assert_eq!(collect(&ch, &accounts)?, [8]);
        assert!(collect(&ch, &[])?.is_empty());
        ch["model_map"] = json!({"alpha":"default-target"});
        let accounts = [
            json!({"id":9,"api_key":"mock","model_routes":{"alpha":"custom-target"},
                "routing_meta":r#"{"verified_models":["default-target"]}"#}),
            json!({"id":10,"api_key":"mock","model_routes":{"alpha":"custom-target"},
                "routing_meta":r#"{"verified_models":["custom-target"]}"#}),
            json!({"id":11,"api_key":"mock",
                "routing_meta":r#"{"verified_models":["default-target"]}"#}),
        ];
        assert_eq!(collect(&ch, &accounts)?, [10, 11]);
        Ok(())
    }

    #[tokio::test]
    async fn abandoned_probe_releases_rpm_until_dispatch_but_live_traffic_keeps_it() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("probe.db");
        let app = gateway_test_app(&path);
        let reserve = || ProbeCandidate::reserve(&app, limited_route(7));
        let first = reserve();
        assert!(first.permit.is_ok());
        assert!(reserve().busy());
        let (sender, receiver) = tokio::sync::oneshot::channel();
        assert!(sender.send(first).is_ok());
        drop(receiver);
        assert!(!app.throttle.lock().unwrap().contains_key("pool:7"));

        let reader = Connection::open(&path)?;
        let failed: Result<()> = read_snapshot(&reader, |_| {
            let selected = reserve();
            assert!(selected.permit.is_ok());
            Err(Error::internal())
        });
        assert!(failed.is_err());
        let selected = reserve();
        assert!(selected.permit.is_ok());
        let stalled = async move {
            let _selected = selected;
            std::future::pending::<()>().await;
        };
        assert!(
            tokio::time::timeout(std::time::Duration::ZERO, stalled)
                .await
                .is_err()
        );
        assert!(!app.active.lock().unwrap().contains_key("account:7"));
        drop(reserve().permitted()?);
        let (route, permit) = reserve().permitted()?;
        assert!(route.send_request(app.client.get("invalid")).await.is_err());
        drop(permit);
        let (route, permit) = reserve().permitted()?;
        let adapter = route.clone();
        adapter.mark_probe_dispatched();
        adapter.mark_probe_dispatched();
        drop(permit);
        assert!(reserve().busy());
        drop(choose(&app, [limited_route(8)].into_iter())?);
        assert!(!app.throttle.lock().unwrap().contains_key("pool:8"));
        let (route, permit) = choose(&app, [limited_route(8)].into_iter())?;
        route.mark_probe_dispatched();
        drop(permit);
        assert!(ProbeCandidate::reserve(&app, limited_route(8)).busy());
        Ok(())
    }

    #[tokio::test]
    async fn cancelled_probe_removes_only_one_hit_in_its_account_and_second() {
        let dir = tempfile::tempdir().unwrap();
        let app = gateway_test_app(&dir.path().join("probe.db"));
        let first = ProbeCandidate::reserve(&app, limited_route(7));
        let waiting = ProbeCandidate::reserve(&app, limited_route(8));
        let at = now();
        let later = at + 60;
        {
            let mut limits = app.throttle.lock().unwrap();
            limits.get_mut("pool:7").unwrap().extend([at, at + 1]);
            prune_throttles(&mut limits, later);
            limits.get_mut("pool:8").unwrap().push(later);
        }
        drop(first);
        drop(waiting);
        let limits = app.throttle.lock().unwrap();
        assert_eq!(limits["pool:7"], [at, at + 1]);
        assert_eq!(limits["pool:8"], [later]);
    }

    #[tokio::test]
    async fn probe_rpm_window_starts_at_first_dispatch() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let app = gateway_test_app(&dir.path().join("probe.db"));
        let start = now();
        let (route, permit) = ProbeCandidate::reserve(&app, limited_route(7)).permitted()?;
        assert!(choose(&app, [limited_route(7)].into_iter()).is_err());
        let probe = route.probe_rpm.as_ref().unwrap();
        probe.settle(|| Some(start + 20));
        probe.settle(|| Some(start + 30));
        drop(permit);
        prune_throttles(&mut app.throttle.lock().unwrap(), start + 60);
        assert_eq!(app.throttle.lock().unwrap()["pool:7"], [start + 20]);
        let admit = |elapsed| record_hit(&app, "pool:7".into(), 1, start + elapsed, false);
        assert!(admit(60).is_err());
        assert!(admit(79).is_err());
        admit(80)?;

        let (cancelled, pending) = ProbeCandidate::reserve(&app, limited_route(8)).permitted()?;
        prune_throttles(&mut app.throttle.lock().unwrap(), start + 120);
        assert!(record_hit(&app, "pool:8".into(), 1, start + 120, false).is_err());
        drop(pending);
        let replacement = ProbeCandidate::reserve(&app, limited_route(8));
        assert!(replacement.permit.is_ok());
        cancelled.mark_probe_dispatched();
        drop(replacement);
        assert!(!app.throttle.lock().unwrap().contains_key("pool:8"));
        Ok(())
    }

    #[tokio::test]
    async fn injected_account_limits_are_separate_per_channel_and_origin() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let app = gateway_test_app(&dir.path().join("probe.db"));
        let stored = Route {
            concurrency: 1,
            ..limited_route(7)
        };
        let _live = choose(&app, [stored].into_iter())?;
        for aid in [0, 7] {
            let east = Route {
                name: "east".into(),
                injected: true,
                concurrency: 1,
                ..limited_route(aid)
            };
            let (route, permit) = ProbeCandidate::reserve(&app, east.clone()).permitted()?;
            let concurrent = Route {
                rpm: 0,
                ..east.clone()
            };
            assert!(ProbeCandidate::reserve(&app, concurrent).busy());
            route.mark_probe_dispatched();
            drop(permit);
            assert!(choose(&app, [east.clone()].into_iter()).is_err());
            let west = Route {
                name: "west".into(),
                ..east
            };
            drop(choose(&app, [west].into_iter())?);
        }
        Ok(())
    }

    #[tokio::test]
    async fn stock_quota_batches_preserve_order_windows_and_resets() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("quota.db");
        let app = gateway_test_app(&path);
        let c = Connection::open(&path)?;
        write(&c, |tx| {
            channels::save(
                tx,
                &json!({"name":"west","base_url":"http://127.0.0.1:1/v1","models":["alpha"]}),
                None,
            )?;
            tx.execute_batch(r#"
                WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM seq WHERE n<520)
                INSERT INTO accounts(id,channel,identity,secret,status,group_ids,quota_limit,quota_daily_limit,quota_weekly_limit,window_cost_limit)
                SELECT n,'west','fixture-'||n,'{"api_key":"mock-key"}','active','[1]',
                       CASE WHEN n%2=1 THEN 2 ELSE 0 END, n=256, n=257, n=512 FROM seq;
                UPDATE accounts SET quota_limit=0 WHERE id=257;
            "#)?;
            let at = now();
            for (id, elapsed) in [
                (1, 8 * 86400),
                (256, 0),
                (257, 6 * 86400),
                (511, 0),
                (512, 10),
                (519, 0),
            ] {
                tx.execute("INSERT INTO usage_logs(user_id,model,upstream_account_id,account_cost,created_at) VALUES(1,'alpha',?,2,?)", params![id,at-elapsed])?;
            }
            tx.execute("UPDATE accounts SET quota_reset_log_id=(SELECT max(id) FROM usage_logs) WHERE id=511", [])?;
            let group = json!({"id":1});
            let expected = (1..=520)
                .filter(|id| ![1, 256, 257, 512, 519].contains(id))
                .collect::<Vec<_>>();
            for audience in [RouteFor::User(&group, None), RouteFor::Monitor] {
                let routes = routes(tx, audience, "alpha", "chat", channels::load(tx)?)?;
                assert_eq!(routes.iter().map(|r| r.aid).collect::<Vec<_>>(), expected);
            }
            tx.execute_batch(
                "UPDATE accounts SET concurrency=1,quota_limit=3,
                 quota_daily_limit=3,quota_weekly_limit=3,window_cost_limit=3",
            )?;
            let mut occupied = (1..=520)
                .map(|id| Permit::acquire(&app, format!("account:{id}"), 1))
                .collect::<Result<Vec<_>>>()?;
            assert!(still_unavailable(&app, tx, "west", "alpha", "账号繁忙")?);
            drop(occupied.pop());
            assert!(!still_unavailable(&app, tx, "west", "alpha", "账号繁忙")?);
            Ok(())
        })
    }

    #[tokio::test]
    async fn monitor_and_model_list_read_one_inventory_during_channel_reset() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("monitor.db");
        let app = gateway_test_app(&path);
        let reader = Connection::open(&path)?;
        let writer = Connection::open(&path)?;
        let mut config =
            json!({"name":"west","base_url":"http://127.0.0.1:1/v1","models":["alpha","beta"]});
        write(&writer, |tx| {
            channels::save(tx, &config, None)?;
            for i in 1..=75 {
                tx.execute(
                    "INSERT INTO accounts(channel,identity,secret,status,meta,group_ids)
                    VALUES('west', ?, ?, 'active', ?, '[1]')",
                    params![
                        format!("fixture-{i}"),
                        json!({"api_key":"mock-key"}).to_string(),
                        json!({"model_routes":{"alpha":"alpha"}}).to_string()
                    ],
                )?;
            }
            Ok(())
        })?;
        let group = json!({"id":1,"status":"active"});
        read_snapshot(&reader, |tx| {
            let inventory = channels::load(tx)?;
            config["models"] = json!(["alpha", "gamma"]);
            write(&writer, |other| {
                channels::save(other, &config, Some("west"))
            })?;
            // The old inventory includes beta but the old account selections
            // exclude it. Combining those models with the new rows is invalid.
            let mut seen = 0;
            visit_routes(tx, RouteFor::Monitor, "beta", "chat", inventory, |_| {
                seen += 1;
                true
            })?;
            assert_eq!(seen, 0);
            assert!(!keys::available(tx, &group)?.contains("beta"));
            assert_eq!(
                pool::test_channel(tx, 1, &Value::Null)?["models"],
                json!(["alpha"])
            );
            assert!(!tx.is_autocommit());
            Ok(())
        })?;
        assert!(reader.is_autocommit());
        assert!(!keys::available(&reader, &group)?.contains("beta"));
        assert_eq!(
            read_snapshot(&reader, |tx| pool::test_channel(tx, 1, &Value::Null))?["models"],
            json!(["alpha", "gamma"])
        );
        assert_eq!(
            scalar(
                &reader,
                "SELECT count(*) FROM accounts WHERE json_extract(meta,'$.model_routes') IS NOT NULL",
                []
            )?,
            0
        );
        // Quota checks must not interrupt the ordered scan. Stop immediately
        // when the caller can reserve a slot after 34 busy accounts.
        writer.execute("UPDATE accounts SET concurrency=1", [])?;
        writer.execute("UPDATE accounts SET quota_limit=1 WHERE id=35", [])?;
        let reserve = |id| Permit::acquire(&app, format!("account:{id}"), 1);
        let mut held = (1..=34).map(reserve).collect::<Result<Vec<_>>>()?;
        let pick = || {
            read_snapshot(&reader, |tx| {
                monitor_choice(
                    &app,
                    tx,
                    now(),
                    "alpha",
                    channels::load(tx)?,
                    None,
                    &mut BusyAccounts::default(),
                )
            })
        };
        assert_eq!(pick()?.unwrap().0.aid, 35);
        read_snapshot(&reader, |tx| {
            let mut seen = vec![];
            visit_routes(
                tx,
                RouteFor::Monitor,
                "alpha",
                "chat",
                channels::load(tx)?,
                |route| {
                    seen.push(route.aid);
                    seen.len() < 35
                },
            )?;
            assert_eq!(seen, (1..=35).collect::<Vec<_>>());
            Ok(())
        })?;
        writer.execute("INSERT INTO usage_logs(user_id,model,upstream_account_id,account_cost,created_at) VALUES(1,'alpha',35,1,?)", [now()])?;
        assert_eq!(pick()?.unwrap().0.aid, 36);
        for audience in [RouteFor::Monitor, RouteFor::User(&group, None)] {
            let candidates = routes(&reader, audience, "alpha", "chat", channels::load(&reader)?)?;
            assert_eq!(candidates.len(), 74);
            assert_eq!(candidates[34].aid, 36);
        }
        writer.execute(
            "UPDATE accounts SET quota_reset_log_id=(SELECT max(id) FROM usage_logs) WHERE id=35",
            [],
        )?;
        let restored = routes(
            &reader,
            RouteFor::Monitor,
            "alpha",
            "chat",
            channels::load(&reader)?,
        )?;
        assert_eq!(restored.len(), 75);
        assert_eq!(restored[34].aid, 35);
        assert_eq!(pick()?.unwrap().0.aid, 35);
        held.extend((35..=75).map(reserve).collect::<Result<Vec<_>>>()?);
        assert!(matches!(pick()?, Err("账号繁忙")));
        drop(held.swap_remove(0));
        assert_eq!(pick()?.unwrap().0.aid, 1);
        Ok(())
    }

    #[tokio::test]
    async fn monitor_preserves_unavailable_model_during_other_model_spend() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("monitor.db");
        let cfg = gateway_test_config(&path);
        let (app, c, other) = if let Ok(url) = std::env::var("BITAPI_PG_TEST_URL") {
            let target = crate::test_postgres::test_database(&url).await;
            let url = target.as_str();
            (
                App::open_postgres(cfg, url).unwrap(),
                Connection::postgres(url)?,
                Connection::postgres(url)?,
            )
        } else {
            (
                App::open(cfg).unwrap(),
                Connection::open(&path)?,
                Connection::open(&path)?,
            )
        };
        put_setting(&c, "published_site", &json!({"features":{"probes":true}}))?;
        c.execute_batch(r#"
            INSERT INTO channels(name,type,base_url,models)
                VALUES('west','openai','http://127.0.0.1:1/v1','["alpha","beta"]');
            INSERT INTO accounts(channel,identity,secret,status,meta)
                VALUES('west','fixture','{"api_key":"mock"}','active','{"model_routes":{"beta":"beta"}}');"#)?;
        let select = |model| -> Result<_> {
            let MonitorPlan::Unavailable(pending) = select_monitor(&app, &c, "west", model, now())?
            else {
                panic!("expected unavailable model {model}");
            };
            Ok(pending)
        };
        let charge = |cost: i64| {
            other.execute(
            "INSERT INTO usage_logs(user_id,channel,model,upstream_account_id,account_cost,created_at)
             VALUES(1,'west','beta',1,?,?)", params![cost,now()])
        };
        let alpha = select("alpha")?;
        charge(1)?;
        assert!(write(&c, |tx| alpha.current(&app, tx, "west", "alpha"))?);
        // A correction that frees quota must still invalidate an observation.
        other.execute("UPDATE accounts SET quota_limit=1 WHERE id=1", [])?;
        let beta = select("beta")?;
        charge(-1)?;
        assert!(!write(&c, |tx| beta.current(&app, tx, "west", "beta"))?);
        assert!(matches!(
            prepare_monitor(&app, &c, "west", "beta")?,
            MonitorOutcome::Ready(_)
        ));
        Ok(())
    }

    #[tokio::test]
    async fn monitor_rechecks_empty_and_busy_before_recording() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("monitor.db");
        let app = gateway_test_app(&path);
        let c = Connection::open(&path)?;
        c.execute(
            "INSERT INTO channels(name,type,base_url,models) VALUES('west','openai','http://127.0.0.1:1/v1','[\"alpha\"]')",
            [],
        )?;
        let confirm = |reason| {
            write(&c, |tx| {
                still_unavailable(&app, tx, "west", "alpha", reason)
            })
        };
        assert!(confirm("暂无可用账号")?);
        put_setting(&c, "published_site", &json!({"features":{"probes":true}}))?;
        let MonitorPlan::Unavailable(empty) = select_monitor(&app, &c, "west", "alpha", now() - 1)?
        else {
            panic!("expected an empty channel")
        };
        assert!(write(&c, |tx| empty.record(&app, tx, "west", "alpha"))?.is_none());
        assert_eq!(scalar(&c, "SELECT count(*) FROM model_status", [])?, 0);
        let other = Connection::open(&path)?;
        other.execute(
            "INSERT INTO accounts(channel,identity,secret,status,concurrency,base_rpm)
             VALUES('west','test','{\"api_key\":\"mock\"}','active',1,1)",
            [],
        )?;
        assert!(!write(&c, |tx| empty.current(&app, tx, "west", "alpha"))?);
        // Only the clock changes between the eligibility scan and the write.
        let ready = now();
        other.execute("UPDATE accounts SET temp_until=? WHERE id=1", [ready])?;
        let MonitorPlan::Unavailable(cooling) =
            select_monitor(&app, &c, "west", "alpha", ready - 1)?
        else {
            panic!("should still be cooling down at selection time")
        };
        assert_eq!(cooling.observed_at, ready - 1);
        assert!(write(&c, |tx| cooling.record(&app, tx, "west", "alpha"))?.is_none());
        assert!(matches!(
            prepare_monitor(&app, &c, "west", "alpha")?,
            MonitorOutcome::Ready(_)
        ));
        assert_eq!(scalar(&c, "SELECT count(*) FROM model_status", [])?, 0);
        assert_eq!(scalar(&c, "SELECT count(*) FROM service_incidents", [])?, 0);
        assert!(!confirm("暂无可用账号")?);
        let stored = Permit::acquire(&app, "account:1".into(), 1)?;
        assert!(confirm("账号繁忙")?);
        let MonitorPlan::Unavailable(occupied) = select_monitor(&app, &c, "west", "alpha", now())?
        else {
            panic!("expected a busy channel")
        };
        assert!(write(&c, |tx| occupied.current(&app, tx, "west", "alpha"))?);
        let injected = |name: &str| {
            reserve_account(
                &app,
                &Route {
                    name: name.into(),
                    aid: 1,
                    injected: true,
                    ..Default::default()
                },
            )
            .map_err(|(e, _)| e)
        };
        let _west = injected("west")?;
        let _east = injected("east")?;
        let call = Call {
            method: "GET".into(),
            path: "/api/ops/services".into(),
            q: Default::default(),
            headers: Default::default(),
            ip: "127.0.0.1".parse().unwrap(),
            body: Value::Null,
            models: vec![],
            session_uid: None,
            audio: None,
            image_edit: None,
            upstream_ws: None,
        };
        let services =
            monitor::incidents::handle(&app, &c, &call, &json!({"role":"admin"}), "services", &[])?;
        let west = &services["items"][0];
        assert_eq!(west["channel"], "west");
        assert_eq!(west["accounts"], 1);
        assert_eq!(west["active"], 1);
        assert_eq!(west["inflight"], 2);
        drop(stored);
        assert!(!confirm("账号繁忙")?);
        assert!(!write(&c, |tx| occupied.current(&app, tx, "west", "alpha"))?);
        assert!(!app.throttle.lock().unwrap().contains_key("pool:1"));
        assert!(!app.active.lock().unwrap().contains_key("account:1"));
        Ok(())
    }

    #[test]
    fn rpm_cleanup_preserves_longer_auth_and_redemption_limits() {
        let mut limits = HashMap::from([
            ("rpm:1".into(), vec![3940]),
            ("pool:2".into(), vec![3999]),
            ("mcp:1".into(), vec![3930]),
            ("account:user@example.org".into(), vec![3500]),
            ("redeem:1".into(), vec![401]),
            ("register:ip:local".into(), vec![400]),
        ]);
        prune_throttles(&mut limits, 4000);
        assert_eq!(limits.len(), 3);
        assert_eq!(limits["pool:2"], [3999]);
        assert_eq!(limits["account:user@example.org"], [3500]);
        assert_eq!(limits["redeem:1"], [401]);
    }

    #[test]
    fn session_affinity_only_breaks_ties_and_preserves_continuations() {
        let route = |name: &str, aid, account_priority| Route {
            provider: name.into(),
            name: name.into(),
            aid,
            account_priority,
            ..Default::default()
        };
        let mut routes = [
            route("openai", 7, 1),
            route("gpt", 1, 1),
            route("gpt", 2, 1),
            route("gpt", 3, 2),
            route("backup", 8, 1),
        ];
        let ids = |r: &[Route]| r.iter().map(|v| v.aid).collect::<Vec<_>>();
        for hint in ["one", "two", "three", "four"] {
            prefer_cache_session(&mut routes, hint, None, Some("model"));
            let first = ids(&routes);
            assert_eq!((first[0], first[3], first[4]), (7, 3, 8));
            assert!(routes[0].codex_session.is_empty());
            assert_eq!(routes[1].codex_session.len(), 64);
            routes.swap(1, 2);
            prefer_cache_session(&mut routes, hint, None, Some("model"));
            assert_eq!(ids(&routes), first);
        }
        prefer_cache_session(&mut routes, "four", Some(3), Some("model"));
        assert_eq!(routes[0].aid, 3);
        assert_eq!(routes[1].aid, 7);
    }

    #[test]
    fn compatible_chat_affinity_stays_inside_the_eligible_tier() {
        for provider in ["openai", "anthropic-messages", "gemini"] {
            let route = |name: &str, aid, account_priority| Route {
                provider: provider.into(),
                name: name.into(),
                aid,
                account_priority,
                ..Default::default()
            };
            let mut routes = [
                route("ag", 1, 1),
                route("ag", 2, 1),
                route("ag", 3, 2),
                route("backup", 4, 1),
            ];
            let mut first = std::collections::HashSet::new();
            for n in 0..32 {
                let session = n.to_string();
                prefer_cache_session(&mut routes, &session, None, Some("model"));
                let winner = routes[0].aid;
                first.insert(winner);
                routes.swap(0, 1);
                prefer_cache_session(&mut routes, &session, None, None);
                assert_ne!(routes[0].aid, winner);
                prefer_cache_session(&mut routes, &session, None, Some("model"));
                assert_eq!(
                    (routes[0].aid, routes[2].aid, routes[3].aid),
                    (winner, 3, 4)
                );
                assert!(routes.iter().all(|r| r.codex_session.is_empty()));
            }
            assert_eq!(first.len(), 2);
        }
    }

    #[test]
    fn tool_history_requires_capable_routes_without_fresh_tool_declarations() {
        for (wire, input) in [
            (
                Wire::Chat,
                json!({"messages":[{"role":"assistant","tool_calls":[{"id":"a"}]}]}),
            ),
            (
                Wire::Chat,
                json!({"messages":[{"role":"function","name":"run","content":"ok"}]}),
            ),
            (Wire::Chat, json!({"functions":[{"name":"run"}]})),
            (
                Wire::Chat,
                json!({"messages":[{"role":"assistant","function_call":{"name":"f"}}]}),
            ),
            (
                Wire::Messages,
                json!({"messages":[{"role":"user","content":[{"type":"tool_result","tool_use_id":"a","content":"ok"}]}]}),
            ),
            (
                Wire::Responses,
                json!({"input":[{"type":"function_call","name":"run","call_id":"a","arguments":"{}"}]}),
            ),
        ] {
            assert!(protocol::needs_tool_history(&wire.request(&input).unwrap()));
        }
        assert!(!protocol::needs_tool_history(
            &json!({"messages":[{"role":"assistant","content":"hi","tool_calls":[]}],"tool_choice":"none"})
        ));
    }

    #[test]
    fn stream_required_detection_is_explicit_and_bounded_by_status() {
        assert!(stream_required(
            400,
            br#"{"error":{"code":"stream_required"}}"#
        ));
        assert!(stream_required(
            422,
            br#"{"error":{"message":"stream is required"}}"#
        ));
        assert!(stream_required(
            400,
            br#"{"error":{"message":"Request rejected: Stream must be true."}}"#
        ));
        for message in [
            "upstream is required",
            "upstream must be true",
            "stream_required_fields",
        ] {
            let body = json!({"error":{"code":"upstream_required","message":message}});
            assert!(!stream_required(400, body.to_string().as_bytes()));
        }
        assert!(!stream_required(
            400,
            br#"{"error":{"message":"invalid model"}}"#
        ));
        assert!(!stream_required(
            500,
            br#"{"error":{"code":"stream_required"}}"#
        ));
    }

    #[test]
    fn priority_precedes_weight_and_zero_weight_is_fallback() {
        assert!(route_rank(10, 0, 0.95) < route_rank(0, 100, 0.01));
        assert!(route_rank(0, 1, 0.999) < route_rank(0, 0, 0.01));
        assert!(route_rank(0, 9, 0.5) < route_rank(0, 1, 0.5));
        assert!(route_rank(0, 1, 0.) < route_rank(0, 1, 0.1));
    }
}
