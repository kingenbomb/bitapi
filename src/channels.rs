use crate::market;
use crate::storage::Connection;
use crate::{App, Call, Error, Result, db::*, int, now, required, text};
use rusqlite::params;
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    net::IpAddr,
    time::Duration,
};
use url::Url;

mod native_chat;
pub(crate) use native_chat::{
    gemini_model, supports as native_chat_protocol, upgrade_native_messages, with_native_headers,
};
pub(crate) mod selections;
pub(crate) mod versions;

pub fn valid_model(s: &str) -> bool {
    !s.is_empty()
        && s.chars().count() <= 256
        && !s
            .chars()
            .any(|x| x.is_whitespace() || x.is_control() || matches!(x, '*' | ','))
}
// A channel can become the starting selection for an individual Key. Apply
// the same public ID constraints when changing either side of the mapping.
pub(crate) fn check_public_models<'a>(
    models: impl ExactSizeIterator<Item = &'a str>,
) -> Result<()> {
    if models.len() > 1000 {
        return Err(Error::bad("每次最多选择 1000 个模型"));
    }
    let mut seen = HashSet::with_capacity(models.len());
    for model in models {
        if !valid_model(model) || !seen.insert(model.to_lowercase()) {
            return Err(Error::bad("请检查模型名称，对外模型不能重复"));
        }
    }
    Ok(())
}
// Text lists historically allow empty separators. In an array every element
// is a submitted model, so never save a partial list and reset Key choices.
pub(crate) fn submitted_models(value: &Value) -> Result<Vec<String>> {
    let len = value.as_array().map(Vec::len);
    if len.is_some_and(|n| n > 1000) {
        return Err(Error::bad("每次最多选择 1000 个模型"));
    }
    let entries = crate::api_fields::list_entries(value)?;
    if entries.is_empty() || len.is_some_and(|n| n != entries.len()) {
        return Err(Error::bad("模型名称不能为空"));
    }
    check_public_models(entries.iter().copied())?;
    Ok(entries.into_iter().map(str::to_owned).collect())
}

fn mapping(v: &Value, model_ids: bool) -> Result<Value> {
    if v.is_null() {
        return Ok(json!({}));
    }
    if let Some(m) = v.as_object() {
        if m.values().all(|x| x.is_string()) {
            return Ok(v.clone());
        }
        return Err(Error::bad("映射值必须为字符串"));
    }
    let mut map = json!({});
    let mut seen = HashSet::new();
    for line in v
        .as_str()
        .ok_or_else(|| Error::bad("无效的映射"))?
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
    {
        let (k, v) = line
            .split_once('=')
            .or_else(|| line.split_once(':'))
            .ok_or_else(|| Error::bad("每行应为 名称=值"))?;
        let (key, value) = (k.trim(), v.trim());
        // A later line must not hide a bad or repeated mapping. Header
        // overrides keep their existing last-value semantics.
        if model_ids
            && (!valid_model(key) || !valid_model(value) || !seen.insert(key.to_lowercase()))
        {
            return Err(Error::bad("请检查模型映射，名称不可重复且上游 ID 必须有效"));
        }
        map[key] = json!(value);
    }
    Ok(map)
}
pub(crate) fn headers(v: &Value) -> Result<Value> {
    let out = mapping(v, false)?;
    for (k, v) in out.as_object().unwrap() {
        if matches!(
            k.to_lowercase().as_str(),
            "host"
                | "authorization"
                | "content-type"
                | "content-length"
                | "transfer-encoding"
                | "connection"
                | "proxy-authorization"
                | "upgrade"
        ) || reqwest::header::HeaderName::from_bytes(k.as_bytes()).is_err()
            || reqwest::header::HeaderValue::from_str(text(v)).is_err()
        {
            return Err(Error::bad("不允许覆盖鉴权、连接或无效的请求头"));
        }
    }
    Ok(out)
}
// ---------- param_override: per-channel request-body overrides ----------
// Stored as a JSON object string in channels.param_override. Merged into the
// (chat-shaped) upstream body right before forwarding, for both the chat and
// the responses entry paths (responses are translated to chat shape first).
// `model`/`stream` can never be overridden; token caps take the minimum.
pub(crate) const TOKEN_CAPS: [&str; 3] =
    ["max_tokens", "max_completion_tokens", "max_output_tokens"];

// When translating to a single wire field, preserve the tightest positive
// ceiling. Admission separately validates and covers every declared alias.
pub(crate) fn output_cap(body: &Value) -> Option<i64> {
    TOKEN_CAPS
        .iter()
        .filter_map(|&k| body[k].as_i64().filter(|n| *n > 0))
        .min()
}

pub fn param_override(v: &Value) -> Result<Value> {
    let out = match v {
        Value::Null => json!({}),
        Value::Object(_) => v.clone(),
        Value::String(s) if s.trim().is_empty() => json!({}),
        Value::String(s) => serde_json::from_str::<Value>(s)
            .map_err(|_| Error::bad("param_override 必须是 JSON 对象"))?,
        _ => return Err(Error::bad("param_override 必须是 JSON 对象")),
    };
    let obj = out
        .as_object()
        .ok_or_else(|| Error::bad("param_override 必须是 JSON 对象"))?;
    if obj.contains_key("model") || obj.contains_key("stream") {
        return Err(Error::bad("param_override 不能覆盖 model 或 stream"));
    }
    const BILLING_FIELDS: [&str; 2] = ["n", "num_images"];
    if obj.keys().any(|k| BILLING_FIELDS.contains(&k.as_str())) {
        return Err(Error::bad(
            "param_override 不能覆盖计费份数或图像数量字段（n、num_images）",
        ));
    }
    if TOKEN_CAPS
        .iter()
        .filter_map(|k| obj.get(*k))
        .any(|v| !v.as_i64().is_some_and(|n| n > 0))
    {
        return Err(Error::bad("参数覆盖中的输出上限必须为正整数"));
    }
    if out.to_string().len() > 16 * 1024 {
        return Err(Error::bad("param_override 过长"));
    }
    Ok(out)
}
pub fn apply_param_override(body: &mut Value, over: &Value) {
    let (Some(dst), Some(src)) = (body.as_object_mut(), over.as_object()) else {
        return;
    };
    // Effective token cap from the override (minimum across cap spellings).
    let cap = output_cap(over);
    for (k, v) in src {
        if k == "model"
            || k == "stream"
            || matches!(k.as_str(), "n" | "num_images")
            || TOKEN_CAPS.contains(&k.as_str())
        {
            continue;
        }
        dst.insert(k.clone(), v.clone());
    }
    if let Some(cap) = cap {
        let mut capped = false;
        for k in TOKEN_CAPS {
            if let Some(n) = dst.get(k).and_then(Value::as_i64) {
                // A zero hint is not a lower ceiling. Do not let it bypass a
                // configured channel cap (or its reservation).
                dst.insert(k.to_string(), json!(if n == 0 { cap } else { n.min(cap) }));
                capped = true;
            }
        }
        if !capped {
            dst.insert("max_tokens".to_string(), json!(cap));
        }
    }
}

