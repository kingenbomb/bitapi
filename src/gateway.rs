//! OpenAI-compatible forwarding. Never keep a database connection across network I/O.
use crate::protocol::{Bridge, Wire};
mod codex;
pub(crate) mod diagnostics;
pub(crate) mod responses;

pub(crate) mod socket;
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
use std::{cmp::Reverse, time::Instant};
use tokio::sync::mpsc;

struct Permit {
    app: App,
    key: String,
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
        })
    }
}
impl Drop for Permit {
    fn drop(&mut self) {
        if let Ok(mut active) = self.app.active.lock()
            && let Some(n) = active.get_mut(&self.key)
        {
            *n -= 1;
            if *n <= 0 {
                active.remove(&self.key);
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
    });
}
pub fn throttle(app: &App, key: String, limit: i64) -> Result<()> {
    if limit <= 0 {
        return Ok(());
    }
    let at = now();
    let mut map = app.throttle.lock().map_err(|_| Error::internal())?;
    let history = map.entry(key).or_default();
    history.retain(|x| *x > at - 60);
    if history.len() as i64 >= limit {
        return Err(Error::limited());
    }
    history.push(at);
    Ok(())
}
#[derive(Clone)]
#[cfg_attr(test, derive(Default))]
pub struct Route {
    provider: String,
    policy: Value,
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
    headers: Value,
    param_override: Value,
    // chat_path ends in /responses: a responses-only upstream behind a plain
    // openai channel; request/response are translated chat<->Responses.
    responses_upstream: bool,
    pub timeout: u64,
    pub aid: i64,
    account_priority: i64,
    codex_session: String,
    concurrency: i64,
    rpm: i64,
    multiplier: f64,
}
// Zero-weight channels are fallback candidates within their priority tier.
fn route_rank(priority: i64, weight: i64, draw: f64) -> (Reverse<i64>, bool, u64) {
    let rank = -(-draw).ln_1p() / weight.max(1) as f64;
    (Reverse(priority), weight == 0, rank.to_bits())
}

enum RouteFor<'a> {
    User(&'a Value),
    AdminTest(Option<i64>),
    AdminFallback(&'a diagnostics::ProbeOrder<'a>),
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
    let user = matches!(audience, RouteFor::User(_));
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
    let route = format!("(json_extract(meta,'$.model_routes')::jsonb ->> {key}::text)");
    let selected = if int(&ch["shared_key"]) != 0 {
        format!("{route} IS NOT NULL")
    } else {
        let target = param(json!(ch["model_map"][model].as_str().unwrap_or(model)));
        format!("{route}={target}")
    };
    let limits = pool::quota_conditions(args);
    format!(
        " AND CASE WHEN {}
        THEN CASE WHEN {groups} AND CASE
            WHEN json_extract(meta,'$.model_routes') IS NULL THEN {inherited}
            WHEN json_valid(json_extract(meta,'$.model_routes')) THEN {selected}
            ELSE FALSE END THEN TRUE {limits} ELSE FALSE END
        ELSE TRUE END",
        *pool::HAS_LIMITS
    )
}

// Native eligibility depends on the account manifest, aliases and delegation.
// Once the first limited route is reached, keep its successors in order until
// the cursor closes. A probe can stop after the small prefix as before.
fn visit_deferred_native(
    c: &Connection,
    pending: &mut Vec<(Route, bool)>,
    visit: &mut impl FnMut(Route) -> bool,
) -> Result<bool> {
    if pending.is_empty() {
        return Ok(true);
    }
    let ids = pending
        .iter()
        .filter_map(|(route, limited)| limited.then_some(route.aid))
        .collect::<Vec<_>>();
    let blocked = pool::over_limit_ids(c, &ids)?;
    Ok(pending
        .drain(..)
        .all(|(route, _)| blocked.contains(&route.aid) || visit(route)))
}

// Live requests keep the whole failover order. A diagnostic probe needs only
// one permit and can stop before loading any more account credentials.
fn visit_routes(
    c: &Connection,
    audience: RouteFor<'_>,
    model: &str,
    kind: &str,
    candidates: impl IntoIterator<Item = Value>,
    mut visit: impl FnMut(Route) -> bool,
) -> Result<()> {
    // Explicit admin tests may spend a contributed key's upstream quota.
    // Automatic model monitoring must never use these keys.
    let testing = matches!(
        audience,
        RouteFor::AdminTest(_) | RouteFor::AdminFallback(_)
    );
    let (group, test_account, allow_shared, fallback) = match audience {
        RouteFor::User(id) => (Some(id), None, kind == "chat", None),
        RouteFor::AdminTest(id) => (None, id, kind == "chat", None),
        RouteFor::AdminFallback(order) => (None, None, kind == "chat", Some(order)),
        RouteFor::Monitor => (None, None, false, None),
    };
    let mut chs = candidates
        .into_iter()
        .filter(|r| {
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
                && (int(&r["shared_key"]) == 0 || (allow_shared && sharing::supports_protocol(r)))
                && channels::has(&r["models"], model)
                && !channels::has(&r["paused_models"], model)
        })
        .collect::<Vec<_>>();
    // Circuit gating happens only after account eligibility is known, so an
    // account-less half-open channel can never consume a probe lease.
    // Exponential races give a weighted permutation within a priority tier.
    chs.sort_by_cached_key(|r| route_rank(int(&r["priority"]), int(&r["weight"]), rand::random()));
    for ch in chs {
        let private = ch["private"] == true;
        let ext = edition::current().channels.filter(|_| private);
        let transport = ext.and_then(|e| e.transport(&ch));
        let injected = ext
            .filter(|_| test_account.is_none())
            .and_then(|e| e.accounts(&ch));
        let assigned = if ch["type"] == "gpt" {
            pool::native::assigned_parents(c, model)?
        } else {
            Default::default()
        };
        let postgres = injected.is_none() && c.is_postgres();
        let batch_native = postgres && ch["type"] == "gpt";
        let mut deferred = Vec::new();
        let mut stmt;
        let mut pending = None;
        let mut cursor = None;
        let mut buffered = if let Some(list) = injected {
            list.into_iter()
        } else {
            let include_unassigned = group.is_none_or(|g| g["id"] == 0);
            let mut args = vec![
                ch["name"].clone(),
                json!(now()),
                json!(test_account),
                json!(allow_shared && sharing::supports_protocol(&ch)),
                json!(int(&ch["shared_key"])),
                json!(private),
                json!(edition::current().legacy_accounts),
                json!(testing),
                json!(include_unassigned),
            ];
            let (accounts, order) = if let Some(plan) = fallback {
                args.push(Value::String(
                    serde_json::to_string(&plan.ranks).map_err(|_| Error::internal())?,
                ));
                (
                    "accounts base JOIN (SELECT CAST(key AS BIGINT) picked_id, CAST(value AS INTEGER) model_rank FROM json_each(?10)) picked ON base.id=picked.picked_id",
                    "model_rank,priority,last_used_at,last_check,id",
                )
            } else {
                ("accounts base", "priority,last_used_at,last_check,id")
            };
            let limits = if !postgres || batch_native {
                String::new()
            } else if fallback.is_some() {
                // Membership was resolved on this snapshot before ranking.
                pool::quota_conditions(&mut args)
            } else {
                postgres_route_limits(&mut args, &ch, group, model)
            };
            let api_key = pool::STATIC_KEY_SQL;
            let columns = format!("SELECT id,identity,priority,group_ids,json_extract(meta,'$.model_routes') model_routes,concurrency,rate_multiplier,base_rpm,{},quota_reset_log_id,
            coalesce({api_key},case when ?6 then token end) api_key,
            CASE WHEN json_type(secret,'$.magpie')='text' THEN json_extract(secret,'$.magpie') END magpie,
            CASE WHEN channel='gpt' AND ((?7 AND (token IS NOT NULL OR json_type(secret,'$.access_token')='text' OR json_type(secret,'$.refresh_token')='text')) OR json_type(secret,'$.native')='text' OR json_type(meta,'$.parent_account_id')='integer') THEN meta WHEN ?8 AND ?5=1 THEN meta END routing_meta,proxy_id,(SELECT url FROM pool_proxies p WHERE p.id=base.proxy_id AND p.enabled=1) proxy", *pool::QUOTA_COLUMNS);
            let source = format!("{accounts} WHERE channel=?1
            AND ((?3 IS NULL AND status='active') OR id=?3)
            AND (?9 OR group_ids<>'[]')
            AND (coalesce(proxy_id,0)=0 OR EXISTS(SELECT 1 FROM pool_proxies p WHERE p.id=base.proxy_id AND p.enabled=1 AND p.url!='')) AND coalesce(json_extract(meta,'$.admin_paused'),0)=0
            AND (coalesce(json_extract(meta,'$.shared_by'),0)=0 OR ?4)
            AND coalesce(json_extract(meta,'$.shared_key'),0)=?5 AND (?5=0 OR coalesce(proxy_id,0)=0)
            AND temp_until<=?2 AND upstream_until<=?2 AND (auto_pause_on_expired=0 OR account_expires_at=0 OR account_expires_at>?2)");
            let mut prefix = Vec::new();
            let sql = if postgres && group.is_none() && test_account.is_none() {
                // PostgreSQL can evaluate quota sums before sorting the full pool.
                // Try the first candidates in order, then stream the remainder
                // on the same snapshot only if no permit has been obtained.
                const FIRST: usize = 16;
                let page = |window: &str| {
                    format!(
                        "{columns} FROM (SELECT * FROM {source} ORDER BY {order} {window}) base
                     WHERE TRUE {limits} ORDER BY {order}"
                    )
                };
                prefix = rows(
                    c,
                    &page(&format!("LIMIT {FIRST}")),
                    crate::storage::params_from_iter(args.iter().map(bind)),
                )?;
                page(&format!("OFFSET {FIRST}"))
            } else {
                format!("{columns} FROM {source} {limits} ORDER BY {order}")
            };
            stmt = c.prepare_cached(&sql)?;
            pending = Some((&mut stmt, args));
            prefix.into_iter()
        };
        let mut attempted = None;
        let mut selections = channels::selections::SelectionCache::default();
        loop {
            let account = if let Some(account) = buffered.next() {
                account
            } else {
                if let Some((stmt, args)) = pending.take() {
                    if !visit_deferred_native(c, &mut deferred, &mut visit)? {
                        return Ok(());
                    }
                    cursor =
                        Some(stmt.query(crate::storage::params_from_iter(args.iter().map(bind)))?);
                }
                let Some(data) = &mut cursor else { break };
                let Some(record) = data.next_row()? else {
                    break;
                };
                row(&record)?
            };
            let model = if let Some(plan) = fallback {
                let id = plan.model(int(&account["id"]))?;
                // Busy Keys on the earliest eligible model must still yield 429.
                if attempted.is_some_and(|prior| prior != id) {
                    return Ok(());
                }
                id
            } else {
                model
            };
            if testing
                && int(&ch["shared_key"]) != 0
                && !sharing::verified_for_test(
                    &ch,
                    &decode(&account["routing_meta"], Value::Null),
                    model,
                )
            {
                continue;
            }
            let groups = decode(&account["group_ids"], Value::Null);
            if group.is_some_and(|g| !pool::permits(g, &groups)) {
                continue;
            }
            let sealed = account["magpie"].is_string();
            let plugin = channels::magpie_channel(&ch);
            let native = ch["type"] == "gpt";
            let mut policy = Value::Null;
            let routes = selections.routes(&account["model_routes"]);
            let Some(target) = channels::key_target(&ch, routes, model) else {
                continue;
            };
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
                policy = meta["gpt_settings"].clone();
                if meta["quota_dimension"] == "spark" {
                    policy["image_tool"] = json!("disabled");
                }
                if kind == "compact" && policy["compact_mode"] == "disabled" {
                    continue;
                }
                let override_name = if kind == "compact" {
                    policy["compact_model_mapping"][model].as_str()
                } else {
                    None
                };
                mapped = override_name
                    .or_else(|| policy["model_mapping"][model].as_str())
                    .unwrap_or(model)
                    .to_owned();
            }
            if (plugin && (kind != "chat" || int(&account["proxy_id"]) != 0))
                || (sealed && (!plugin || text(&account["magpie"]).is_empty()))
                || (!native
                    && !sealed
                    && ext.is_none_or(|e| e.needs_key(&ch))
                    && text(&account["api_key"]).is_empty())
            {
                continue;
            }
            if !postgres && pool::over_limit(c, &account)? {
                continue;
            }
            let timeout = match int(&ch["timeout"]) {
                0 => 180,
                t => t.clamp(1, 3600) as u64,
            };
            let limit = int(&account["concurrency"]);
            let route = Route {
                provider: transport.unwrap_or_else(|| text(&ch["type"])).into(),
                mounted_renewal: None,
                base: text(&ch["base_url"]).into(),
                sealed,
                identity: text(&account["identity"]).into(),
                shared: int(&ch["shared_key"]) != 0,
                proxy: text(&account["proxy"]).into(),
                name: text(&ch["name"]).into(),
                url: if let Some(url) = ext.and_then(|e| e.url(kind)) {
                    url.to_owned()
                } else {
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
                },
                mapped,
                policy,
                secret: text(&account[if sealed { "magpie" } else { "api_key" }]).into(),
                headers: ch["headers"].clone(),
                param_override: ch["param_override"].clone(),
                responses_upstream: kind == "chat"
                    && ch["type"] == "openai"
                    && transport.is_none()
                    && text(&ch["chat_path"])
                        .trim()
                        .trim_end_matches('/')
                        .ends_with("/responses"),
                timeout,
                aid: int(&account["id"]),
                account_priority: int(&account["priority"]),
                codex_session: String::new(),
                concurrency: if limit > 0 {
                    limit
                } else {
                    int(&ch["key_concurrency"])
                },
                rpm: int(&account["base_rpm"]),
                multiplier: account["rate_multiplier"].as_f64().unwrap_or(1.),
            };
            attempted = Some(model);
            let limited = batch_native && pool::has_limits(&account);
            if limited || !deferred.is_empty() {
                deferred.push((route, limited));
            } else if !visit(route) {
                return Ok(());
            }
        }
        drop(cursor);
        if !visit_deferred_native(c, &mut deferred, &mut visit)? {
            return Ok(());
        }
    }
    Ok(())
}
async fn route_client(app: &App, route: &Route) -> Result<reqwest::Client> {
    if route.shared {
        channels::public_client(&channels::base(&route.url)?).await
    } else {
        proxies::client(app, &route.proxy)
    }
}
type Sender = mpsc::Sender<std::io::Result<Bytes>>;
struct RequestState {
    continuation: Option<responses::History>,
    shared: bool,
    app: App,
    ticket: Ticket,
    started: Instant,
    permit: Permit,
    slot: Permit,
    out: Outcome,
    circuit_token: Option<String>,
    upstream_failure: bool,
}
impl RequestState {
    fn record(&mut self, v: &mut Value) -> Result<()> {
        if self.shared
            && let Some(fields) = v.as_object_mut()
        {
            fields.remove("usage");
        }
        if v["usage"].is_object() {
            self.out.usage = v["usage"].clone();
        }
        if !v["error"].is_null() {
            return Err(provider_error(Error::upstream("上游返回错误"), &v["error"]));
        }
        for choice in v["choices"].as_array().into_iter().flatten() {
            let msg = choice.get("delta").unwrap_or(&choice["message"]);
            for part in [
                &msg["content"],
                &msg["reasoning_content"],
                &msg["reasoning"],
                &choice["text"],
            ] {
                if let Some(s) = part.as_str() {
                    self.out.output.push_str(s);
                }
            }
            for t in msg["tool_calls"].as_array().into_iter().flatten() {
                self.out.output.push_str(text(&t["function"]["name"]));
                self.out.output.push_str(text(&t["function"]["arguments"]));
            }
        }
        if !self.out.output.is_empty() && self.out.first.is_none() {
            self.out.first = Some(self.started.elapsed().as_millis() as i64);
        }
        if self.out.output.len() > 16 * 1024 * 1024 {
            return Err(Error::upstream("上游内容过长"));
        }
        Ok(())
    }
    async fn fail(mut self, error: Error) -> Result<Response> {
        self.out.http_status = Some(error.0.as_u16());
        self.out
            .failure_reason
            .get_or_insert_with(|| error.log_reason());
        self.finish("error").await?;
        Err(error)
    }
    fn stream_error(&mut self, error: Error) -> &'static str {
        self.out.failure_reason = Some(error.log_reason());
        "error"
    }
    async fn finish(mut self, reason: &'static str) -> Result<()> {
        let name = self.out.channel.clone();
        if reason == "done"
            || self.upstream_failure
            || matches!(reason, "eof" | "idle_timeout" | "scanner_error")
        {
            channels::record_circuit(&self.app, name, self.circuit_token.take(), reason == "done")
                .await;
        } else {
            channels::release_probe(&self.app, name, self.circuit_token.take()).await;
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
        let alerts = &self.app.alerts;
        let channel = alerts.target.is_some().then(|| self.out.channel.clone());
        let result = self.ticket.settle(&self.app.db, self.out).await;
        drop((self.permit, self.slot));
        let actual = result?;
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
    ) {
        let names = res.extensions_mut().remove::<codex::Namespaces>();
        let mut stream = res.bytes_stream();
        let mut parser = Events::default();
        let mut decoder = codex::Decoder::default();
        let mut terminal = None;
        let reason = 'read: loop {
            let chunk = tokio::select! {
                _=tx.closed()=>break "client_gone",
                item=stream.next()=>match item{Some(Ok(bytes))=>bytes,Some(Err(e))=>break if e.is_timeout(){"idle_timeout"}else{"scanner_error"},None=>break "eof"}
            };
            for &byte in chunk.iter() {
                let event = match parser.push(byte) {
                    Ok(Some(data)) => data,
                    Ok(None) => continue,
                    Err(e) => {
                        self.out.failure_reason = Some(e.log_reason());
                        break 'read "scanner_error";
                    }
                };
                if event.trim() == "[DONE]" {
                    break 'read if native.is_some() { "error" } else { "done" };
                }
                let mut value = match serde_json::from_str::<Value>(&event) {
                    Ok(v) if v.is_object() => v,
                    _ => {
                        self.out.failure_reason = Some("上游事件不是有效的 JSON 对象".into());
                        break 'read "scanner_error";
                    }
                };
                let done = if let Some(wire) = native {
                    let done = match codex::terminal(&value) {
                        Ok(v) => v,
                        Err(e) => break 'read self.stream_error(e),
                    };
                    if wire == Wire::Responses {
                        if let Some(names) = &names {
                            names.restore(&mut value)
                        }
                        if value["response"].is_object() {
                            value["response"]["model"] = json!(self.ticket.model)
                        }
                        if done {
                            let result = &value["response"];
                            let mut chat = match codex::completion(result) {
                                Ok(v) => v,
                                Err(e) => break 'read self.stream_error(e),
                            };
                            self.out.output.clear();
                            if let Err(e) = self.record(&mut chat) {
                                break 'read self.stream_error(e);
                            }
                            terminal = Some((codex::frame(&value), value["response"].take()));
                            break 'read "done";
                        }
                        if let Some(part) = value["delta"].as_str() {
                            self.out
                                .first
                                .get_or_insert_with(|| self.started.elapsed().as_millis() as i64);
                            self.out.output.push_str(part);
                            if self.out.output.len() > 16 * 1024 * 1024 {
                                break 'read self.stream_error(Error::upstream("上游内容过长"));
                            }
                        }
                        match tokio::time::timeout(
                            Duration::from_secs(30),
                            tx.send(Ok(Bytes::from(codex::frame(&value)))),
                        )
                        .await
                        {
                            Ok(Ok(())) => continue,
                            _ => break 'read "client_gone",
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
                if let Err(e) = self.record(&mut value) {
                    break 'read self.stream_error(e);
                }
                if value.get("model").is_some() {
                    value["model"] = json!(self.ticket.model);
                }
                if !market::hooks::after(&self.app, &mut hooks, &mut value, "onEvent").await {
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
                match tokio::time::timeout(Duration::from_secs(30), tx.send(Ok(item))).await {
                    Ok(Ok(())) => (),
                    _ => break 'read "client_gone",
                }
                if done {
                    break 'read "done";
                }
            }
        };
        let completed = if native == Some(Wire::Responses) {
            terminal
        } else if reason == "done" {
            let estimate = if self.out.usage.is_null() {
                wallet::tokens(&self.out.output)
            } else {
                0
            };
            bridge
                .complete(&self.out.usage, self.ticket.input, estimate)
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
        let _ = tx.send(Ok(Bytes::from(final_event))).await;
    }
}
#[derive(Default)]
pub(crate) struct Events {
    line: Vec<u8>,
    data: String,
}
impl Events {
    pub(crate) fn push(&mut self, b: u8) -> Result<Option<String>> {
        if b != b'\n' {
            if self.line.len() + self.data.len() >= 4 * 1024 * 1024 {
                return Err(Error::upstream("上游事件过长"));
            }
            self.line.push(b);
            return Ok(None);
        }
        if self.line.last() == Some(&b'\r') {
            self.line.pop();
        }
        let line =
            std::str::from_utf8(&self.line).map_err(|_| Error::upstream("无效的上游事件"))?;
        let mut event = None;
        if line.is_empty() && !self.data.is_empty() {
            event = Some(std::mem::take(&mut self.data));
        }
        if let Some(data) = line.strip_prefix("data:") {
            if !self.data.is_empty() {
                self.data.push('\n');
            }
            self.data.push_str(data.strip_prefix(' ').unwrap_or(data));
        }
        self.line.clear();
        Ok(event)
    }
}
fn reserve_account(app: &App, route: &Route) -> Result<Permit> {
    let slot = Permit::acquire(app, format!("account:{}", route.aid), route.concurrency)?;
    throttle(app, format!("pool:{}", route.aid), route.rpm)?;
    Ok(slot)
}
fn choose(app: &App, routes: impl Iterator<Item = Route>) -> Result<(Route, Permit)> {
    for route in routes {
        if let Ok(slot) = reserve_account(app, &route) {
            return Ok((route, slot));
        }
    }
    Err(Error::limited().with_log_reason("暂无可分配的上游并发或请求额度"))
}
async fn choose_probe(
    app: &App,
    routes: &mut std::vec::IntoIter<Route>,
    overrides: &Value,
) -> Result<(Route, Permit, Option<String>)> {
    let mut blocked = std::collections::HashSet::<String>::new();
    loop {
        let (route, slot) = choose(
            app,
            routes.by_ref().filter(|r| {
                !blocked.contains(&r.name) && same_budget(overrides, &r.param_override)
            }),
        )?;
        let name = route.name.clone();
        let (allowed, token) = app
            .db
            .run(move |c| write(c, |tx| channels::claim_probe(tx, &name)))
            .await?;
        if allowed {
            return Ok((route, slot, token));
        }
        blocked.insert(route.name);
    }
}
pub(crate) async fn read_response_limit(res: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut stream = res.bytes_stream();
    while let Some(value) = stream.next().await {
        let chunk = value.map_err(|_| Error::upstream("上游响应中断"))?;
        if bytes.len() + chunk.len() > limit {
            return Err(Error::upstream("上游响应过大"));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}
pub async fn read_response(res: reqwest::Response) -> Result<Vec<u8>> {
    read_response_limit(res, 64 * 1024 * 1024).await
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
pub(crate) async fn http_failure(res: reqwest::Response, error: Error) -> Error {
    let status = res.status().as_u16();
    let Ok(Ok(raw)) = tokio::time::timeout(
        Duration::from_millis(200),
        read_response_limit(res, 32 * 1024),
    )
    .await
    else {
        return error;
    };
    if let Ok(body) = serde_json::from_slice::<Value>(&raw)
        && let Some(reason) = provider_reason(&body["error"])
    {
        return error.with_log_reason(format!("上游返回 HTTP {status}，{reason}"));
    }
    error
}
async fn plugin(
    app: &App,
    r: &Route,
    body: &Value,
    renewal: Option<market::Renewal>,
) -> Result<reqwest::Response> {
    if r.provider == "anthropic-messages" {
        return anthropic::send(
            proxies::client(app, &r.proxy)?,
            &r.url,
            &r.secret,
            r.timeout,
            body,
        )
        .await;
    }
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
    code.contains("stream_required")
        || code.contains("stream required")
        || message.contains("stream_required")
        || message.contains("stream is required")
        || message.contains("stream must be true")
        || message.contains("streaming is required")
}

enum Upload<'a> {
    Audio(&'a audio::Upload),
    ImageEdit(&'a image_edit::Upload),
}

// Share the exact transport and bounded stream-required retry with admin
// probes. A different HTTP status is handled by the ordinary routing path.
async fn compatible_request(
    app: &App,
    route: &Route,
    url: &str,
    mut payload: Value,
    upload: Option<Upload<'_>>,
    allow_stream_retry: bool,
    limit: usize,
) -> Result<reqwest::Response> {
    let client = route_client(app, route).await?;
    let send = |body: &Value| {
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
    let res = send(&payload)?.send().await.map_err(failure)?;
    let status = res.status();
    if !allow_stream_retry || payload["stream"] == true || !matches!(status.as_u16(), 400 | 422) {
        return Ok(res);
    }
    let trace = UpstreamTrace::from_response(&res);
    let raw = read_response_limit(res, 64 * 1024)
        .await
        .unwrap_or_default();
    if !stream_required(status.as_u16(), &raw) {
        // The error body has been consumed. Preserve the upstream status
        // without retaining or reflecting any provider credentials.
        return Ok(axum::http::Response::builder()
            .status(status)
            .extension(trace)
            .body(reqwest::Body::from(raw))
            .unwrap()
            .into());
    }
    payload["stream"] = json!(true);
    payload["stream_options"] = json!({"include_usage":true});
    let res = send(&payload)?.send().await.map_err(failure)?;
    if !res.status().is_success() {
        return Ok(res);
    }
    let trace = UpstreamTrace::from_response(&res);
    let reply = codex::collect_chat(res, limit, payload["n"].as_u64().unwrap_or(1)).await?;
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
    privacy::digest(&format!("{}:{hint}", responses::scope(call, who)))
}

fn codex_cache_session(route: &Route, session: &str) -> String {
    privacy::digest(&format!("{}:{session}", route.aid))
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
            && matches!(tier[0].provider.as_str(), "openai" | "anthropic-messages")
        {
            // Rendezvous hashing keeps the preferred account and the fallback order
            // stable across last_used_at changes, without storing any prompt data.
            tier.sort_by_cached_key(|r| {
                Reverse(privacy::digest(&format!("{}:{session}:{model}", r.aid)))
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
        .find(|s| {
            !s.is_empty()
                && s.len() <= 160
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
                && !s.to_ascii_lowercase().contains("sk-")
        })
        .map(str::to_owned);
        Self { endpoint, id }
    }
}

async fn send_attempt(
    app: &App,
    route: &Route,
    cx: &Call,
    image_edit: Option<&image_edit::Upload>,
    wire: Wire,
    kind: &str,
    mut attempt: Value,
) -> Result<reqwest::Response> {
    if route.provider.starts_with("site-") {
        if image_edit.is_some() {
            return Err(Error::bad("当前上游渠道不支持图生图"));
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
            (wire == Wire::Responses || kind == "compact").then_some(&cx.body),
            kind == "compact",
            &route.codex_session,
            cx.upstream_ws.as_ref(),
        )
        .await;
    }
    if route.provider.starts_with("mp-") || route.provider == "anthropic-messages" {
        if image_edit.is_some() {
            return Err(Error::bad("当前上游渠道不支持图生图"));
        }
        return plugin(app, route, &attempt, None).await;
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
        kind == "chat" && !route.responses_upstream,
        64 * 1024 * 1024,
    )
    .await
}

// A retry uses the same hold. Reuse it only when the override preserves
// the inputs, output allowance and price dimensions reserved at admission.
fn same_budget(a: &Value, b: &Value) -> bool {
    a == b
        || [
            "messages",
            "input",
            "instructions",
            "system",
            "tools",
            "prompt",
            "max_tokens",
            "max_completion_tokens",
            "max_output_tokens",
            "reasoning_effort",
            "reasoning",
            "size",
        ]
        .iter()
        .all(|&k| a[k] == b[k])
}

struct Invocation {
    call: Arc<Call>,
    reserved: bool,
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
    let mut continuation = if wire == Wire::Responses || kind == "compact" {
        Some(responses::prepare(&app, cx).await?)
    } else {
        None
    };
    let scope = continuation
        .as_ref()
        .map(|v| (v.scope.clone(), v.preferred));
    let mut hooks = if wire == Wire::Chat && kind == "chat" {
        market::hooks::before(&app, cx).await?
    } else {
        vec![]
    };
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
    let image_edit = cx.image_edit.take();
    let is_image_edit = image_edit.is_some();
    let cx = request.call.clone();
    let q = cx.clone();
    let worker = app.clone();
    // Use a single blocking task for normal calls. Only synchronous audit needs
    // to hand the connection back and resume after a remote classification.
    let prep = app
        .db
        .reserve(move |c| {
            let who = Identity::load(c, &q, &worker)?;
            if let Some((expected, _)) = &scope {
                responses::check(&q, &who, expected)?;
            }
            check_model(c, &who, required(&q.body, "model")?)?;
            let check = guard::prepare(&worker, c, &who, &q, &rid)?;
            let payer = if who.team.is_null() { who.uid } else { 0 };
            let reserve = move |c: &Connection| {
                let mut empty = false;
                let result = db::wallet_write(c, payer, |tx| {
                    let who = Identity::load(tx, &q, &worker)?;
                    if tx.is_postgres() && payer > 0 && (payer != who.uid || !who.team.is_null()) {
                        return Err(Error::conflict("密钥所属账户已改变"));
                    }
                    let model = required(&q.body, "model")?;
                    check_model(tx, &who, model)?;
                    let mut choices = routes(
                        tx,
                        RouteFor::User(&who.group),
                        model,
                        kind,
                        channels::load(tx)?,
                    )
                    .inspect_err(|e| empty = e.0 == StatusCode::SERVICE_UNAVAILABLE)?;
                    if is_image_edit {
                        choices.retain(|r| matches!(r.provider.as_str(), "openai" | "image"));
                        if choices.is_empty() {
                            return Err(Error::bad("该模型暂无支持图生图的渠道"));
                        }
                    }
                    let image_tool = q.body["tools"]
                        .as_array()
                        .is_some_and(|a| a.iter().any(|t| t["type"] == "image_generation"));
                    if q.body["tools"].as_array().is_some_and(|v| !v.is_empty())
                        || q.body["tool_choice"].is_object()
                    {
                        choices.retain(|r| {
                            edition::current()
                                .channels
                                .is_none_or(|e| e.tools(&r.provider))
                        });
                        if choices.is_empty() {
                            return Err(Error::bad("该模型没有支持原生工具的渠道"));
                        }
                    }
                    choices.retain(|r| {
                        r.provider != "gpt"
                            || ((r.policy["cli_only"] != true
                                || q.path.starts_with("/backend-api/codex/"))
                                && (q.upstream_ws.is_none()
                                    || matches!(
                                        text(&r.policy["ws_mode"]),
                                        "ctx_pool" | "passthrough"
                                    ))
                                && (!image_tool || r.policy["image_tool"] != "disabled"))
                    });
                    if let Some(e) = translation_error {
                        choices.retain(|r| r.provider == "gpt" || r.responses_upstream);
                        if choices.is_empty() {
                            return Err(e);
                        }
                    }
                    if int(&q.body["n"]) > 1 {
                        choices.retain(|r| !r.responses_upstream);
                    }
                    let preferred = if let Some((expected, preferred)) = &scope {
                        responses::check(&q, &who, expected)?;
                        *preferred
                    } else {
                        None
                    };
                    if preferred.is_some()
                        || choices.iter().any(|r| r.provider == "gpt")
                        || kind == "chat" && choices.len() > 1
                    {
                        prefer_cache_session(
                            &mut choices,
                            &cache_session_key(&q, &who),
                            preferred,
                            (kind == "chat").then_some(model),
                        );
                    }
                    let mut options = choices.into_iter();
                    let permit = Permit::acquire(&worker, format!("user:{}", who.uid), who.limit)
                        .map_err(|e| e.with_log_reason("已达到用户并发上限"))?;
                    throttle(&worker, format!("rpm:{}", who.uid), who.rpm)
                        .map_err(|e| e.with_log_reason("已达到用户每分钟请求上限"))?;
                    let mut blocked = std::collections::HashSet::<String>::new();
                    let (route, slot, probe_token) = loop {
                        let (candidate, slot) = choose(
                            &worker,
                            options.by_ref().filter(|r| !blocked.contains(&r.name)),
                        )?;
                        let (allowed, token) = channels::claim_probe(tx, &candidate.name)?;
                        if allowed {
                            break (candidate, slot, token);
                        }
                        blocked.insert(candidate.name);
                    };
                    let mut adjusted;
                    let final_body = if route
                        .param_override
                        .as_object()
                        .is_some_and(|o| !o.is_empty())
                        && q.audio.is_none()
                    {
                        adjusted = q.body.clone();
                        channels::apply_param_override(&mut adjusted, &route.param_override);
                        &adjusted
                    } else {
                        &q.body
                    };
                    let t = Ticket::reserve(tx, &q, &who, final_body, rid)?;
                    Ok((t, permit, options, route, slot, probe_token))
                });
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
            Ok(match check {
                None => futures_util::future::Either::Left(reserve(c)?),
                Some(job) => futures_util::future::Either::Right((job, reserve)),
            })
        })
        .await?;
    let (ticket, permit, mut pending, mut route, mut slot, mut probe_token) = match prep {
        futures_util::future::Either::Left(ready) => ready,
        futures_util::future::Either::Right((job, reserve)) => {
            guard::inspect(&app, job).await?;
            app.db.reserve(reserve).await?
        }
    };
    // From here on only the ticket can publish usage, including on settlement retry.
    request.reserved = true;
    let started = Instant::now();
    const MAX_ATTEMPTS: usize = 5;
    let mut attempts = 0usize;
    let mut upstream_failure = false;
    let mut trace;
    let response = loop {
        attempts += 1;
        let mut attempt = if route.responses_upstream && wire == Wire::Responses {
            cx.body.clone()
        } else {
            body.clone()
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
            && (attempt["stream_options"].is_null() || attempt["stream_options"].is_object())
            && attempt["stream_options"].get("include_usage").is_none()
        {
            attempt["stream_options"]["include_usage"] = json!(true);
        }
        attempt["model"] = json!(route.mapped);
        channels::apply_param_override(&mut attempt, &route.param_override);
        let result =
            send_attempt(&app, &route, &cx, image_edit.as_ref(), wire, kind, attempt).await;
        trace = result
            .as_ref()
            .map(UpstreamTrace::from_response)
            .unwrap_or_default();
        let (status, error, failed_response) = match result {
            Ok(r) if r.status().is_success() => break Ok(r),
            Ok(r) => (
                r.status().as_u16(),
                Error::upstream(format!("上游返回 HTTP {}", r.status().as_u16())),
                Some(r),
            ),
            Err(e) => (e.0.as_u16(), e, None),
        };
        diagnostics::rejected(&app, &route, status).await;
        // Only fail over on an explicit rejection before output. A transport
        // error or interrupted stream may already have produced billable tokens.
        let unavailable = status == 503
            && failed_response.is_some()
            && route.provider == "openai"
            && !route.responses_upstream
            && continuation.as_ref().is_none_or(|h| h.preferred.is_none());
        if attempts < MAX_ATTEMPTS
            && (matches!(status, 401..=403 | 429) || unavailable)
            && kind == "chat"
            && let Ok((other, acquired, token)) =
                choose_probe(&app, &mut pending, &route.param_override).await
        {
            channels::release_probe(&app, route.name.clone(), probe_token.take()).await;
            route = other;
            slot = acquired;
            probe_token = token;
            continue;
        }
        upstream_failure = status >= 500;
        break Err(match failed_response {
            Some(res) => http_failure(res, error).await,
            None => error,
        });
    };
    drop(image_edit);
    let upstream_responses = route.responses_upstream;
    let native = (route.provider == "gpt" || upstream_responses).then_some(wire);
    let mut ctx = RequestState {
        continuation: continuation.take(),
        shared: route.shared,
        app,
        ticket,
        started,
        permit,
        slot,
        out: Outcome {
            reason: "error",
            failure_reason: None,
            http_status: None,
            user_agent: audit::agent(cx.header("user-agent")),
            upstream_endpoint: trace.endpoint,
            upstream_request_id: trace.id,
            elapsed: 0,
            first: None,
            output: String::new(),
            usage: Value::Null,
            channel: route.name.clone(),
            account: route.aid,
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
    let mime = res
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_lowercase();
    if ctx.ticket.stream {
        if native.is_some() && !mime.starts_with("text/event-stream") {
            let names = res.extensions_mut().remove::<codex::Namespaces>();
            let v = match codex::collect(res).await {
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
        } else if !mime.starts_with("text/event-stream") {
            return ctx.fail(Error::upstream("上游未返回事件流")).await;
        }
        let (tx, rx) = mpsc::channel(12);
        let bridge = Bridge::new(wire, &cx.body, &ctx.ticket.model);
        tokio::spawn(ctx.stream(res, tx, bridge, hooks, native));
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
    let mut v = if upstream_responses {
        match codex::collect(res).await {
            Ok(v) => v,
            Err(e) => {
                ctx.upstream_failure = true;
                return ctx.fail(e).await;
            }
        }
    } else {
        let raw = match read_response(res).await {
            Ok(raw) => raw,
            Err(e) => {
                ctx.upstream_failure = true;
                return ctx.fail(e).await;
            }
        };
        if kind == "speech"
            && (mime.starts_with("audio/") || mime.starts_with("application/octet-stream"))
            && !raw.is_empty()
        {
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
    if upstream_responses && !direct {
        v = match codex::completion(&v) {
            Ok(v) => v,
            Err(e) => return ctx.fail(e).await,
        };
    }
    let recorded = if direct {
        codex::completion(&v).and_then(|mut chat| ctx.record(&mut chat))
    } else {
        ctx.record(&mut v)
    };
    if recorded.is_err()
        || kind == "predictions" && v["predictions"].is_null() && v["data"].is_null()
        || kind == "transcription" && !v["text"].is_string()
        || kind == "compact" && !v["output"].is_array()
        || kind == "chat" && !direct && !v["choices"].as_array().is_some_and(|a| !a.is_empty())
        || matches!(kind, "image" | "embeddings" | "video")
            && !v["data"].as_array().is_some_and(|a| !a.is_empty())
    {
        let mut error = Error::upstream("上游返回空结果或错误");
        if let Err(cause) = recorded {
            ctx.out.failure_reason = Some(cause.log_reason());
        } else {
            error = error.with_log_reason("上游返回空结果或缺少必要字段");
        }
        return ctx.fail(error).await;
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
    if wire != Wire::Chat && !direct {
        let mut bridge = Bridge::new(wire, &cx.body, &ctx.ticket.model);
        let estimate = if ctx.out.usage.is_null() {
            wallet::tokens(&ctx.out.output)
        } else {
            0
        };
        match bridge
            .feed(&v)
            .and_then(|_| bridge.complete(&ctx.out.usage, ctx.ticket.input, estimate))
        {
            Ok((_, result)) => v = result,
            Err(e) => return ctx.fail(e).await,
        }
    }
    if !hooks.is_empty() {
        market::hooks::after(&ctx.app, &mut hooks, &mut v, "onResponse").await;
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
        "" => auth::random_hex::<16>(),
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
            auth::random_hex::<16>()
        }
    };
    // Finish recording the outcome even if the HTTP caller disconnects.
    let worker = app.clone();
    let id = rid.clone();
    let result = tokio::spawn(async move {
        let started = Instant::now();
        let mut request = Invocation {
            call: Arc::new(cx),
            reserved: false,
        };
        let result = match kind {
            Ok(kind) => forward(worker.clone(), &mut request, kind, id.clone()).await,
            Err(error) => Err(error),
        };
        if !request.reserved
            && let Err(error) = &result
        {
            let elapsed = started.elapsed().as_millis() as i64;
            let error = error.clone();
            let db = worker.db.clone();
            if db
                .run(move |c| {
                    wallet::record_rejection(c, &worker, &request.call, &id, &error, elapsed)
                })
                .await
                .is_err()
            {
                eprintln!("Could not record rejected gateway request");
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
            .run(|c| Ok(portal::site(c)?["features"]["playground"] == true))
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
                    if !channels::has(&item["formats"], fmt) {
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
                    if !channels::has(&item["video_specs"], spec) {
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
    permit: Result<Permit>,
}
impl ProbeCandidate {
    fn permitted(self) -> Result<(Route, Permit)> {
        Ok((self.route, self.permit?))
    }
}
fn probe_candidate(
    app: &App,
    c: &Connection,
    audience: RouteFor<'_>,
    model: &str,
    candidates: impl IntoIterator<Item = Value>,
) -> Result<Option<ProbeCandidate>> {
    let mut choice = None;
    visit_routes(c, audience, model, "chat", candidates, |route| {
        let permit = reserve_account(app, &route);
        let busy = matches!(&permit, Err(e) if e.0 == StatusCode::TOO_MANY_REQUESTS);
        choice = Some(ProbeCandidate { route, permit });
        busy
    })?;
    Ok(choice)
}

fn monitor_choice(
    app: &App,
    c: &Connection,
    model: &str,
    candidates: impl IntoIterator<Item = Value>,
) -> Result<std::result::Result<(Route, Permit), &'static str>> {
    let selected = probe_candidate(app, c, RouteFor::Monitor, model, candidates)?;
    match selected.map(ProbeCandidate::permitted).transpose() {
        Ok(Some(choice)) => Ok(Ok(choice)),
        Ok(None) => Ok(Err("暂无可用账号")),
        Err(e) if e.0 == StatusCode::TOO_MANY_REQUESTS => Ok(Err("账号繁忙")),
        Err(e) => Err(e),
    }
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
    let route = app
        .db
        .run(move |c| {
            read_snapshot(c, |c| {
                if portal::site(c)?["features"]["probes"] != true {
                    return Ok(None);
                }
                let choice = monitor_choice(
                    &worker,
                    c,
                    &target,
                    channels::load(c)?
                        .into_iter()
                        .filter(|ch| ch["name"] == tag),
                )?;
                Ok(Some(choice))
            })
        })
        .await?;
    let Some(route) = route else { return Ok(()) };
    let started = Instant::now();
    let (ok, message) = match route {
        Err(reason) => (-1, reason.to_owned()),
        Ok((route, _guard)) => {
            let report = diagnostics::ping(
                app,
                &route,
                text(&options["prompt"]),
                int(&options["max_tokens"]),
            )
            .await?;
            if report["ok"] == true {
                (1, String::new())
            } else {
                (0, text(&report["error"]).to_owned())
            }
        }
    };
    let elapsed = started.elapsed().as_millis() as i64;
    let event=app.db.run(move|c|write(c,|tx|{
        let at=now();
        tx.execute("INSERT INTO model_status(channel,model,ok,latency_ms,error,checked_at) VALUES(?,?,?,?,?,?)",params![channel,model,ok,elapsed,(!message.is_empty()).then_some(message),at])?;
        monitor::incidents::observe(tx,tx.last_insert_rowid())
    })).await?;
    if let Some(id) = event {
        monitor::incidents::notify(app, id, None).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn monitor_and_model_list_read_one_inventory_during_channel_reset() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("monitor.db");
        let app = App::open(Config {
            bind: "127.0.0.1:0".into(),
            path: path.clone(),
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
        })
        .unwrap();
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
                monitor_choice(&app, tx, "alpha", channels::load(tx)?)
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
        for audience in [RouteFor::Monitor, RouteFor::User(&group)] {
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
        for provider in ["openai", "anthropic-messages"] {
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
    fn stream_required_detection_is_explicit_and_bounded_by_status() {
        assert!(stream_required(
            400,
            br#"{"error":{"code":"stream_required"}}"#
        ));
        assert!(stream_required(
            422,
            br#"{"error":{"message":"stream is required"}}"#
        ));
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
