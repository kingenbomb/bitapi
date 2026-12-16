//! OpenAI-compatible forwarding. Never keep a SQLite connection across network I/O.
use crate::protocol::{Bridge, Wire};
mod codex;
pub(crate) mod diagnostics;
pub(crate) mod responses;

pub(crate) mod socket;
use crate::{
    db::*,
    wallet::{Identity, Outcome, Ticket},
    *,
};
use axum::body::Body;
use bytes::Bytes;
use futures_util::StreamExt;
use rusqlite::{Connection, params};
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
pub struct Route {
    provider: String,
    policy: Value,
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
    concurrency: i64,
    rpm: i64,
    multiplier: f64,
}
// Zero-weight channels are fallback candidates within their priority tier.
fn route_rank(priority: i64, weight: i64, draw: f64) -> (Reverse<i64>, bool, u64) {
    let rank = -(-draw).ln_1p() / weight.max(1) as f64;
    (Reverse(priority), weight == 0, rank.to_bits())
}

fn routes(
    c: &Connection,
    group: Option<&Value>,
    model: &str,
    kind: &str,
    channel: Option<&str>,
    test_account: Option<i64>,
) -> Result<Vec<Route>> {
    let mut chs = channels::load(c)?
        .into_iter()
        .filter(|r| {
            channel.is_none_or(|n| r["name"] == n)
                && edition::current()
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
                && (int(&r["shared_key"]) == 0 || (kind == "chat" && group.is_some()))
                && channels::has(&r["models"], model)
                && !channels::has(&r["paused_models"], model)
        })
        .collect::<Vec<_>>();
    // Circuit gating happens only after account eligibility is known, so an
    // account-less half-open channel can never consume a probe lease.
    // Exponential races give a weighted permutation within a priority tier.
    chs.sort_by_cached_key(|r| route_rank(int(&r["priority"]), int(&r["weight"]), rand::random()));
    let mut out = vec![];
    for ch in chs {
        let private = ch["private"] == true;
        let ext = edition::current().channels.filter(|_| private);
        let transport = ext.and_then(|e| e.transport(&ch));
        let injected = ext
            .filter(|_| test_account.is_none())
            .and_then(|e| e.accounts(&ch));
        let accounts = if let Some(list) = injected {
            list
        } else {
            rows(c,"SELECT id,identity,group_ids,concurrency,rate_multiplier,base_rpm,quota_limit,quota_daily_limit,quota_weekly_limit,window_cost_limit,quota_reset_log_id,
            coalesce(nullif(json_extract(secret,'$.api_key'),''),case when ?6 then token end) api_key,json_extract(secret,'$.magpie') magpie,CASE WHEN channel='gpt' AND ((?7 AND (token IS NOT NULL OR json_type(secret,'$.access_token')='text' OR json_type(secret,'$.refresh_token')='text')) OR json_type(secret,'$.native')='text' OR json_type(meta,'$.parent_account_id')='integer') THEN meta END native,proxy_id,(SELECT url FROM pool_proxies p WHERE p.id=accounts.proxy_id AND p.enabled=1) proxy FROM accounts WHERE channel=?1
            AND ((?3 IS NULL AND status='active') OR id=?3)
            AND (coalesce(proxy_id,0)=0 OR proxy IS NOT NULL AND proxy!='') AND coalesce(json_extract(meta,'$.admin_paused'),0)=0
            AND (coalesce(json_extract(meta,'$.shared_by'),0)=0 OR ?4)
            AND coalesce(json_extract(meta,'$.shared_key'),0)=?5 AND (?5=0 OR coalesce(proxy_id,0)=0)
            AND temp_until<=?2 AND upstream_until<=?2 AND (auto_pause_on_expired=0 OR account_expires_at=0 OR account_expires_at>?2)
            ORDER BY priority,last_used_at,last_check,id",params![text(&ch["name"]),now(),test_account,kind=="chat" && group.is_some(),int(&ch["shared_key"]),private,edition::current().legacy_accounts])?
        };
        let assigned = if ch["type"] == "gpt" {
            rows(c,"SELECT json_extract(meta,'$.parent_account_id') parent FROM accounts WHERE channel='gpt' AND json_extract(meta,'$.parent_account_id') IS NOT NULL AND EXISTS(SELECT 1 FROM json_each(accounts.meta,'$.gpt_settings.model_whitelist') WHERE value=?)",[model])?.into_iter().map(|r|int(&r["parent"])).collect::<std::collections::HashSet<_>>()
        } else {
            Default::default()
        };
        for account in accounts {
            let groups = decode(&account["group_ids"], Value::Null);
            if group.is_some_and(|g| {
                !groups
                    .as_array()
                    .is_some_and(|a| a.is_empty() || a.contains(g))
            }) {
                continue;
            }
            let sealed = account["magpie"].is_string();
            let plugin = text(&ch["type"]).starts_with("mp-");
            let native = ch["type"] == "gpt";
            let mut policy = Value::Null;
            let mut mapped = ch["model_map"][model].as_str().unwrap_or(model).to_owned();
            if native {
                if !account["native"].is_string()
                    || ch["name"] != "gpt"
                    || assigned.contains(&int(&account["id"]))
                {
                    continue;
                }
                let meta = decode(&account["native"], json!({}));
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
                || (sealed && !plugin)
                || (!native
                    && !sealed
                    && ext.is_none_or(|e| e.needs_key(&ch))
                    && text(&account["api_key"]).is_empty())
            {
                continue;
            }
            if pool::over_limit(c, &account)? {
                continue;
            }
            let timeout = match int(&ch["timeout"]) {
                0 => 180,
                t => t.clamp(1, 3600) as u64,
            };
            let limit = int(&account["concurrency"]);
            out.push(Route {
                provider: transport.unwrap_or_else(|| text(&ch["type"])).into(),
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
                responses_upstream: text(&ch["chat_path"])
                    .trim()
                    .trim_end_matches('/')
                    .ends_with("/responses"),
                timeout,
                aid: int(&account["id"]),
                concurrency: if limit > 0 {
                    limit
                } else {
                    int(&ch["key_concurrency"])
                },
                rpm: int(&account["base_rpm"]),
                multiplier: account["rate_multiplier"].as_f64().unwrap_or(1.),
            });
        }
    }
    if channel.is_none() && channels::circuit_enabled(c)? {
        let at = now();
        let states = channels::circuits(c)?;
        out.retain(|r| {
            channels::circuit_gate(&states[&r.name], at) != channels::CircuitGate::Block
        });
    }
    if out.is_empty() {
        return Err(Error::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "暂无可用上游账号".into(),
        ));
    }
    Ok(out)
}
async fn shared_client(url: &str) -> Result<reqwest::Client> {
    channels::public_client(&channels::base(url)?).await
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
    circuit_name: String,
    circuit_token: Option<String>,
    circuit_recorded: bool,
}
impl RequestState {
    async fn record_circuit_once(&mut self, success: bool) {
        if !self.circuit_recorded {
            channels::record_circuit(
                &self.app,
                self.circuit_name.clone(),
                self.circuit_token.clone(),
                success,
            )
            .await;
            self.circuit_recorded = true;
        }
    }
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
            return Err(Error::upstream("上游返回错误"));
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
    async fn finish(mut self, reason: &'static str) -> Result<()> {
        if !self.circuit_recorded {
            channels::release_probe(
                &self.app,
                self.circuit_name.clone(),
                self.circuit_token.clone(),
            )
            .await;
        }
        self.out.elapsed = self.started.elapsed().as_millis() as i64;
        self.out.reason = reason;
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
                    Err(_) => break 'read "scanner_error",
                };
                if event.trim() == "[DONE]" {
                    break 'read if native.is_some() { "error" } else { "done" };
                }
                let mut value = match serde_json::from_str::<Value>(&event) {
                    Ok(v) if v.is_object() => v,
                    _ => break 'read "scanner_error",
                };
                let done = if let Some(wire) = native {
                    let Ok(done) = codex::terminal(&value) else {
                        break 'read "error";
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
                            let Ok(mut chat) = codex::completion(result) else {
                                break 'read "error";
                            };
                            self.out.output.clear();
                            if self.record(&mut chat).is_err() {
                                break 'read "error";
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
                                break 'read "error";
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
                        Err(_) => break 'read "error",
                    };
                    done
                } else {
                    false
                };
                if self.record(&mut value).is_err() {
                    break 'read "error";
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
                    Err(_) => break 'read "error",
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
                .ok()
        } else {
            None
        };
        let reason = if reason == "done" && completed.is_none() {
            "error"
        } else {
            reason
        };
        if reason == "client_gone" {
            channels::release_probe(
                &self.app,
                self.circuit_name.clone(),
                self.circuit_token.clone(),
            )
            .await;
            self.circuit_recorded = true;
        } else {
            self.record_circuit_once(reason == "done").await;
        }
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
fn choose(app: &App, routes: &mut std::vec::IntoIter<Route>) -> Result<(Route, Permit)> {
    for route in routes.by_ref() {
        let Ok(slot) = Permit::acquire(app, format!("account:{}", route.aid), route.concurrency)
        else {
            continue;
        };
        if throttle(app, format!("pool:{}", route.aid), route.rpm).is_err() {
            continue;
        }
        return Ok((route, slot));
    }
    Err(Error::limited())
}
async fn choose_probe(
    app: &App,
    routes: &mut std::vec::IntoIter<Route>,
) -> Result<(Route, Permit, Option<String>)> {
    loop {
        let (route, slot) = choose(app, routes)?;
        let name = route.name.clone();
        let (allowed, token) = app
            .db
            .run(move |c| write(c, |tx| channels::claim_probe(tx, &name)))
            .await?;
        if allowed {
            return Ok((route, slot, token));
        }
    }
}
pub(crate) async fn read_response_limit(res: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut stream = res.bytes_stream();
    while let Some(value) = stream.next().await {
        let chunk = value.map_err(|_| Error::upstream("上游响应中断"))?;
        if bytes.len() + chunk.len() > limit {
            return Err(Error::upstream("测活响应超过 256KB 限制"));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}
pub async fn read_response(res: reqwest::Response) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut stream = res.bytes_stream();
    while let Some(value) = stream.next().await {
        let chunk = value.map_err(|_| Error::upstream("上游响应中断"))?;
        if bytes.len() + chunk.len() > 64 * 1024 * 1024 {
            return Err(Error::upstream("上游响应过大"));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}
async fn plugin(app: &App, r: &Route, body: &Value) -> Result<reqwest::Response> {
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

async fn forward(app: App, mut cx: Call, kind: &'static str, rid: String) -> Result<Response> {
    let wire = Wire::for_path(&cx.path);
    let mut continuation = if wire == Wire::Responses || kind == "compact" {
        Some(responses::prepare(&app, &mut cx).await?)
    } else {
        None
    };
    let scope = continuation
        .as_ref()
        .map(|v| (v.scope.clone(), v.preferred));
    let mut hooks = if wire == Wire::Chat && kind == "chat" {
        market::hooks::before(&app, &mut cx).await?
    } else {
        vec![]
    };
    let (mut body, translation_error) = match wire.request(&cx.body) {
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
    let cx = Arc::new(cx);
    let q = cx.clone();
    let reserve_body = body.clone();
    let worker = app.clone();
    // Use a single blocking task for normal calls. Only synchronous audit needs
    // to hand the connection back and resume after a remote classification.
    let prep = app
        .db
        .run(move |c| {
            let who = Identity::load(c, &q, &worker)?;
            if let Some((expected, _)) = &scope {
                responses::check(&q, &who, expected)?;
            }
            if !who.allows(required(&q.body, "model")?) {
                return Err(Error::forbidden("没有该模型的访问权限"));
            }
            let check = guard::prepare(&worker, c, &who, &q, &rid)?;
            let reserve = move |c: &Connection| {
                let mut empty = false;
                let result = write(c, |tx| {
                    let who = Identity::load(tx, &q, &worker)?;
                    let model = required(&q.body, "model")?;
                    if !who.allows(model) {
                        return Err(Error::forbidden("没有该模型的访问权限"));
                    }
                    let mut choices =
                        routes(tx, Some(&who.group["id"]), model, kind, None, None)
                            .inspect_err(|e| empty = e.0 == StatusCode::SERVICE_UNAVAILABLE)?;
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
                        choices.retain(|r| r.provider == "gpt");
                        if choices.is_empty() {
                            return Err(e);
                        }
                    }
                    if let Some((expected, preferred)) = &scope {
                        responses::check(&q, &who, expected)?;
                        if let Some(id) = preferred {
                            choices.sort_by_key(|r| r.aid != *id);
                        }
                    }
                    let mut options = choices.into_iter();
                    let permit = Permit::acquire(&worker, format!("user:{}", who.uid), who.limit)?;
                    throttle(&worker, format!("rpm:{}", who.uid), who.rpm)?;
                    let (route, slot, probe_token) = loop {
                        let (candidate, slot) = choose(&worker, &mut options)?;
                        let (allowed, token) = channels::claim_probe(tx, &candidate.name)?;
                        if allowed {
                            break (candidate, slot, token);
                        }
                    };
                    let mut final_body = reserve_body.clone();
                    final_body["model"] = json!(route.mapped);
                    channels::apply_param_override(&mut final_body, &route.param_override);
                    let estimate = wallet::estimate_input(&final_body);
                    let t = Ticket::reserve(tx, &q, &who, estimate, &final_body, rid)?;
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
            app.db.run(reserve).await?
        }
    };
    let started = Instant::now();
    if cx.session_uid.is_some() {
        for field in ["api_key_id", "project_id", "request_id", "subscription_id"] {
            body.as_object_mut().unwrap().remove(field);
        }
    }
    if ticket.stream && body["stream_options"].is_null() {
        body["stream_options"] = json!({"include_usage":true});
    }
    let mut circuit_outcome: Option<bool> = None;
    let response = loop {
        // Per-attempt copy: a retry on another channel must not inherit this
        // channel's param_override. Chat and responses both arrive here in
        // chat shape, so one merge covers both entry paths.
        let mut attempt = body.clone();
        attempt["model"] = json!(route.mapped);
        channels::apply_param_override(&mut attempt, &route.param_override);
        if route.provider.starts_with("site-")
            || route.provider.starts_with("mp-")
            || route.provider == "anthropic-messages"
            || route.provider == "gpt"
        {
            let res = if route.provider.starts_with("site-") {
                edition::current()
                    .channels
                    .ok_or_else(Error::missing)?
                    .send(&app, &route, &attempt)
                    .await
            } else if route.provider == "gpt" {
                codex::start(
                    &app,
                    &route,
                    &attempt,
                    (wire == Wire::Responses || kind == "compact").then_some(&cx.body),
                    kind == "compact",
                    cx.upstream_ws.as_ref(),
                )
                .await
            } else {
                plugin(&app, &route, &attempt).await
            };
            match &res {
                Ok(_) => {}
                Err(e) if e.0.as_u16() >= 500 => circuit_outcome = Some(false),
                _ => {}
            }
            if let Err(e) = &res {
                diagnostics::rejected(&app, &route, e.0.as_u16()).await;
                if matches!(e.0.as_u16(), 401..=403 | 429)
                    && let Ok((other, acquired, token)) = choose_probe(&app, &mut pending).await
                {
                    channels::release_probe(&app, route.name.clone(), probe_token.take()).await;
                    route = other;
                    slot = acquired;
                    probe_token = token;
                    continue;
                }
            }
            break res;
        }
        let client = match if route.shared {
            shared_client(&route.url).await
        } else {
            crate::proxies::client(&app, &route.proxy)
        } {
            Ok(v) => v,
            Err(e) => break Err(e),
        };
        let request = client
            .post(&route.url)
            .bearer_auth(&route.secret)
            .timeout(Duration::from_secs(route.timeout));
        let payload = if route.responses_upstream && kind == "chat" {
            match codex::responses_request(&attempt) {
                Ok(v) => v,
                Err(e) => break Err(e),
            }
        } else {
            attempt
        };
        let payload_for_retry = payload.clone();
        let builder = if let Some(audio) = &cx.audio {
            match audio.form(&route.mapped) {
                Ok(form) => request.multipart(form),
                Err(e) => break Err(e),
            }
        } else {
            request.json(&payload)
        };
        let builder = match channels::with_headers(builder, &route.headers) {
            Ok(v) => v,
            Err(e) => break Err(e),
        };
        match builder.send().await {
            Ok(r) if r.status().is_success() => {
                break Ok(r);
            }
            Ok(r) => {
                let status = r.status().as_u16();
                if !ticket.stream
                    && kind == "chat"
                    && !route.responses_upstream
                    && stream_required(
                        status,
                        &read_response_limit(r, 64 * 1024).await.unwrap_or_default(),
                    )
                {
                    let mut retry = payload_for_retry;
                    retry["stream"] = json!(true);
                    retry["stream_options"] = json!({"include_usage":true});
                    let retry_request = client
                        .post(&route.url)
                        .bearer_auth(&route.secret)
                        .timeout(Duration::from_secs(route.timeout))
                        .json(&retry);
                    let retry_request = match channels::with_headers(retry_request, &route.headers)
                    {
                        Ok(v) => v,
                        Err(e) => break Err(e),
                    };
                    match retry_request.send().await {
                        Ok(res) if res.status().is_success() => {
                            match codex::collect_chat(res).await {
                                Ok(value) => {
                                    break Ok(axum::http::Response::builder()
                                        .header("content-type", "application/json")
                                        .body(reqwest::Body::from(value.to_string()))
                                        .unwrap()
                                        .into());
                                }
                                Err(e) => break Err(e),
                            }
                        }
                        Ok(res) => {
                            if res.status().as_u16() >= 500 {
                                circuit_outcome = Some(false);
                            }
                            diagnostics::rejected(&app, &route, res.status().as_u16()).await;
                            break Err(Error::upstream(format!(
                                "上游返回 HTTP {}",
                                res.status().as_u16()
                            )));
                        }
                        Err(e) => {
                            circuit_outcome = Some(false);
                            break Err(Error::upstream(if e.is_timeout() {
                                "上游请求超时"
                            } else {
                                "无法连接上游"
                            }));
                        }
                    }
                }
                if status >= 500 {
                    circuit_outcome = Some(false);
                }
                diagnostics::rejected(&app, &route, status).await;
                if matches!(status, 401..=403 | 429)
                    && kind == "chat"
                    && let Ok((other, acquired, token)) = choose_probe(&app, &mut pending).await
                {
                    channels::release_probe(&app, route.name.clone(), probe_token.take()).await;
                    route = other;
                    slot = acquired;
                    probe_token = token;
                    continue;
                }
                break Err(Error::upstream(format!("上游返回 HTTP {}", status)));
            }
            Err(e) => {
                // Timeout / connect error: counts toward the circuit breaker.
                circuit_outcome = Some(false);
                break Err(Error::upstream(if e.is_timeout() {
                    "上游请求超时"
                } else {
                    "无法连接上游"
                }));
            }
        }
    };
    if let Some(false) = circuit_outcome {
        channels::record_circuit(&app, route.name.clone(), probe_token.clone(), false).await;
    } else if circuit_outcome.is_none() && response.is_err() {
        channels::release_probe(&app, route.name.clone(), probe_token.take()).await;
    }
    let upstream_responses = route.responses_upstream && kind == "chat";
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
            elapsed: 0,
            first: None,
            output: String::new(),
            usage: Value::Null,
            channel: route.name.clone(),
            account: route.aid,
            multiplier: route.multiplier,
        },
        circuit_name: route.name.clone(),
        circuit_token: probe_token.clone(),
        circuit_recorded: circuit_outcome == Some(false),
    };
    let mut res = match response {
        Ok(v) => v,
        Err(e) => {
            ctx.finish("error").await?;
            return Err(e);
        }
    };
    let mime = res
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_lowercase();
    if ctx.ticket.stream {
        if upstream_responses && !mime.starts_with("text/event-stream") {
            let v = match codex::collect(res).await {
                Ok(v) => {
                    ctx.record_circuit_once(true).await;
                    v
                }
                Err(e) => {
                    ctx.record_circuit_once(false).await;
                    ctx.finish("error").await?;
                    return Err(e);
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
        } else if !mime.starts_with("text/event-stream") {
            ctx.finish("error").await?;
            return Err(Error::upstream("上游未返回事件流"));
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
            Ok(v) => {
                ctx.record_circuit_once(true).await;
                v
            }
            Err(e) => {
                ctx.record_circuit_once(false).await;
                ctx.finish("error").await?;
                return Err(e);
            }
        }
    } else {
        let raw = match read_response(res).await {
            Ok(raw) => {
                ctx.record_circuit_once(true).await;
                raw
            }
            Err(e) => {
                ctx.record_circuit_once(false).await;
                ctx.finish("error").await?;
                return Err(e);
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
                ctx.finish("error").await?;
                return Err(Error::upstream("上游返回格式错误"));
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
            Err(e) => {
                ctx.finish("error").await?;
                return Err(e);
            }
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
        ctx.finish("error").await?;
        return Err(Error::upstream("上游返回空结果或错误"));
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
            Err(e) => {
                ctx.finish("error").await?;
                return Err(e);
            }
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
    ctx.record_circuit_once(true).await;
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
    let kind = match (cx.method.as_str(), cx.path.as_str()) {
        ("POST", "/v1/messages/count_tokens") => {
            let result=app.db.run(move|c|{
                let who=Identity::load(c,&cx,&worker)?;
                if !who.allows(required(&cx.body,"model")?){return Err(Error::forbidden("没有该模型的访问权限"))}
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
        (
            "POST",
            "/v1/chat/completions"
            | "/v1/messages"
            | "/v1/responses"
            | "/backend-api/codex/responses",
        ) => "chat",
        ("POST", "/backend-api/codex/responses/compact" | "/v1/responses/compact") => {
            if !cx.body["input"].is_array() && !cx.body["input"].is_string() {
                return Err(Error::bad("缺少 input"));
            }
            "compact"
        }
        ("POST", "/v1/embeddings") => {
            let i = &cx.body["input"];
            if !(i.as_str().is_some_and(|s| !s.is_empty())
                || i.as_array().is_some_and(|a| !a.is_empty()))
            {
                return Err(Error::bad("input 不能为空"));
            }
            "embeddings"
        }
        ("POST", "/v1/images/generations") => "image",
        ("POST", "/v1/audio/speech") => "speech",
        ("POST", "/v1/audio/transcriptions") => "transcription",
        ("POST", "/v1/videos/generations") => "video",
        _ => edition::current()
            .channels
            .and_then(|e| e.endpoint(&mut cx))
            .ok_or_else(Error::missing)?,
    };
    if !cx.body["stream"].is_null()
        && (!cx.body["stream"].is_boolean() || cx.body["stream"] == true && kind != "chat")
    {
        return Err(Error::bad("stream 参数无效"));
    }
    required(&cx.body, "model")?;
    let rid = match cx.header("x-request-id") {
        "" => auth::random_hex::<16>(),
        s if s.len() <= 128
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b)) =>
        {
            s.to_owned()
        }
        _ => return Err(Error::bad("无效的请求编号")),
    };
    // The accounting task owns the reservation even if the HTTP caller disconnects.
    let mut res = tokio::spawn(forward(app.clone(), cx, kind, rid.clone()))
        .await
        .map_err(|_| Error::internal())??;
    res.headers_mut()
        .insert("x-request-id", rid.parse().map_err(|_| Error::internal())?);
    Ok(res)
}

pub(crate) async fn playground(app: &App, mut cx: Call, user: Value) -> Result<Response> {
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
        return handle(app, cx).await;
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
                "/v1/images/generations"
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
    let speech = kind == "speech";
    cx.body = payload;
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
            if portal::site(c)?["features"]["probes"] != true {
                return Ok(None);
            }
            let mut choices = match routes(c, None, &target, "chat", Some(&tag), None) {
                Ok(list) => list.into_iter(),
                Err(e) if e.0 == StatusCode::SERVICE_UNAVAILABLE => {
                    return Ok(Some(Err("暂无可用账号")));
                }
                Err(e) => return Err(e),
            };
            Ok(Some(choose(&worker, &mut choices).map_err(|_| "账号繁忙")))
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