// ---------- circuit breaker: per-channel, persisted in settings ----------
// State lives in settings.channel_circuits = {name: {failures,state,open_until,
// cooldown,probe_claimed_at,last_failure_at,last_success_at}} so it survives
// restarts and the admin list can show it without extra plumbing. The global
// switch is settings.channel_circuit_enabled (default on). Only upstream
// 5xx / timeout / connect errors count; 4xx never does.
pub(crate) const CIRCUIT_THRESHOLD: i64 = 5;
pub(crate) const CIRCUIT_BASE_COOLDOWN: i64 = 60;
pub(crate) const CIRCUIT_MAX_COOLDOWN: i64 = 3600;
pub(crate) const CIRCUIT_PROBE_LEASE: i64 = 180;
pub fn circuit_enabled(c: &Connection) -> Result<bool> {
    Ok(setting(c, "channel_circuit_enabled", json!(true))? != false)
}
pub fn circuits(c: &Connection) -> Result<Value> {
    let v = setting(c, "channel_circuits", json!({}))?;
    Ok(if v.is_object() { v } else { json!({}) })
}
/// Derived view for the admin UI: open past open_until reads as half_open.
pub fn circuit_view(state: &Value, at: i64) -> Value {
    let open = state["state"] == "open";
    let open_until = int(&state["open_until"]);
    json!({
        "state": if !open { "closed" } else if at >= open_until { "half_open" } else { "open" },
        "failures": int(&state["failures"]),
        "open_until": open_until,
        "cooldown": int(&state["cooldown"]),
        "remaining_secs": if open { (open_until - at).max(0) } else { 0 },
        "probe_claimed_at": int(&state["probe_claimed_at"]),
        "last_failure_at": int(&state["last_failure_at"]),
        "last_success_at": int(&state["last_success_at"]),
    })
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CircuitGate {
    Allow,
    Probe,
    Block,
}
pub fn circuit_gate(state: &Value, at: i64) -> CircuitGate {
    if state["state"] != "open" {
        return CircuitGate::Allow;
    }
    if at < int(&state["open_until"]) {
        return CircuitGate::Block;
    }
    let claimed = int(&state["probe_claimed_at"]);
    if claimed > 0 && at - claimed < CIRCUIT_PROBE_LEASE {
        CircuitGate::Block // a half-open probe is already in flight
    } else {
        CircuitGate::Probe
    }
}
/// Pure state transition, unit-tested below.
pub fn circuit_next(state: &Value, success: bool, at: i64) -> Value {
    if success {
        return json!({"failures":0,"state":"closed","open_until":0,
            "cooldown":CIRCUIT_BASE_COOLDOWN,"probe_claimed_at":0,"probe_token":null,
            "last_failure_at":int(&state["last_failure_at"]),"last_success_at":at});
    }
    let failures = int(&state["failures"]) + 1;
    if state["state"] == "open" {
        // Half-open probe failed: double the cooldown, capped.
        let prev = int(&state["cooldown"]);
        let cooldown = (if prev > 0 {
            prev * 2
        } else {
            CIRCUIT_BASE_COOLDOWN * 2
        })
        .min(CIRCUIT_MAX_COOLDOWN);
        json!({"failures":failures,"state":"open","open_until":at + cooldown,
            "cooldown":cooldown,"probe_claimed_at":0,"probe_token":null,
            "last_failure_at":at,"last_success_at":int(&state["last_success_at"])})
    } else if failures >= CIRCUIT_THRESHOLD {
        json!({"failures":failures,"state":"open","open_until":at + CIRCUIT_BASE_COOLDOWN,
            "cooldown":CIRCUIT_BASE_COOLDOWN,"probe_claimed_at":0,"probe_token":null,
            "last_failure_at":at,"last_success_at":int(&state["last_success_at"])})
    } else {
        json!({"failures":failures,"state":"closed","open_until":0,
            "cooldown":CIRCUIT_BASE_COOLDOWN,"probe_claimed_at":0,"probe_token":null,
            "last_failure_at":at,"last_success_at":int(&state["last_success_at"])})
    }
}
/// Claim only after the account route has actually been selected. The caller
/// holds a write transaction. Independent PostgreSQL wallet writers must also
/// serialize probe claims on the shared channel configuration row.
pub(crate) fn claim_probe(c: &Connection, name: &str) -> Result<(bool, Option<String>)> {
    if !circuit_enabled(c)? {
        return Ok((true, None));
    }
    let at = now();
    let mut all = circuits(c)?;
    match circuit_gate(&all[name], at) {
        CircuitGate::Allow => Ok((true, None)),
        CircuitGate::Block => Ok((false, None)),
        CircuitGate::Probe => {
            if c.is_postgres() {
                let current = one(
                    c,
                    "SELECT value FROM settings WHERE key='channel_circuits' FOR UPDATE",
                    [],
                )?;
                all = decode(&current["value"], json!({}));
                match circuit_gate(&all[name], at) {
                    CircuitGate::Allow => return Ok((true, None)),
                    CircuitGate::Block => return Ok((false, None)),
                    CircuitGate::Probe => {}
                }
            }
            let token = format!("{at}-{}", rand::random::<u128>());
            all[name]["probe_claimed_at"] = json!(at);
            all[name]["probe_token"] = json!(token);
            put_setting(c, "channel_circuits", &all)?;
            Ok((true, Some(token)))
        }
    }
}
pub(crate) async fn release_probe(app: &App, name: String, token: Option<String>) {
    let Some(token) = token else {
        return;
    };
    let result = app
        .db
        .run(move |c| {
            write(c, |tx| {
                let mut all = circuits(tx)?;
                if all[&name]["probe_token"] == token {
                    all[&name]["probe_claimed_at"] = json!(0);
                    all[&name]["probe_token"] = Value::Null;
                    put_setting(tx, "channel_circuits", &all)?;
                }
                Ok(())
            })
        })
        .await;
    if let Err(e) = result {
        eprintln!("Could not release circuit probe: {e}");
    }
}

fn reset_circuit(tx: &Connection, name: &str) -> Result<()> {
    let mut all = circuits(tx)?;
    if all.as_object_mut().and_then(|m| m.remove(name)).is_some() {
        put_setting(tx, "channel_circuits", &all)?;
    }
    Ok(())
}

// While open only the active half-open probe owns the outcome. An older
// in-flight request has no lease, even when there is no current probe.
fn owns_outcome(state: &Value, token: Option<&str>) -> bool {
    match token {
        None => state["state"] != "open",
        Some(id) => state["state"] == "open" && state["probe_token"] == id,
    }
}

/// Record one upstream outcome. Success on a clean channel writes nothing,
/// so the hot path stays read-only unless a breaker is actually engaged.
pub async fn record_circuit(app: &App, name: String, token: Option<String>, success: bool) {
    let result = app
        .db
        .run(move |c| {
            if !circuit_enabled(c)? {
                return Ok(());
            }
            let all = circuits(c)?;
            let state = &all[&name];
            if !owns_outcome(state, token.as_deref()) {
                return Ok(());
            }
            if success && state["state"] != "open" && int(&state["failures"]) == 0 {
                return Ok(());
            }
            write(c, |tx| {
                if !circuit_enabled(tx)? {
                    return Ok(());
                }
                let mut all = circuits(tx)?;
                if !owns_outcome(&all[&name], token.as_deref()) {
                    return Ok(());
                }
                let next = circuit_next(&all[&name], success, now());
                all[&name] = next;
                put_setting(tx, "channel_circuits", &all)
            })
        })
        .await;
    if let Err(e) = result {
        eprintln!("Could not record circuit outcome: {e}");
    }
}

pub fn base(raw: &str) -> Result<Url> {
    let u = Url::parse(raw.trim()).map_err(|_| Error::bad("上游地址格式不正确"))?;
    if !matches!(u.scheme(), "http" | "https")
        || u.host().is_none()
        || u.query().is_some()
        || u.fragment().is_some()
        || !u.username().is_empty()
        || u.password().is_some()
        || raw.contains(['\\', '\r', '\n'])
    {
        return Err(Error::bad("请填写完整的上游地址，不能包含凭据或查询参数"));
    }
    Ok(u)
}
pub fn public(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v) => {
            let [a, b, d, _] = v.octets();
            !v.is_private()
                && !v.is_link_local()
                && !v.is_documentation()
                && !matches!(a, 0 | 127 | 224..=255)
                && !(a == 100 && (64..128).contains(&b))
                && !(a == 198 && matches!(b, 18 | 19))
                && !(a == 192 && ((b == 0 && d == 0) || (b == 88 && d == 99)))
        }
        IpAddr::V6(v) => {
            let [a, b, ..] = v.segments();
            (0x2000..0x4000).contains(&a)
                && a != 0x2002
                && !(a == 0x2001 && (b < 0x200 || b == 0xdb8))
        }
    }
}
fn key_valid(s: &str) -> bool {
    !s.is_empty() && s.len() <= 4096 && s.bytes().all(|b| b.is_ascii_graphic() && b != b',')
}
pub fn with_headers(
    mut req: reqwest::RequestBuilder,
    v: &Value,
) -> Result<reqwest::RequestBuilder> {
    let checked = headers(v)?;
    for (k, v) in checked.as_object().unwrap() {
        req = req.header(k, text(v));
    }
    Ok(req)
}
/// Resolve once and bind the HTTP client to that exact set of public addresses.
/// This check also applies to subsequent calls to endpoints supplied by users.
pub async fn public_client(url: &Url) -> Result<reqwest::Client> {
    let host = url.host_str().ok_or_else(|| Error::bad("缺少主机名"))?;
    if url.scheme() != "https" || url.port() == Some(0) {
        return Err(Error::bad("请使用公网 HTTPS 地址"));
    }
    let port = url.port_or_known_default().unwrap_or(443);
    let resolved = match url.host() {
        Some(url::Host::Ipv4(addr)) => vec![(addr, port).into()],
        Some(url::Host::Ipv6(addr)) => vec![(addr, port).into()],
        _ => tokio::time::timeout(
            Duration::from_secs(8),
            tokio::net::lookup_host((host, port)),
        )
        .await
        .map_err(|_| Error::bad("上游地址解析超时"))?
        .map_err(|_| Error::bad("上游地址解析失败"))?
        .collect::<Vec<_>>(),
    };
    if resolved.is_empty() || resolved.iter().any(|v| !public(v.ip())) {
        return Err(Error::bad("请使用公网 HTTPS 地址"));
    }
    crate::outbound::http_client()
        .resolve_to_addrs(host, &resolved)
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|_| Error::internal())
}
pub(crate) async fn discover(app: &App, cx: &Call) -> Result<Value> {
    let b = &cx.body;
    let name = text(&b["channel"]).to_owned();
    let (typ, addr, key, extra) = if !name.is_empty() {
        if b.get("base_url").is_some() || b.get("headers").is_some() || b["try_v1"] == true {
            return Err(Error::bad("使用号池密钥时不能覆盖上游地址或请求头"));
        }
        let supplied = b.get("api_key").is_some();
        let v = app.db.run(move |c| {
            if supplied {
                return one(c, "SELECT type,base_url,headers FROM channels WHERE name=? AND shared_key=0", [name]);
            }
            let api_key = crate::pool::STATIC_KEY_SQL;
            let donated = crate::sharing::donated_sql!("a.meta");
            one(c, &format!("SELECT ch.type,ch.base_url,ch.headers,{api_key} AS api_key FROM channels ch JOIN accounts a ON a.channel=ch.name
                WHERE ch.name=? AND ch.shared_key=0 AND a.status='active'
                AND coalesce(a.proxy_id,0)=0 AND NOT ({donated}) AND coalesce(json_extract(a.meta,'$.admin_paused'),0)=0
                AND a.temp_until<=? AND a.upstream_until<=? AND (a.auto_pause_on_expired=0 OR a.account_expires_at=0 OR a.account_expires_at>?)
                AND {api_key} IS NOT NULL
                ORDER BY a.priority,a.last_check,a.id LIMIT 1"), params![name,now(),now(),now()])
        }).await?;
        let key = if supplied {
            text(&b["api_key"]).trim()
        } else {
            required(&v, "api_key")?
        };
        (
            required(&v, "type")?.to_owned(),
            required(&v, "base_url")?.to_owned(),
            key.to_owned(),
            decode(&v["headers"], json!({})),
        )
    } else {
        let typ = b["type"].as_str().unwrap_or("openai");
        (
            typ.to_owned(),
            native_chat::address(typ, required(b, "base_url")?)?,
            text(&b["api_key"]).trim().to_owned(),
            headers(&b["headers"])?,
        )
    };
    if !discoverable(&typ) {
        return Err(Error::bad("此渠道不支持拉取模型"));
    }
    if (!key.is_empty() || native_chat::supports(&typ)) && !key_valid(&key) {
        return Err(Error::bad("请填写单个有效的 API Key"));
    }
    let url = base(&addr)?;
    let client = public_client(&url).await?;
    discover_models(&typ, client, &addr, &key, &extra, b["try_v1"] == true).await
}
pub(crate) fn discoverable(typ: &str) -> bool {
    matches!(typ, "openai" | "image" | "speech" | "video") || native_chat::supports(typ)
}
pub(crate) async fn discover_models(
    typ: &str,
    client: reqwest::Client,
    addr: &str,
    key: &str,
    extra: &Value,
    try_v1: bool,
) -> Result<Value> {
    if native_chat::supports(typ) {
        native_chat::models(typ, client, addr, key, extra).await
    } else {
        models(client, addr, key, extra, try_v1).await
    }
}
pub(crate) async fn models(
    client: reqwest::Client,
    addr: &str,
    key: &str,
    extra: &Value,
    try_v1: bool,
) -> Result<Value> {
    let url = base(addr)?;
    let root = addr.trim_end_matches('/');
    let mut bases = Vec::new();
    if try_v1 && url.path() == "/" {
        bases.push(format!("{root}/v1"))
    }
    bases.push(root.to_owned());
    for base in bases {
        let mut req = with_headers(
            client
                .get(format!("{base}/models"))
                .timeout(Duration::from_secs(10)),
            extra,
        )?;
        if !key.is_empty() {
            req = req.bearer_auth(key)
        }
        let mut res = req
            .send()
            .await
            .map_err(|_| Error::upstream("无法连接模型接口"))?;
        match res.status().as_u16() {
            200..=299 => {}
            401 | 403 => return Err(Error::bad("上游拒绝访问，请检查 API Key 和权限")),
            404 | 405 => continue,
            _ => return Err(Error::upstream("上游未返回可用模型列表")),
        }
        let mut raw = vec![];
        while let Some(bytes) = res
            .chunk()
            .await
            .map_err(|_| Error::upstream("上游响应中断"))?
        {
            if raw.len() + bytes.len() > 2 * 1024 * 1024 {
                return Err(Error::bad("模型列表过大"));
            }
            raw.extend_from_slice(&bytes);
        }
        let doc: Value = serde_json::from_slice(&raw).map_err(|_| Error::bad("上游未返回 JSON"))?;
        let items = doc
            .get("data")
            .or_else(|| doc.get("models"))
            .unwrap_or(&doc)
            .as_array()
            .ok_or_else(|| Error::bad("请检查上游地址或手动输入模型"))?;
        let mut seen = HashSet::new();
        let models: Vec<_> = items
            .iter()
            .filter(|v| v["visibility"] != "hide" && v["supported_in_api"] != false)
            .map(|v| text(v.get("id").unwrap_or(v)))
            .filter(|m| {
                valid_model(m)
                    && *m != key
                    && !(key.len() >= 8 && m.contains(key))
                    && seen.insert(*m)
            })
            .collect();
        return Ok(json!({"models":models,"base_url":base}));
    }
    Err(Error::bad("未找到 /models 接口，请检查地址或手动输入"))
}

pub fn policies(c: &Connection) -> Result<Value> {
    decode_policies(rows(
        c,
        "SELECT id,target,after_json FROM catalog_changes WHERE id IN (SELECT max(id) FROM catalog_changes WHERE kind='model' GROUP BY target)",
        [],
    )?)
}

// Probe completion and account edits run in a write transaction. Seek the
// newest change per requested ID via idx_catalog_target, including tombstones.
pub(crate) fn policies_for(c: &Connection, models: &[&str]) -> Result<Value> {
    let rows = match models {
        [] => return Ok(json!({})),
        [model] => rows(
            c,
            "SELECT id,target,after_json FROM catalog_changes
            WHERE kind='model' AND target=? ORDER BY id DESC LIMIT 1",
            [*model],
        )?,
        _ => rows(
            c,
            "SELECT id,target,after_json FROM catalog_changes WHERE id IN (
            SELECT (SELECT id FROM catalog_changes WHERE kind='model' AND target=m.value
                    ORDER BY id DESC LIMIT 1) FROM json_each(?) m)",
            [json!(models).to_string()],
        )?,
    };
    decode_policies(rows)
}

fn decode_policies(changes: Vec<Value>) -> Result<Value> {
    let mut out = json!({});
    for r in changes {
        // Keep the revision of a deletion. A stale editor or a refreshed
        // provider manifest must not silently recreate the public model.
        let mut data = if r["after_json"].is_null() {
            json!({"deleted":true,"published":false})
        } else {
            decode(&r["after_json"], Value::Null)
        };
        if !data.is_object() {
            return Err(Error::internal());
        }
        data["revision"] = r["id"].clone();
        out[text(&r["target"])] = data;
    }
    Ok(out)
}
pub fn has(list: &Value, s: &str) -> bool {
    list.as_array().is_some_and(|a| a.iter().any(|x| x == s))
}
pub(crate) fn excluded(groups: &Value, group: &Value) -> bool {
    groups
        .as_array()
        .is_some_and(|ids| ids.contains(&group["id"]))
}
pub(crate) fn ensure_models(
    c: &Connection,
    names: impl IntoIterator<Item = impl AsRef<str>>,
) -> Result<()> {
    let names = names.into_iter().collect::<Vec<_>>();
    let ids = names.iter().map(AsRef::as_ref).collect::<Vec<_>>();
    ensure_not_deleted(&policies_for(c, &ids)?, ids)
}
pub(crate) fn ensure_not_deleted(
    rules: &Value,
    names: impl IntoIterator<Item = impl AsRef<str>>,
) -> Result<()> {
    if let Some(name) = names
        .into_iter()
        .find(|name| rules[name.as_ref()]["deleted"] == true)
    {
        return Err(Error::conflict(format!(
            "型号 {} 已删除，请重新打开编辑器并添加映射",
            name.as_ref()
        )));
    }
    Ok(())
}
pub(crate) fn openai_image(model: &str) -> bool {
    matches!(
        model,
        "gpt-image-2"
            | "gpt-image-2.5-flare"
            | "gpt-image-2.5-sunburst"
            | "gpt-image-2.6-flare"
            | "gpt-image-2.6-sunburst"
    )
}
pub(crate) fn default_model_kind<'a>(ch: &'a Value, model: &str) -> &'a str {
    if ch["type"] == "openai" && openai_image(ch["model_map"][model].as_str().unwrap_or(model)) {
        "image"
    } else {
        text(&ch["kind"])
    }
}
pub fn model_kind<'a>(ch: &'a Value, model: &str) -> &'a str {
    crate::edition::current().channels.map_or_else(
        || default_model_kind(ch, model),
        |e| e.model_kind(ch, model),
    )
}
pub fn chat_model(ch: &Value, model: &str) -> bool {
    model_kind(ch, model) == "chat"
        && crate::edition::current()
            .channels
            .is_none_or(|e| e.supports(ch, "chat", model))
}
// PostgreSQL stores account metadata as text. Group identical documents
// before decoding, then project the large selection separately. The small
// text object keeps the existing numeric/boolean flag conversion in
// json_extract without reparsing model_routes for every flag.
pub(crate) fn pg_key_documents(columns: &str, source: &str, groups: &str) -> String {
    // Keep projection above grouping without spooling every decoded document.
    format!(
        "SELECT *,doc->>'model_routes' routes,
            jsonb_build_object('admin_paused',doc->'admin_paused','shared_by',doc->'shared_by',
                               'shared_key',doc->'shared_key')::text AS meta
         FROM (SELECT {columns},CASE WHEN json_valid(meta) THEN meta::jsonb END doc
               FROM {source} GROUP BY {groups},meta OFFSET 0) documents"
    )
}

// Only the absence of a selection means inheritance. A non-null legacy
// value that cannot be decoded must not grant the entire channel.
pub(crate) fn key_routes(raw: &Value) -> Value {
    let selection = decode(raw, Value::Null);
    if !raw.is_null() && !selection.is_object() {
        json!({})
    } else {
        selection
    }
}
pub(crate) fn ordinary_channel(ch: &Value) -> bool {
    !ch.is_null() && ch["type"] != "gpt" && int(&ch["shared_key"]) == 0 && ch["private"] != true
}
// Static mounts and donated Keys share the gateway's model checks, but only an ordinary
// channel lets the operator edit a Key's model selection. Some mounts also
// accept a Key at sign-in and then route with a renewable session instead.
pub(crate) fn key_inventory_channel(ch: &Value) -> bool {
    ordinary_channel(ch)
        || (ch["private"] != true && int(&ch["shared_key"]) != 0)
        || (ch["private"] == true
            && ch["stateless_keys"] == true
            && crate::edition::current()
                .channels
                .is_some_and(|ext| ext.needs_key(ch)))
}
pub(crate) fn magpie_channel(ch: &Value) -> bool {
    text(&ch["type"]).starts_with("mp-")
}
pub(crate) fn requires_provider(ch: &Value) -> bool {
    ch["type"] != "gpt" && !discoverable(text(&ch["type"]))
}
pub(crate) fn channel_target<'a>(ch: &'a Value, model: &'a str) -> &'a str {
    ch["model_map"][model].as_str().unwrap_or(model)
}
// Callers check membership in the channel first. Ordinary keys can only
// select its mappings. A shared endpoint has per-donor verified targets.
pub(crate) fn key_target<'a>(ch: &'a Value, routes: &'a Value, model: &'a str) -> Option<&'a str> {
    let target = channel_target(ch, model);
    if routes.is_null() {
        return (!ch["default_models"].is_array() || has(&ch["default_models"], model))
            .then_some(target);
    }
    let selected = routes[model].as_str()?;
    // A native account may retain a legacy membership list. Its current
    // GPT policy, not the former target, decides the actual upstream ID.
    if ch["type"] == "gpt" {
        return Some(model);
    }
    (int(&ch["shared_key"]) != 0 || selected == target).then_some(selected)
}
// Materialize only the mappings currently usable by this account. In
// particular, an explicit selection with no remaining matches stays empty.
pub(crate) fn selected_routes(ch: &Value, routes: &Value) -> Value {
    Value::Object(
        ch["models"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter_map(|id| {
                key_target(ch, routes, id).map(|target| (id.to_owned(), json!(target)))
            })
            .collect(),
    )
}
pub(crate) fn filter_deleted(item: &mut Value, rules: &Value) {
    for key in ["models", "default_models"] {
        if let Some(list) = item.get_mut(key).and_then(Value::as_array_mut) {
            list.retain(|v| rules[text(v)]["deleted"] != true);
        }
    }
    if let Some(map) = item["model_map"].as_object_mut() {
        map.retain(|id, _| rules[id]["deleted"] != true);
    }
}
pub(crate) fn model_paused(rule: &Value, name: &str) -> bool {
    rule["published"] == false || has(&rule["disabled_channels"], name)
}

pub(crate) fn paused_models(item: &Value, rules: &Value, name: &str) -> Value {
    Value::Array(
        item["models"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|m| model_paused(&rules[text(m)], name))
            .cloned()
            .collect(),
    )
}

fn installed_channel(ch: &Value, states: &Value) -> bool {
    (ch["private"] != true && ch["type"] != "gpt")
        || states[format!("channel.{}", text(&ch["name"]))] != "deleted"
}

fn mount_channels(c: &Connection, list: &mut Vec<Value>) -> Result<()> {
    if let Some(ext) = crate::edition::current().channels {
        ext.mount(c, list)?;
        let states = market::lifecycle::states(c)?;
        list.retain(|ch| installed_channel(ch, &states));
    }
    Ok(())
}

fn mounted(c: &Connection, name: &str) -> Result<Option<Value>> {
    let mut list = Vec::new();
    mount_channels(c, &mut list)?;
    Ok(list
        .into_iter()
        .find(|ch| ch["name"] == name && ch["private"] == true))
}

// Called only after the account lookup found no stored channel. Reapply the
// same lifecycle rules at selection and commit, including a removed mount.
pub(crate) fn mounted_definition(c: &Connection, name: &str) -> Result<Value> {
    mounted(c, name)?.ok_or_else(|| Error::conflict("挂载渠道已变化，请重新读取"))
}

// The private edition can mount GPT without inserting a channels row.
// Resolve the same source as load(), without scanning unrelated catalog history.
pub(crate) fn gpt_definition(c: &Connection) -> Result<Value> {
    let mut list = rows(
        c,
        "SELECT name,type,base_url,timeout,models,param_override,headers FROM channels WHERE name='gpt'",
        [],
    )?;
    mount_channels(c, &mut list)?;
    list.into_iter()
        .find(|ch| {
            ch["name"] == "gpt"
                && ch["type"] == "gpt"
                && (ch["private"] != true || crate::edition::current().legacy_accounts)
        })
        .ok_or_else(|| Error::conflict("GPT 渠道已变化，请重新读取"))
}

// The usage filters and routing editor need the same channel membership
// and routing defaults as the full list, without inspecting account stock.
fn configured(c: &Connection, routing_only: bool) -> Result<Vec<Value>> {
    let mut list = rows(
        c,
        if routing_only {
            "SELECT name,type FROM channels ORDER BY name"
        } else {
            "SELECT * FROM channels ORDER BY name"
        },
        [],
    )?;
    mount_channels(c, &mut list)?;
    let routing = setting(c, "channel_routing", json!({}))?;
    for item in &mut list {
        if routing_only {
            *item = json!({"name":item["name"]});
        }
        apply_routing(item, &routing);
    }
    Ok(list)
}

fn route_values(route: &Value) -> (i64, i64) {
    (
        int(&route["priority"]),
        route["weight"].as_i64().unwrap_or(1),
    )
}

fn apply_routing(item: &mut Value, routing: &Value) {
    let (priority, weight) = route_values(&routing[text(&item["name"])]);
    item["priority"] = json!(priority);
    item["weight"] = json!(weight);
}

fn route_input(body: &Value, priority: &str, weight: &str) -> Result<(i64, i64)> {
    let (Some(p), Some(w)) = (body[priority].as_i64(), body[weight].as_i64()) else {
        return Err(Error::bad(format!(
            "{priority} 和 {weight} 必须同时提供整数"
        )));
    };
    if !(-1000..=1000).contains(&p) || !(0..=1000).contains(&w) {
        return Err(Error::bad("路由参数超出范围"));
    }
    Ok((p, w))
}

fn decode_config(item: &mut Value) {
    for key in ["models", "video_specs"] {
        item[key] = decode(&item[key], json!([]));
    }
    for key in ["model_map", "headers", "param_override"] {
        item[key] = decode(&item[key], json!({}));
    }
}

fn apply_policies(item: &mut Value, rules: &Value, disabled: &Value, plugin: Option<&Value>) {
    filter_deleted(item, rules);
    let mut exceptions = json!({});
    for model in item["models"].as_array().into_iter().flatten().map(text) {
        if let Some(ids) = rules[model]["excluded_groups"]
            .as_array()
            .filter(|ids| !ids.is_empty())
        {
            exceptions[model] = json!(ids);
        }
    }
    item["model_exclusions"] = exceptions;
    let blocked = requires_provider(item) && plugin.is_none_or(|p| p["enabled"] != true);
    item["plugin_blocked"] = json!(blocked);
    item["disabled"] = json!(has(disabled, text(&item["name"])) || blocked);
    item["kind"] = if matches!(text(&item["type"]), "openai" | "gpt")
        || native_chat::supports(text(&item["type"]))
        || plugin.is_some()
    {
        json!("chat")
    } else {
        item["type"].clone()
    };
    if item["type"] == "openai"
        && let Some(models) = item["models"].as_array()
    {
        let mut kinds = Vec::new();
        for model in models {
            let kind = model_kind(item, text(model));
            if !kinds.contains(&kind) {
                kinds.push(kind)
            }
        }
        if kinds.contains(&"image") {
            item["capabilities"] = json!(kinds);
        }
    }
    item["paused_models"] = paused_models(item, rules, text(&item["name"]));
}

// A mount can use a plugin transport in addition to its declared provider.
pub(crate) fn transport_provider<'a>(ch: &Value, transport: &'a str) -> Option<&'a str> {
    (ch["type"] != transport && transport.starts_with("mp-")).then_some(transport)
}

fn apply_transport(
    ch: &mut Value,
    enabled: impl FnOnce(&str) -> Result<bool>,
) -> Result<Option<&'static str>> {
    if ch["private"] != true || ch["plugin_blocked"] == true {
        return Ok(None);
    }
    // An offline mount can only be dispatched by an explicit admin test,
    // which presents it to the extension as enabled.
    let offline = ch["disabled"] == true;
    if offline {
        ch["disabled"] = json!(false);
    }
    let transport = crate::edition::current()
        .channels
        .and_then(|ext| ext.transport(ch));
    if offline {
        ch["disabled"] = json!(true);
    }
    if let Some(id) = transport.and_then(|id| transport_provider(ch, id))
        && !enabled(id)?
    {
        ch["plugin_blocked"] = json!(true);
        ch["disabled"] = json!(true);
    }
    Ok(transport)
}

// Recheck one probe without loading account inventory or unrelated policies.
// Stored channels shadow mounts. A stored GPT channel still follows the
// extension's lifecycle, just as it does in mount_channels.
pub(crate) fn probe_source(c: &Connection, name: &str) -> Result<Option<Value>> {
    let mut ch = one(c, "SELECT * FROM channels WHERE name=?", [name])?;
    if ch.is_null() {
        let Some(item) = mounted(c, name)? else {
            return Ok(None);
        };
        ch = item;
    } else if ch["type"] == "gpt"
        && crate::edition::current().channels.is_some()
        && !installed_channel(&ch, &market::lifecycle::states(c)?)
    {
        return Ok(None);
    }
    Ok(Some(ch))
}

// Reuse load's exact extension input for one mount or monitor target.
// Dedicated stored shared channels are excluded from monitoring, so no
// donation inventory is needed here.
pub(crate) fn normalize_probe(
    c: &Connection,
    ch: &mut Value,
    plugin: Option<&Value>,
) -> Result<()> {
    normalize_probe_for(c, ch, plugin, None)
}

fn normalize_probe_for(
    c: &Connection,
    ch: &mut Value,
    plugin: Option<&Value>,
    model: Option<&str>,
) -> Result<()> {
    apply_routing(ch, &setting(c, "channel_routing", json!({}))?);
    decode_config(ch);
    if model.is_none() && ch["shared_key"] == 1 && ch["private"] != true {
        let name = text(&ch["name"]);
        let aliases = donation_aliases(c, Some(name))?.remove(name);
        include_aliases(ch, aliases)?;
    }
    // Extension hooks can inspect the whole normalized mount. A stored
    // channel needs only the monitored model, including its tombstone.
    let rules = if let Some(model) = model {
        if let Some(models) = ch["models"].as_array_mut() {
            models.retain(|m| m == model);
        }
        if let Some(map) = ch["model_map"].as_object_mut() {
            map.retain(|id, _| id == model);
        }
        policies_for(c, &[model])?
    } else {
        policies_for(c, &import_policy_ids(ch))?
    };
    let disabled = setting(c, "disabled_channels", json!([]))?;
    apply_policies(ch, &rules, &disabled, plugin);
    Ok(())
}

#[derive(PartialEq)]
pub(crate) struct ProbeChannel {
    pub channel: Value,
    pub providers: Value,
    pub transport: Option<&'static str>,
}

pub(crate) fn probe_channel(
    c: &Connection,
    name: &str,
    model: &str,
) -> Result<Option<ProbeChannel>> {
    resolve_probe(c, name, Some(model))
}

fn resolve_probe(c: &Connection, name: &str, model: Option<&str>) -> Result<Option<ProbeChannel>> {
    let Some(mut ch) = probe_source(c, name)? else {
        return Ok(None);
    };
    let mut providers = Value::Null;
    let id = text(&ch["type"]);
    if requires_provider(&ch) {
        providers[id] = market::probe_provider_state(c, id)?;
    }
    let model = model.filter(|_| ch["private"] != true);
    let plugin = providers.get(id);
    normalize_probe_for(c, &mut ch, plugin, model)?;
    let transport = apply_transport(&mut ch, |id| {
        providers[id] = market::probe_provider_state(c, id)?;
        Ok(providers[id]["enabled"] == true)
    })?;
    Ok(Some(ProbeChannel {
        channel: ch,
        providers,
        transport,
    }))
}

// Re-read the chosen channel in the selection snapshot. Other channels can
// change during a batch without making this probe reload the entire catalog.
pub(crate) fn load_for_probe(c: &Connection, name: &str) -> Result<ProbeChannel> {
    resolve_probe(c, name, None)?.ok_or_else(Error::missing)
}

fn donation_aliases(
    c: &Connection,
    name: Option<&str>,
) -> Result<BTreeMap<String, BTreeSet<String>>> {
    const SELECT: &str = "SELECT DISTINCT a.channel,json_extract(a.meta,'$.model_routes') routes
         FROM accounts a JOIN channels ch ON ch.name=a.channel
         WHERE ch.shared_key=1 AND json_extract(a.meta,'$.model_routes') IS NOT NULL";
    let mappings = match name {
        Some(name) => rows(c, &format!("{SELECT} AND a.channel=?"), [name])?,
        None => rows(c, SELECT, [])?,
    };
    let mut extra = BTreeMap::<String, BTreeSet<String>>::new();
    for row in mappings {
        if let Some(routes) = decode(&row["routes"], Value::Null).as_object() {
            extra
                .entry(text(&row["channel"]).into())
                .or_default()
                .extend(routes.keys().cloned());
        }
    }
    Ok(extra)
}

fn include_aliases(ch: &mut Value, aliases: Option<BTreeSet<String>>) -> Result<()> {
    if let Some(mut aliases) = aliases {
        ch["default_models"] = ch["models"].clone();
        let models = ch["models"].as_array_mut().ok_or_else(Error::internal)?;
        for value in models.iter() {
            aliases.remove(text(value));
        }
        models.extend(aliases.into_iter().map(Value::String));
    }
    Ok(())
}

pub fn load(c: &Connection) -> Result<Vec<Value>> {
    let mut list = configured(c, false)?;
    let mut extra = donation_aliases(c, None)?;
    let disabled = setting(c, "disabled_channels", json!([]))?;
    let rules = policies(c)?;
    let plugins = market::providers(c)?;
    for item in &mut list {
        decode_config(item);
        let aliases = extra.remove(text(&item["name"]));
        include_aliases(item, aliases)?;
        let plugin = plugins.iter().find(|p| p["id"] == item["type"]);
        apply_policies(item, &rules, &disabled, plugin);
        apply_transport(item, |id| {
            Ok(plugins
                .iter()
                .any(|p| p["id"] == id && p["enabled"] == true))
        })?;
    }
    Ok(list)
}
// Absent means this channel predates group configuration. An explicit [] grants
// no groups. Account membership itself remains in accounts.group_ids.
const KEY_GROUPS: &str = "channel_key_groups";

pub(crate) fn key_groups(c: &Connection) -> Result<Value> {
    setting(c, KEY_GROUPS, json!({}))
}

// The portal sends large group IDs as exact decimal strings. Compare and
// persist integer arrays, preserving both their order and the legacy null.
pub(crate) fn group_ids(ids: &Value) -> Result<Value> {
    if ids.is_null() {
        return Ok(Value::Null);
    }
    let values = ids.as_array().ok_or_else(|| Error::bad("分组格式无效"))?;
    let ids = values
        .iter()
        .map(|v| {
            crate::api_fields::record_id(v)
                .map(Value::from)
                .ok_or_else(|| Error::bad("分组编号无效"))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Value::Array(ids))
}

pub(crate) fn checked_groups(c: &Connection, input: &Value) -> Result<Value> {
    let values = input.as_array().ok_or_else(|| Error::bad("分组格式无效"))?;
    if values.len() > 200 {
        return Err(Error::bad("用户分组超过 200 个"));
    }
    let ids = group_ids(input)?;
    if scalar(
        c,
        "SELECT count(*) FROM groups WHERE id IN (SELECT CAST(value AS BIGINT) FROM json_each(?))",
        [ids.to_string()],
    )? != values.len() as i64
    {
        return Err(Error::bad("用户分组不存在、重复或超过 200 个"));
    }
    Ok(ids)
}

pub(crate) fn check_key_groups(allowed: &Value, ids: &[Value]) -> Result<()> {
    if let Some(groups) = allowed.as_array()
        && ids.iter().any(|id| !groups.contains(id))
    {
        return Err(Error::bad("只能选择渠道已允许的用户分组，请先编辑渠道"));
    }
    Ok(())
}

// A legacy mapping or a mount's inherited list can outlive its entry in
// models. Include every list that filter_deleted inspects.
pub(crate) fn policy_model_ids(config: &Value) -> impl Iterator<Item = &str> {
    config["models"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(config["default_models"].as_array().into_iter().flatten())
        .filter_map(Value::as_str)
        .chain(
            config["model_map"]
                .as_object()
                .into_iter()
                .flat_map(|map| map.keys().map(String::as_str)),
        )
}

fn import_policy_ids(config: &Value) -> Vec<&str> {
    let mut seen = HashSet::new();
    policy_model_ids(config)
        .filter(|id| seen.insert(*id))
        .collect()
}

// Only the destination and inherited settings affect a new Key. Another
// administrator can add an account without invalidating a pending import.
pub(crate) fn import_version(ch: &Value, groups: &Value) -> String {
    let config = [
        "id",
        "name",
        "type",
        "private",
        "base_url",
        "chat_path",
        "headers",
        "param_override",
        "models",
        "model_map",
        "video_specs",
        "timeout",
        "key_concurrency",
        "shared_key",
        "stateless_keys",
    ]
    .map(|k| &ch[k]);
    let mut hash = sha2::Sha256::new();
    serde_json::to_writer(&mut hash, &(config, groups)).expect("serializing channel settings");
    hex::encode(hash.finalize())
}

// Channel edits replace the form's full configuration and reset ordinary key
// overrides. Inheriting keys (or an empty channel) have no selection to hash,
// so include the source configuration as well. Ignore runtime counters.
fn key_versions(
    c: &Connection,
    names: &[&str],
    limits: &Value,
) -> Result<BTreeMap<String, String>> {
    if names.is_empty() {
        return Ok(BTreeMap::new());
    }
    let mut versions = BTreeMap::<String, sha2::Sha256>::new();
    let (scope, selected) = match names {
        [name] => ("=?1", (*name).to_owned()),
        _ => (
            " IN (SELECT value FROM json_each(?1))",
            json!(names).to_string(),
        ),
    };
    let configs = rows(
        c,
        &format!(
            "SELECT id,name,type,base_url,chat_path,models,model_map,headers,param_override,
        timeout,key_concurrency,notes,video_specs FROM channels WHERE name{scope}"
        ),
        [&selected],
    )?;
    for config in configs {
        let name = text(&config["name"]);
        let hash = versions.entry(name.to_owned()).or_default();
        serde_json::to_writer(hash, &(&config, &limits[name])).map_err(|_| Error::internal())?;
    }
    let mut members = BTreeMap::<String, versions::Members>::new();
    versions::visit(
        c,
        versions::Scope::ChannelEdit(names),
        |keys, selection, digests| {
            let group = match members.get_mut(keys.channel) {
                Some(group) => group,
                None => members.entry(keys.channel.to_owned()).or_default(),
            };
            group.add(keys, selection.full(), digests)
        },
    )?;
    for (name, keys) in members {
        keys.write(versions.entry(name).or_default());
    }
    Ok(versions
        .into_iter()
        .map(|(name, hash)| (name, hex::encode(hash.finalize())))
        .collect())
}

pub fn list(c: &Connection) -> Result<Value> {
    list_view(c, false)
}

fn list_view(c: &Connection, stock_only: bool) -> Result<Value> {
    read_snapshot(c, |tx| {
        let at = now();
        let channels = load(tx)?;
        let stock = crate::pool::key_stock(tx, &channels, !stock_only, at)?;
        if !stock_only {
            return list_in(tx, channels, stock, at);
        }
        // The overview shows counts. Avoid scanning every Key again for
        // editor versions or returning complete configuration and model IDs.
        let pools = pool_counts(tx, &stock)?;
        let overview = channels
            .iter()
            .map(|ch| {
                let name = text(&ch["name"]);
                json!({"name":name,"disabled":ch["disabled"],
                "model_count":ch["models"].as_array().map_or(0, |ids| ids.iter().map(text).collect::<HashSet<_>>().len()),
                "pool":pools.get(name).cloned().unwrap_or_else(|| json!({"total":0}))})
            })
            .collect::<Vec<_>>();
        Ok(json!({"channels":overview}))
    })
}

fn pool_counts(c: &Connection, stock: &crate::pool::KeyInventory) -> Result<Value> {
    let mut pools = json!({});
    for row in rows(
        c,
        "SELECT channel,status,count(*) n FROM accounts GROUP BY channel,status",
        [],
    )? {
        let p = &mut pools[text(&row["channel"])];
        p["total"] = json!(int(&p["total"]) + int(&row["n"]));
        p[text(&row["status"])] = row["n"].clone();
    }
    for (name, keys) in stock {
        let p = &mut pools[name];
        if p.is_null() {
            *p = json!({"total":0});
        }
        p["available"] = json!(keys.count);
    }
    Ok(pools)
}

pub(crate) fn list_in(
    c: &Connection,
    channels: Vec<Value>,
    stock: crate::pool::KeyInventory,
    at: i64,
) -> Result<Value> {
    let limits = key_groups(c)?;
    let editable = channels
        .iter()
        .filter(|ch| ordinary_channel(ch))
        .map(|ch| text(&ch["name"]))
        .collect::<Vec<_>>();
    let versions = key_versions(c, &editable, &limits)?;
    let circuit_states = circuits(c)?;
    let pools = pool_counts(c, &stock)?;
    let mut counts = BTreeMap::new();
    let mut catalogs = Vec::with_capacity(channels.len());
    for ch in &channels {
        // Count each model once per channel, keeping its first position.
        // Editing and version checks still use the original configuration.
        let source = ch["models"].as_array().ok_or_else(Error::internal)?;
        let mut seen = HashSet::with_capacity(source.len());
        let mut models = Vec::with_capacity(source.len());
        let mut paused = Vec::new();
        let paused_ids = ch["paused_models"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<HashSet<_>>();
        for m in source {
            let id = text(m);
            if !seen.insert(id) {
                continue;
            }
            models.push(m);
            let n = counts.entry(id).or_insert((0, 0));
            n.0 += 1;
            if paused_ids.contains(id) {
                paused.push(m);
            } else if ch["disabled"] == false {
                n.1 += 1
            }
        }
        catalogs.push((ch, models, paused, paused_ids));
    }
    let mut out = vec![];
    for (ch, models, paused, paused_ids) in catalogs {
        let name = text(&ch["name"]);
        let shared: Vec<_> = models.iter().filter(|m| counts[text(m)].0 > 1).collect();
        let last: Vec<_> = models
            .iter()
            .filter(|m| {
                counts[text(m)].1 == 1 && ch["disabled"] == false && !paused_ids.contains(text(m))
            })
            .collect();
        let test_models: Vec<_> = models.iter().filter(|m| chat_model(ch, text(m))).collect();
        let pool = pools
            .get(name)
            .cloned()
            .unwrap_or_else(|| json!({"total":0}));
        let available = stock.get(name).map(|keys| {
            models
                .iter()
                .filter(|m| keys.models.contains(text(m)))
                .collect::<Vec<_>>()
        });
        let mut item = json!({"name":name,"type":ch["type"],"group_ids":limits[name],"models":models,"test_models":test_models,"plugin_blocked":ch["plugin_blocked"],"kind":ch["kind"],"config":ch,"priority":ch["priority"],"weight":ch["weight"],
            "available_models":available,
            "key_version":versions.get(name).map_or("empty", String::as_str),
            "import_version":import_version(ch,&limits[name]),
            "shared_models":shared,"last_route":last,"paused_models":paused,"shared_key":int(&ch["shared_key"])!=0,
            "circuit":circuit_view(&circuit_states[name],at),"source":if ch["private"]==true{"plugin"}else if ch["type"]=="gpt"{"builtin"}else{"data"},"proxy":int(&ch["shared_key"])!=0||ch["managed_proxy"]==true,"capabilities":ch.get("capabilities").cloned().unwrap_or_else(||json!([ch["kind"]])),"stateless_keys":ch["stateless_keys"].as_bool().unwrap_or(ch["type"]!="gpt"),"streaming":matches!(text(&ch["type"]),"openai"|"gpt")||native_chat::supports(text(&ch["type"])),"pool":pool,"disabled":ch["disabled"]});
        if let Some(probes) = crate::gateway::diagnostics::injected_probe_models(c, ch, at)? {
            item["probe_models"] = probes;
        }
        item["config"]["group_ids"] = limits[name].clone();
        crate::api_fields::preserve_large_ids(&mut item["config"], &["group_ids"]);
        crate::api_fields::preserve_large_ids(&mut item, &["group_ids"]);
        out.push(item);
    }
    let mut providers = market::providers(c)?;
    for p in &mut providers {
        p.as_object_mut().unwrap().remove("bundle");
    }
    Ok(json!({"channels":out,"providers":providers,"circuit_enabled":circuit_enabled(c)?}))
}
fn import(c: &Connection, name: &str, key: &str, groups: &str) -> Result<Option<i64>> {
    if !key_valid(key) {
        return Err(Error::bad("请填写单个有效的上游 API Key"));
    }
    let id = import_identity(c, name, key, false)?;
    let count = c.execute("INSERT INTO accounts(channel,identity,secret,account_type,status,meta,group_ids,created_at,updated_at) VALUES(?,?,?,'apikey','active','{}',?,?,?) ON CONFLICT(channel,identity) DO NOTHING",
        params![name,id,json!({"api_key":key}).to_string(),groups,now(),now()])?;
    Ok((count != 0).then(|| c.last_insert_rowid()))
}
fn first_account(
    c: &Connection,
    name: &str,
    key: &str,
    groups: &Value,
    settings: &Value,
) -> Result<()> {
    if groups.is_array()
        && let Some(ids) = settings.get("group_ids")
        && group_ids(ids)? != *groups
    {
        return Err(Error::bad("首把 Key 自动继承渠道分组，请在导入后单独修改"));
    }
    let aid = import(c, name, key, &group_defaults(groups))?
        .ok_or_else(|| Error::conflict("密钥已存在"))?;
    if !settings.is_null() {
        let fields = settings
            .as_object()
            .ok_or_else(|| Error::bad("请检查账号设置"))?;
        if fields.keys().any(|k| {
            !matches!(
                k.as_str(),
                "name"
                    | "group_ids"
                    | "concurrency"
                    | "base_rpm"
                    | "priority"
                    | "rate_multiplier"
                    | "paused"
            )
        }) || text(&settings["name"]).contains(key)
        {
            return Err(Error::bad("账号设置无效，名称不能包含密钥"));
        }
        crate::pool::save(c, settings, Some(aid))?;
    }
    Ok(())
}
fn group_defaults(groups: &Value) -> String {
    if groups.is_null() {
        "[]".into()
    } else {
        groups.to_string()
    }
}

pub(crate) fn reset_key_overrides(c: &Connection, name: &str, groups: &Value) -> Result<()> {
    if groups.is_array() {
        c.execute(
            "UPDATE accounts SET group_ids=?1,updated_at=?2 WHERE channel=?3 AND group_ids<>?1
             AND json_type(secret,'$.api_key')='text' AND json_extract(meta,'$.shared_by') IS NULL",
            params![groups.to_string(), now(), name],
        )?;
    }
    // Never turn a donor's verified subset into unrestricted inheritance.
    c.execute(
        r#"UPDATE accounts SET meta=json_patch(meta,'{"model_routes":null}'),updated_at=?
           WHERE channel=? AND json_extract(meta,'$.model_routes') IS NOT NULL
             AND json_extract(meta,'$.shared_by') IS NULL"#,
        params![now(), name],
    )?;
    Ok(())
}
// Keep both historical naming conventions searchable. Reuse an existing
// account across the two import screens without renaming or merging rows.
pub(crate) fn import_identity(
    c: &Connection,
    name: &str,
    key: &str,
    from_pool: bool,
) -> Result<String> {
    let file_id = format!(
        "key-{}",
        &hex::encode(sha2::Sha256::digest(key.as_bytes()))[..24]
    );
    let channel_id = key_identity(name, key);
    let (preferred, other) = if from_pool {
        (file_id, channel_id)
    } else {
        (channel_id, file_id)
    };
    let row = one(
        c,
        "SELECT identity FROM accounts WHERE channel=?1 AND identity IN (?2,?3)
        ORDER BY CASE WHEN identity=?2 THEN 0 ELSE 1 END LIMIT 1",
        params![name, preferred, other],
    )?;
    Ok(row["identity"].as_str().map_or(preferred, str::to_owned))
}

pub fn key_identity(name: &str, key: &str) -> String {
    let name = crate::edition::current()
        .channels
        .map_or(name, |e| e.normalize(name));
    format!(
        "{name}-{}",
        &hex::encode(Sha1::digest(key.as_bytes()))[..16]
    )
}
pub fn check_name(name: &str) -> Result<()> {
    if crate::edition::current()
        .channels
        .is_some_and(|e| e.registered(name))
    {
        return Err(Error::conflict("该名称已由内置插件保留"));
    }
    if !(2..=32).contains(&name.len())
        || !name.bytes().enumerate().all(|(i, x)| {
            x.is_ascii_lowercase() || x.is_ascii_digit() || i > 0 && matches!(x, b'-' | b'_')
        })
    {
        return Err(Error::bad(
            "渠道名应为 2 到 32 位小写字母、数字、下划线或短横线",
        ));
    }
    Ok(())
}
pub(crate) fn save(c: &Connection, b: &Value, editing: Option<&str>) -> Result<Value> {
    let name = editing
        .unwrap_or(text(&b["name"]).trim())
        .to_ascii_lowercase();
    check_name(&name)?;
    let typ = b["type"].as_str().unwrap_or("openai");
    let raw = required(b, "base_url")?.trim_end_matches('/');
    let normalized = native_chat::address(typ, raw)?;
    // A legacy Messages proxy may serve /messages at its root. Editing its
    // models or limits must not silently change that endpoint to /v1/messages.
    let url = if editing.is_some()
        && typ == "anthropic-messages"
        && normalized != raw
        && scalar(
            c,
            "SELECT count(*) FROM channels WHERE name=? AND type=? AND base_url=?",
            params![name, typ, raw],
        )? != 0
    {
        raw
    } else {
        normalized.as_str()
    };
    let path = match typ {
        "openai" => {
            let p = text(&b["chat_path"]).trim();
            if p.is_empty() { "/chat/completions" } else { p }
        }
        "image" => "/images/generations",
        "video" => "/videos/generations",
        "speech" => "/audio/speech",
        "anthropic-messages" => "/messages",
        "gemini" => "/models",
        _ => {
            let p = market::providers(c)?
                .into_iter()
                .find(|p| p["id"] == typ)
                .ok_or_else(|| Error::bad("不支持此上游协议"))?;
            market::accepts(&p, url)?;
            "/chat/completions"
        }
    };
    let path = format!("/{}", path.trim_start_matches('/'));
    let models = submitted_models(&b["models"])?;
    if models.contains(&name) {
        return Err(Error::bad("请检查模型名称"));
    }
    ensure_models(c, &models)?;
    let mut mapping = mapping(&b["model_map"], true)?;
    let pairs = mapping.as_object().ok_or_else(Error::internal)?;
    let ids: HashSet<_> = models.iter().collect();
    if pairs.keys().any(|k| !ids.contains(k)) {
        return Err(Error::bad("映射名称不在模型清单"));
    }
    if pairs.values().any(|v| !valid_model(text(v))) {
        return Err(Error::bad("请检查映射的上游模型 ID"));
    }
    if typ == "gemini" {
        for model in &models {
            let target = mapping[model].as_str().unwrap_or(model);
            let id = gemini_model(target)?;
            if target != id {
                mapping[model] = json!(id);
            }
        }
    }
    let extra = headers(&b["headers"])?;
    if native_chat::supports(typ) {
        native_chat::check_headers(&extra)?;
    }
    let over = match b.get("param_override") {
        Some(v) => param_override(v)?,
        None if editing.is_some() => {
            let cur = one(
                c,
                "SELECT param_override FROM channels WHERE name=?",
                [&name],
            )?;
            decode(&cur["param_override"], json!({}))
        }
        None => json!({}),
    };
    let timeout = int(&b["timeout"]);
    let limit = int(&b["key_concurrency"]);
    if !(0..=3600).contains(&timeout) || !(0..=1000).contains(&limit) {
        return Err(Error::bad("超时或并发不正确"));
    }
    for row in rows(c, "SELECT name,models FROM channels WHERE name<>?", [&name])? {
        if models.iter().any(|m| row["name"] == *m)
            || has(&decode(&row["models"], json!([])), &name)
        {
            return Err(Error::conflict("模型与渠道名冲突"));
        }
    }
    let mut limits = key_groups(c)?;
    if editing.is_some()
        && let Some(expected) = b.get("expected_key_version")
        && expected
            != key_versions(c, &[&name], &limits)?
                .get(&name)
                .map_or("empty", String::as_str)
    {
        return Err(Error::conflict(
            "渠道配置、Key 或独立设置已变化，请重新读取后再保存",
        ));
    }
    if let Some(expected) = b.get("expected_group_ids")
        && group_ids(expected)? != limits[&name]
    {
        return Err(Error::conflict("渠道分组已变化，请重新打开渠道"));
    }
    if let Some(ids) = b.get("group_ids") {
        limits[&name] = checked_groups(c, ids)?;
        put_setting(c, KEY_GROUPS, &limits)?;
    }
    let specs = b.get("video_specs").cloned().unwrap_or(json!([]));
    if editing.is_some() {
        let changed=c.execute("UPDATE channels SET type=?,base_url=?,chat_path=?,models=?,model_map=?,headers=?,param_override=?,timeout=?,key_concurrency=?,notes=?,video_specs=?,updated_at=? WHERE name=? AND shared_key=0 AND (type IN ('openai','image','video','speech') OR (type=?1 AND (type IN ('anthropic-messages','gemini') OR base_url=?2)))",
            params![typ,url,path,json!(models).to_string(),mapping.to_string(),extra.to_string(),over.to_string(),timeout,limit,text(&b["notes"]),specs.to_string(),now(),name])?;
        if changed == 0 {
            return Err(Error::conflict("该渠道不可修改"));
        }
        reset_key_overrides(c, &name, &limits[&name])?;
    } else {
        let added = c.execute("INSERT INTO channels(name,type,base_url,chat_path,models,model_map,headers,param_override,timeout,key_concurrency,notes,video_specs,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(name) DO NOTHING",
            params![name,typ,url,path,json!(models).to_string(),mapping.to_string(),extra.to_string(),over.to_string(),timeout,limit,text(&b["notes"]),specs.to_string(),now(),now()])?;
        if added == 0 {
            return Err(Error::conflict(format!(
                "渠道 {name} 已存在，请在号池对应行导入 Key 或编辑渠道"
            )));
        }
        if let Some(k) = b["api_key"].as_str().filter(|k| !k.is_empty()) {
            first_account(c, &name, k.trim(), &limits[&name], &b["account"])?;
        }
        if native_chat::supports(typ) {
            set_disabled(c, &name, true)?;
        }
    }
    let mut row = load(c)?
        .into_iter()
        .find(|v| v["name"] == name)
        .ok_or_else(Error::missing)?;
    row["group_ids"] = limits[&name].clone();
    row["import_version"] = json!(import_version(&row, &limits[&name]));
    crate::api_fields::preserve_large_ids(&mut row, &["group_ids"]);
    Ok(json!({"ok":true,"name":name,"channel":row}))
}
pub(crate) fn set_disabled(c: &Connection, name: &str, off: bool) -> Result<Vec<String>> {
    // A removed built-in plugin does not own a custom channel that reuses its name.
    if scalar(
        c,
        "SELECT count(*) FROM channels WHERE name=? AND type<>'gpt'",
        [name],
    )? == 0
    {
        market::lifecycle::check(c, &format!("channel.{name}"))?;
    }
    let mut disabled =
        crate::api_fields::list_values(&setting(c, "disabled_channels", json!([]))?)?;
    disabled.retain(|n| n != name);
    if off {
        disabled.push(name.to_string());
    }
    put_setting(c, "disabled_channels", &json!(disabled))?;
    Ok(disabled)
}
pub(crate) fn handle(c: &Connection, cx: &Call, path: &[&str], uid: i64) -> Result<Value> {
    let b = &cx.body;
    if path.is_empty() && cx.method == "GET" {
        if cx.query("view") == "routing" {
            return read_snapshot(c, |tx| Ok(json!({"channels": configured(tx,true)?})));
        }
        if cx.query("view") == "stock" {
            return list_view(c, true);
        }
        return list(c);
    }
    // Global circuit-breaker switch: PATCH /api/admin/channels/circuit
    if path == ["circuit"] && cx.method == "PATCH" && b.get("enabled").is_some() {
        let on = b["enabled"]
            .as_bool()
            .ok_or_else(|| Error::bad("请指定熔断开关 enabled"))?;
        return write(c, |tx| {
            put_setting(tx, "channel_circuit_enabled", &json!(on))?;
            Ok(json!({"ok":true,"circuit_enabled":on}))
        });
    }
    write(c, |tx| {
        let mut virtual_channel = None;
        if let Some(name) = path.first()
            && scalar(tx, "SELECT count(*) FROM channels WHERE name=?", [*name])? != 1
        {
            let plugin = load(tx)?
                .into_iter()
                .find(|v| v["name"] == *name && v["private"] == true)
                .ok_or_else(Error::missing)?;
            if !matches!(
                path,
                [_, "switch"] | [_, "routing"] | [_, "circuit", "reset"]
            ) && !(matches!(path, [_, "keys"]) && plugin["stateless_keys"] == true)
            {
                return Err(Error::bad("内置渠道请通过插件或号池管理"));
            }
            virtual_channel = Some(plugin);
        }
        if path.first() == Some(&"gpt")
            && matches!(path, [_] | [_, "keys"])
            && scalar(
                tx,
                "SELECT count(*) FROM channels WHERE name='gpt' AND type='gpt'",
                [],
            )? != 0
        {
            return Err(Error::bad("请在号池管理原生账号"));
        }
        match (cx.method.as_str(), path) {
            ("POST", []) | ("PATCH", [_]) => {
                crate::catalog::admin::restore_mappings(tx, b, &b["models"], uid)?;
                let result = save(tx, b, path.first().copied())?;
                crate::pricing::apply_links(tx, b, &b["models"], uid)?;
                Ok(result)
            }
            ("DELETE", [name]) => {
                tx.execute(
                    "DELETE FROM pool_test_plans WHERE account_id IN (SELECT id FROM accounts WHERE channel=?)",
                    [*name],
                )?;
                let n = tx.execute("DELETE FROM accounts WHERE channel=?", [*name])?;
                tx.execute("DELETE FROM channels WHERE name=?", [*name])?;
                let mut limits = key_groups(tx)?;
                if limits
                    .as_object_mut()
                    .and_then(|m| m.remove(*name))
                    .is_some()
                {
                    put_setting(tx, KEY_GROUPS, &limits)?;
                }
                reset_circuit(tx, name)?;
                Ok(json!({"ok":true,"accounts_deleted":n}))
            }
            ("POST", [name, "keys"]) => {
                if b.as_object().is_some_and(|fields| {
                    fields.keys().any(|k| !matches!(k.as_str(), "key" | "keys"))
                }) {
                    return Err(Error::bad("导入只需填写 Key，其他设置请在导入后编辑"));
                }
                let keys = crate::api_fields::list_values(b.get("keys").unwrap_or(&b["key"]))?;
                if keys.is_empty() {
                    return Err(Error::bad("请填写 API Key"));
                }
                let limits = key_groups(tx)?;
                let expected = cx.query("expected_import_version");
                let channel = if let Some(mounted) = virtual_channel {
                    mounted
                } else {
                    let mut config = one(tx, "SELECT * FROM channels WHERE name=?", [*name])?;
                    if int(&config["shared_key"]) != 0 {
                        return Err(Error::bad("共享渠道请从共享 Key 页面提交"));
                    }
                    if !expected.is_empty() {
                        decode_config(&mut config);
                        let rules = policies_for(tx, &import_policy_ids(&config))?;
                        filter_deleted(&mut config, &rules);
                    }
                    config
                };
                if !expected.is_empty() && expected != import_version(&channel, &limits[*name]) {
                    return Err(Error::conflict("渠道配置已变化，请刷新后重新确认导入"));
                }
                let groups = group_defaults(&limits[*name]);
                let mut ids = Vec::new();
                for k in &keys {
                    if let Some(id) = import(tx, name, k, &groups)? {
                        ids.push(id);
                    }
                }
                let n = ids.len();
                let pool = one(
                    tx,
                    "SELECT COUNT(*) total,SUM(status='active') active FROM accounts WHERE channel=?",
                    [*name],
                )?;
                let mut result = json!({"ok":true,"channel":name,"imported":n,"account_ids":ids,"skipped":keys.len()-n,"total":keys.len(),"pool":pool});
                crate::api_fields::preserve_large_ids(&mut result, &["account_ids"]);
                Ok(result)
            }
            ("POST", [name, "circuit", "reset"]) => {
                reset_circuit(tx, name)?;
                Ok(json!({"ok":true,"name":name,"circuit":circuit_view(&Value::Null, now())}))
            }
            ("PATCH", [name, "switch"]) => {
                let off = b["disabled"]
                    .as_bool()
                    .ok_or_else(|| Error::bad("请指定渠道开关"))?;
                let disabled = set_disabled(tx, name, off)?;
                Ok(
                    json!({"ok":true,"disabled_channels":disabled,"name":name,"disabled":b["disabled"]}),
                )
            }
            ("PATCH", [name, "routing"]) => {
                let (p, w) = route_input(b, "priority", "weight")?;
                let mut r = setting(tx, "channel_routing", json!({}))?;
                // Compare the displayed pair inside the same write transaction.
                // Older clients submit just the two new values.
                if b.get("expected_priority").is_some() || b.get("expected_weight").is_some() {
                    let expected = route_input(b, "expected_priority", "expected_weight")?;
                    if expected != route_values(&r[*name]) {
                        return Err(Error::conflict("渠道路由已变化，请重新载入后再调整"));
                    }
                }
                r[*name] = json!({"priority":p,"weight":w});
                put_setting(tx, "channel_routing", &r)?;
                Ok(json!({"ok":true,"name":name,"priority":p,"weight":w,"routing":r}))
            }
            _ => Err(Error::missing()),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deleting_channel_retires_only_its_account_plans() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("schema.sql"))?;
        c.execute_batch(
            "INSERT INTO channels(name,base_url) VALUES('east',''),('west','');
             INSERT INTO accounts(id,channel,identity) VALUES(1,'east','a'),(2,'west','b'),(3,'east','c');
             INSERT INTO pool_test_plans(account_id,model,interval_seconds,enabled,next_run)
             VALUES(1,'demo',300,1,900),(2,'demo',300,1,900),(3,'demo',300,0,900);
             INSERT INTO pool_test_results(account_id,created_at,model,result) VALUES(1,600,'demo','{}');
             INSERT INTO usage_logs(user_id,channel,upstream_account_id,created_at) VALUES(1,'east',3,600);",
        )?;
        let cx = Call {
            method: "DELETE".into(),
            path: "/api/admin/channels/east".into(),
            q: Default::default(),
            headers: Default::default(),
            ip: [127, 0, 0, 1].into(),
            body: Value::Null,
            models: vec![],
            session_uid: None,
            audio: None,
            image_edit: None,
            upstream_ws: None,
        };
        assert_eq!(handle(&c, &cx, &["east"], 1)?["accounts_deleted"], 2);
        assert_eq!(
            rows(&c, "SELECT account_id FROM pool_test_plans", [])?,
            vec![json!({"account_id":2})]
        );
        assert_eq!(
            scalar(&c, "SELECT account_id FROM pool_test_results", [])?,
            1
        );
        assert_eq!(
            scalar(&c, "SELECT upstream_account_id FROM usage_logs", [])?,
            3
        );
        Ok(())
    }

    #[tokio::test]
    async fn single_probe_reloads_only_its_channel_and_donated_aliases() -> Result<()> {
        let c = match std::env::var("BITAPI_PG_TEST_URL") {
            Ok(url) => {
                let target = crate::test_postgres::test_database(&url).await;
                let c = Connection::postgres(target.as_str())?;
                crate::storage::schema::create(&c)?;
                c
            }
            Err(_) => {
                let c = Connection::open_in_memory()?;
                c.execute_batch(include_str!("schema.sql"))?;
                c
            }
        };
        c.execute_batch(
            r#"INSERT INTO channels(name,base_url,models,shared_key)
               VALUES('east','https://east.invalid','["base"]',1),
                     ('west','https://west.invalid','["other"]',1),
                     ('plain','https://plain.invalid','["plain"]',0);
               INSERT INTO accounts(channel,identity,meta)
               VALUES('east','first','{"model_routes":{"extra":"x","base":"b","gone":"z"}}'),
                     ('west','second','{"model_routes":{"unrelated":"y"}}');
               INSERT INTO catalog_changes(kind,target,actor_id,after_json,created_at)
               VALUES('model','extra',1,'{"published":false}',1),('model','gone',1,NULL,1);"#,
        )?;
        put_setting(&c, "channel_routing", &json!({"east":{"weight":4}}))?;
        for ch in load(&c)? {
            assert_eq!(load_for_probe(&c, text(&ch["name"]))?.channel, ch);
        }
        let east = load_for_probe(&c, "east")?.channel;
        assert_eq!(east["default_models"], json!(["base"]));
        assert_eq!(east["models"], json!(["base", "extra"]));
        assert_eq!(east["paused_models"], json!(["extra"]));
        // An unrelated policy that cannot be decoded must not break this probe.
        c.execute_batch(
            r#"INSERT INTO catalog_changes(kind,target,actor_id,after_json,created_at)
               VALUES('model','unrelated',1,'[]',2);
               UPDATE accounts SET meta='{"model_routes":{"replacement":"a"}}' WHERE channel='east';"#,
        )?;
        assert!(load_for_probe(&c, "west").is_err());
        let updated = load_for_probe(&c, "east")?.channel;
        assert_eq!(updated["models"], json!(["base", "replacement"]));
        assert_eq!(updated["weight"], 4);
        Ok(())
    }

    #[test]
    fn import_policy_ids_query_each_fully_mapped_model_once() {
        let models: Vec<_> = (0..1000).map(|n| format!("m{n}")).collect();
        let mut config = json!({"models":models,"model_map":{}});
        for id in &models {
            config["model_map"][id] = json!(format!("upstream-{id}"));
        }
        assert_eq!(import_policy_ids(&config), models);
    }

    #[test]
    fn import_policy_ids_skip_non_string_models() {
        let config = json!({"models":[null,"current",7,false],"model_map":{"legacy":"target"}});
        assert_eq!(import_policy_ids(&config), ["current", "legacy"]);
    }

    #[test]
    fn import_version_changes_when_a_mapping_only_model_is_deleted() {
        let c = Connection::open_in_memory().unwrap();
        c.execute(
            "CREATE TABLE catalog_changes(id INTEGER PRIMARY KEY,kind TEXT,target TEXT,after_json TEXT)",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO catalog_changes(kind,target) VALUES('model','legacy')",
            [],
        )
        .unwrap();
        let mut config = json!({"models":["current"],"model_map":{"legacy":"old-target"}});
        let expected = import_version(&config, &Value::Null);
        let rules = policies_for(&c, &import_policy_ids(&config)).unwrap();
        filter_deleted(&mut config, &rules);
        assert_eq!(config["model_map"], json!({}));
        assert_eq!(config["models"], json!(["current"]));
        assert_ne!(import_version(&config, &Value::Null), expected);
    }

    #[test]
    fn param_override_merges_and_protects_model_stream() {
        let mut body = json!({"model":"m1","stream":true,"temperature":0.7,"max_tokens":4096});
        apply_param_override(
            &mut body,
            &json!({"model":"evil","stream":false,"temperature":0.2,"max_tokens":8192,"top_p":0.9}),
        );
        assert_eq!(body["model"], "m1");
        assert_eq!(body["stream"], true);
        assert_eq!(body["temperature"], 0.2);
        assert_eq!(body["top_p"], 0.9);
        assert_eq!(body["max_tokens"], 4096); // cap takes the minimum
    }
    #[test]
    fn param_override_token_cap_cross_spelling_and_absent() {
        let mut body = json!({"model":"m","max_output_tokens":1000});
        apply_param_override(&mut body, &json!({"max_tokens":256}));
        assert_eq!(body["max_output_tokens"], 256);
        assert!(body.get("max_tokens").is_none());
        let mut body = json!({"model":"m","messages":[]});
        apply_param_override(&mut body, &json!({"max_completion_tokens":512}));
        assert_eq!(body["max_tokens"], 512);
    }
    #[test]
    fn param_override_validation() {
        assert_eq!(param_override(&json!("")).unwrap(), json!({}));
        assert_eq!(param_override(&json!("{\"a\":1}")).unwrap(), json!({"a":1}));
        assert!(param_override(&json!({"n":10})).is_err());
        assert!(param_override(&json!({"num_images":10})).is_err());
        let mut body = json!({"n":1,"num_images":1});
        apply_param_override(&mut body, &json!({"n":10,"num_images":10}));
        assert_eq!(body, json!({"n":1,"num_images":1}));
        assert!(param_override(&json!({"model":"x"})).is_err());
        assert!(param_override(&json!({"stream":true})).is_err());
        assert!(param_override(&json!({"max_tokens":-5})).is_err());
        assert!(param_override(&json!("[1]")).is_err());
        assert!(param_override(&json!("not json")).is_err());
    }
    #[test]
    fn probe_claim_is_single_winner_in_immediate_transaction() {
        let c = Connection::open_in_memory().unwrap();
        c.execute("CREATE TABLE settings(key TEXT PRIMARY KEY,value TEXT)", [])
            .unwrap();
        put_setting(
            &c,
            "channel_circuits",
            &json!({"half":{"state":"open","open_until":1,"probe_claimed_at":0}}),
        )
        .unwrap();
        let before = now();
        assert!(write(&c, |tx| claim_probe(tx, "half")).unwrap().0);
        let state = circuits(&c).unwrap();
        let claimed = int(&state["half"]["probe_claimed_at"]);
        assert!((before..=now()).contains(&claimed));
        assert_eq!(circuit_gate(&state["half"], now()), CircuitGate::Block);
        assert!(!write(&c, |tx| claim_probe(tx, "half")).unwrap().0);
        assert_eq!(
            circuits(&c).unwrap()["half"]["probe_claimed_at"],
            json!(claimed)
        );
    }

    #[test]
    fn stale_probe_token_cannot_release_new_lease() {
        let c = Connection::open_in_memory().unwrap();
        c.execute("CREATE TABLE settings(key TEXT PRIMARY KEY,value TEXT)", [])
            .unwrap();
        put_setting(
            &c,
            "channel_circuits",
            &json!({"half":{"state":"open","open_until":1,"probe_claimed_at":0}}),
        )
        .unwrap();
        let (_, old) = write(&c, |tx| claim_probe(tx, "half")).unwrap();
        let mut state = circuits(&c).unwrap();
        state["half"]["probe_claimed_at"] = json!(now() - CIRCUIT_PROBE_LEASE);
        put_setting(&c, "channel_circuits", &state).unwrap();
        let (_, new) = write(&c, |tx| claim_probe(tx, "half")).unwrap();
        assert_ne!(old, new);
        let mut state = circuits(&c).unwrap();
        if state["half"]["probe_token"] == old.clone().unwrap() {
            state["half"]["probe_claimed_at"] = json!(0);
            state["half"]["probe_token"] = Value::Null;
        }
        assert_eq!(state["half"]["probe_token"], json!(new.unwrap()));
        assert!(int(&state["half"]["probe_claimed_at"]) > 0);
    }

    #[test]
    fn late_outcomes_never_reclose_an_open_circuit_or_replace_a_new_probe() {
        let opened = circuit_next(&json!({"failures":4}), false, 100);
        assert!(!owns_outcome(&opened, None));
        assert!(!owns_outcome(&opened, Some("stale")));
        let held = json!({"state":"open","probe_token":"current"});
        assert!(owns_outcome(&held, Some("current")));
        assert!(!owns_outcome(&held, Some("stale")));
        assert!(!owns_outcome(&held, None));
        assert!(!owns_outcome(&Value::Null, Some("current")));
    }

    #[test]
    fn circuit_opens_after_five_failures_and_success_resets() {
        let mut s = Value::Null;
        for i in 1..5 {
            s = circuit_next(&s, false, 1000 + i);
            assert_eq!(s["state"], "closed");
            assert_eq!(circuit_gate(&s, 1000 + i), CircuitGate::Allow);
        }
        s = circuit_next(&s, false, 1010);
        assert_eq!(s["state"], "open");
        assert_eq!(s["open_until"], 1070);
        assert_eq!(circuit_gate(&s, 1069), CircuitGate::Block);
        assert_eq!(circuit_gate(&s, 1070), CircuitGate::Probe);
        let s = circuit_next(&s, true, 1071);
        assert_eq!(s["state"], "closed");
        assert_eq!(s["failures"], 0);
    }
    #[test]
    fn circuit_probe_failure_doubles_cooldown_to_cap_and_single_probe() {
        let mut s = json!({"failures":5,"state":"open","open_until":100,"cooldown":60,"probe_claimed_at":0});
        s = circuit_next(&s, false, 100);
        assert_eq!(s["cooldown"], 120);
        assert_eq!(s["open_until"], 220);
        for _ in 0..10 {
            s = circuit_next(&s, false, int(&s["open_until"]));
        }
        assert_eq!(s["cooldown"], CIRCUIT_MAX_COOLDOWN);
        // Single half-open probe: a fresh claim blocks, an expired lease frees.
        let claimed = json!({"state":"open","open_until":100,"cooldown":60,"probe_claimed_at":150});
        assert_eq!(circuit_gate(&claimed, 200), CircuitGate::Block);
        assert_eq!(
            circuit_gate(&claimed, 150 + CIRCUIT_PROBE_LEASE),
            CircuitGate::Probe
        );
        assert_eq!(circuit_view(&claimed, 200)["state"], "half_open");
        assert_eq!(circuit_view(&claimed, 90)["state"], "open");
    }
}
