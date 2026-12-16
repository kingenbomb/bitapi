use crate::market;
use crate::{App, Call, Error, Result, db::*, int, now, required, text};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use std::{
    collections::{BTreeMap, HashSet},
    net::IpAddr,
    time::Duration,
};
use url::Url;

pub fn valid_model(s: &str) -> bool {
    !s.is_empty()
        && s.chars().count() <= 256
        && !s
            .chars()
            .any(|x| x.is_whitespace() || x.is_control() || matches!(x, '*' | ','))
}
fn mapping(v: &Value) -> Result<Value> {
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
        map[k.trim()] = json!(v.trim());
    }
    Ok(map)
}
pub(crate) fn headers(v: &Value) -> Result<Value> {
    let out = mapping(v)?;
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
    let resolved = match url.host() {
        Some(url::Host::Ipv4(addr)) => vec![(addr, 443).into()],
        Some(url::Host::Ipv6(addr)) => vec![(addr, 443).into()],
        _ => tokio::time::timeout(
            Duration::from_secs(8),
            tokio::net::lookup_host((host, url.port_or_known_default().unwrap_or(443))),
        )
        .await
        .map_err(|_| Error::bad("上游地址解析超时"))?
        .map_err(|_| Error::bad("上游地址解析失败"))?
        .collect::<Vec<_>>(),
    };
    if resolved.is_empty() || resolved.iter().any(|v| !public(v.ip())) {
        return Err(Error::bad("请使用公网 HTTPS 地址"));
    }
    crate::http_client()
        .resolve_to_addrs(host, &resolved)
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|_| Error::internal())
}
pub(crate) async fn discover(app: &App, cx: &Call) -> Result<Value> {
    let b = &cx.body;
    let name = text(&b["channel"]).to_owned();
    let (addr, key, extra) = if !name.is_empty() {
        if b.get("base_url").is_some()
            || b.get("api_key").is_some()
            || b.get("headers").is_some()
            || b["try_v1"] == true
        {
            return Err(Error::bad("使用号池密钥时不能覆盖上游地址或请求头"));
        }
        app.db.run(move|c|{
            let v=one(c,"SELECT ch.base_url,ch.headers,json_extract(a.secret,'$.api_key') AS api_key FROM channels ch JOIN accounts a ON a.channel=ch.name
                WHERE ch.name=? AND ch.type IN ('openai','image','video','speech') AND ch.shared_key=0 AND a.status='active'
                AND coalesce(a.proxy_id,0)=0 AND coalesce(json_extract(a.meta,'$.shared_by'),0)=0 AND coalesce(json_extract(a.meta,'$.admin_paused'),0)=0
                AND a.temp_until<=? AND a.upstream_until<=? AND (a.auto_pause_on_expired=0 OR a.account_expires_at=0 OR a.account_expires_at>?)
                ORDER BY a.priority,a.last_check,a.id LIMIT 1",params![name,now(),now(),now()])?;
            Ok((required(&v,"base_url")?.to_owned(),required(&v,"api_key")?.to_owned(),decode(&v["headers"],json!({}))))
        }).await?
    } else {
        (
            required(b, "base_url")?.to_string(),
            text(&b["api_key"]).trim().to_owned(),
            headers(&b["headers"])?,
        )
    };
    if !key.is_empty() && !key_valid(&key) {
        return Err(Error::bad("请填写单个有效的 API Key"));
    }
    let url = base(&addr)?;
    let client = public_client(&url).await?;
    models(client, &addr, &key, &extra, b["try_v1"] == true).await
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
    let mut out = json!({});
    for r in rows(
        c,
        "SELECT id,target,after_json FROM catalog_changes WHERE id IN (SELECT max(id) FROM catalog_changes WHERE kind='model' GROUP BY target)",
        [],
    )? {
        let mut data = decode(&r["after_json"], Value::Null);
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
pub fn model_kind<'a>(ch: &'a Value, model: &str) -> &'a str {
    crate::edition::current()
        .channels
        .map_or_else(|| text(&ch["kind"]), |e| e.model_kind(ch, model))
}
pub fn chat_model(ch: &Value, model: &str) -> bool {
    model_kind(ch, model) == "chat"
        && crate::edition::current()
            .channels
            .is_none_or(|e| e.supports(ch, "chat", model))
}
pub fn load(c: &Connection) -> Result<Vec<Value>> {
    let mut list = rows(c, "SELECT * FROM channels ORDER BY name", [])?;
    if let Some(ext) = crate::edition::current().channels {
        ext.mount(c, &mut list)?;
    }
    let disabled = setting(c, "disabled_channels", json!([]))?;
    let routing = setting(c, "channel_routing", json!({}))?;
    let rules = policies(c)?;
    let plugins = market::providers(c)?;
    for item in &mut list {
        let name = text(&item["name"]).to_string();
        let route = &routing[&name];
        for key in ["models", "video_specs"] {
            item[key] = decode(&item[key], json!([]));
        }
        for key in ["model_map", "headers"] {
            item[key] = decode(&item[key], json!({}));
        }
        item["priority"] = json!(int(&route["priority"]));
        item["weight"] = json!(route["weight"].as_i64().unwrap_or(1));
        let plugin = plugins.iter().find(|p| p["id"] == item["type"]);
        let blocked = !matches!(
            text(&item["type"]),
            "openai" | "image" | "speech" | "video" | "gpt"
        ) && plugin.is_none_or(|p| p["enabled"] != true);
        item["plugin_blocked"] = json!(blocked);
        item["disabled"] = json!(has(&disabled, &name) || blocked);
        item["kind"] = if matches!(text(&item["type"]), "openai" | "gpt") || plugin.is_some() {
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
        let paused: Vec<_> = item["models"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|m| {
                let rule = &rules[text(m)];
                rule["published"] == false || has(&rule["disabled_channels"], &name)
            })
            .cloned()
            .collect();
        item["paused_models"] = json!(paused);
    }
    Ok(list)
}
pub fn list(c: &Connection) -> Result<Value> {
    let channels = load(c)?;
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
    let mut counts = BTreeMap::new();
    for ch in &channels {
        for m in ch["models"].as_array().into_iter().flatten() {
            let n = counts.entry(text(m)).or_insert((0, 0));
            n.0 += 1;
            if ch["disabled"] == false && !has(&ch["paused_models"], text(m)) {
                n.1 += 1
            }
        }
    }
    let mut out = vec![];
    for ch in &channels {
        let name = text(&ch["name"]);
        let models = ch["models"].as_array().ok_or_else(Error::internal)?;
        let shared: Vec<_> = models.iter().filter(|m| counts[text(m)].0 > 1).collect();
        let last: Vec<_> = models
            .iter()
            .filter(|m| {
                counts[text(m)].1 == 1
                    && ch["disabled"] == false
                    && !has(&ch["paused_models"], text(m))
            })
            .collect();
        let test_models: Vec<_> = models.iter().filter(|m| chat_model(ch, text(m))).collect();
        let pool = pools.get(name).cloned().unwrap_or(json!({"total":0}));
        out.push(json!({"name":name,"type":ch["type"],"models":models,"test_models":test_models,"plugin_blocked":ch["plugin_blocked"],"kind":ch["kind"],"config":ch,"priority":ch["priority"],"weight":ch["weight"],
            "shared_models":shared,"last_route":last,"paused_models":ch["paused_models"],"shared_key":int(&ch["shared_key"])!=0,
            "source":if ch["private"]==true{"plugin"}else if ch["type"]=="gpt"{"builtin"}else{"data"},"proxy":int(&ch["shared_key"])!=0||ch["managed_proxy"]==true,"capabilities":ch.get("capabilities").cloned().unwrap_or_else(||json!([ch["kind"]])),"stateless_keys":ch["stateless_keys"].as_bool().unwrap_or(ch["type"]!="gpt"),"streaming":matches!(text(&ch["type"]),"openai"|"gpt"),"pool":pool,"disabled":ch["disabled"]}));
    }
    let mut providers = market::providers(c)?;
    for p in &mut providers {
        p.as_object_mut().unwrap().remove("bundle");
    }
    Ok(json!({"channels":out,"providers":providers}))
}
fn import(c: &Connection, name: &str, key: &str) -> Result<usize> {
    if !key_valid(key) {
        return Err(Error::bad("请填写单个有效的上游 API Key"));
    }
    let id = key_identity(name, key);
    Ok(c.execute("INSERT INTO accounts(channel,identity,secret,status,meta,created_at,updated_at) VALUES(?,?,?,'active','{}',?,?) ON CONFLICT(channel,identity) DO NOTHING",
        params![name,id,json!({"api_key":key}).to_string(),now(),now()])?)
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
    let url = required(b, "base_url")?.trim_end_matches('/');
    base(url)?;
    let typ = b["type"].as_str().unwrap_or("openai");
    let path = match typ {
        "openai" => {
            let p = text(&b["chat_path"]).trim();
            if p.is_empty() { "/chat/completions" } else { p }
        }
        "image" => "/images/generations",
        "video" => "/videos/generations",
        "speech" => "/audio/speech",
        _ => {
            let p = market::providers(c)?
                .into_iter()
                .find(|p| p["id"] == typ)
                .ok_or_else(|| Error::bad("不支持此上游协议"))?;
            market::accepts(&p, url)?;
            if typ == "anthropic-messages" {
                "/messages"
            } else {
                "/chat/completions"
            }
        }
    };
    let path = format!("/{}", path.trim_start_matches('/'));
    let models = crate::keys::list_values(&b["models"])?;
    if models.is_empty() || models.iter().any(|s| !valid_model(s) || *s == name) {
        return Err(Error::bad("请检查模型名称"));
    }
    let mapping = mapping(&b["model_map"])?;
    if mapping
        .as_object()
        .unwrap()
        .keys()
        .any(|k| !models.contains(k))
    {
        return Err(Error::bad("映射名称不在模型清单"));
    }
    let extra = headers(&b["headers"])?;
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
    let specs = b.get("video_specs").cloned().unwrap_or(json!([]));
    if editing.is_some() {
        let changed=c.execute("UPDATE channels SET type=?,base_url=?,chat_path=?,models=?,model_map=?,headers=?,timeout=?,key_concurrency=?,notes=?,video_specs=?,updated_at=? WHERE name=? AND shared_key=0 AND (type IN ('openai','image','video','speech') OR (type=?1 AND base_url=?2))",
            params![typ,url,path,json!(models).to_string(),mapping.to_string(),extra.to_string(),timeout,limit,text(&b["notes"]),specs.to_string(),now(),name])?;
        if changed == 0 {
            return Err(Error::conflict("该渠道不可修改"));
        }
    } else {
        c.execute("INSERT INTO channels(name,type,base_url,chat_path,models,model_map,headers,timeout,key_concurrency,notes,video_specs,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)",
            params![name,typ,url,path,json!(models).to_string(),mapping.to_string(),extra.to_string(),timeout,limit,text(&b["notes"]),specs.to_string(),now(),now()])?;
        if let Some(k) = b["api_key"].as_str().filter(|k| !k.is_empty())
            && import(c, &name, k.trim())? != 1
        {
            return Err(Error::conflict("密钥已存在"));
        }
    }
    let row = load(c)?
        .into_iter()
        .find(|v| v["name"] == name)
        .ok_or_else(Error::missing)?;
    Ok(json!({"ok":true,"name":name,"channel":row}))
}
pub(crate) fn handle(c: &Connection, cx: &Call, path: &[&str]) -> Result<Value> {
    let b = &cx.body;
    if path.is_empty() && cx.method == "GET" {
        return list(c);
    }
    write(c, |tx| {
        let mut virtual_channel = false;
        if let Some(name) = path.first()
            && scalar(tx, "SELECT count(*) FROM channels WHERE name=?", [*name])? != 1
        {
            let plugin = load(tx)?
                .into_iter()
                .find(|v| v["name"] == *name && v["private"] == true)
                .ok_or_else(Error::missing)?;
            virtual_channel = true;
            if !matches!(path, [_, "switch"] | [_, "routing"])
                && !(matches!(path, [_, "keys"]) && plugin["stateless_keys"] == true)
            {
                return Err(Error::bad("内置渠道请通过插件或号池管理"));
            }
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
            ("POST", []) => save(tx, b, None),
            ("PATCH", [name]) => save(tx, b, Some(name)),
            ("DELETE", [name]) => {
                let n = tx.execute("DELETE FROM accounts WHERE channel=?", [*name])?;
                tx.execute("DELETE FROM channels WHERE name=?", [*name])?;
                Ok(json!({"ok":true,"accounts_deleted":n}))
            }
            ("POST", [name, "keys"]) => {
                if !virtual_channel
                    && scalar(tx, "SELECT shared_key FROM channels WHERE name=?", [*name])? != 0
                {
                    return Err(Error::bad("共享渠道请从共享 Key 页面提交"));
                }
                let keys = crate::keys::list_values(b.get("keys").unwrap_or(&b["key"]))?;
                if keys.is_empty() {
                    return Err(Error::bad("请填写 API Key"));
                }
                let mut n = 0;
                for k in &keys {
                    n += import(tx, name, k)?
                }
                let pool = one(
                    tx,
                    "SELECT COUNT(*) total,SUM(status='active') active FROM accounts WHERE channel=?",
                    [*name],
                )?;
                Ok(
                    json!({"ok":true,"channel":name,"imported":n,"skipped":keys.len()-n,"total":keys.len(),"pool":pool}),
                )
            }
            ("PATCH", [name, "switch"]) => {
                let mut disabled =
                    crate::keys::list_values(&setting(tx, "disabled_channels", json!([]))?)?;
                disabled.retain(|n| n != name);
                if b["disabled"]
                    .as_bool()
                    .ok_or_else(|| Error::bad("请指定渠道开关"))?
                {
                    disabled.push(name.to_string())
                }
                put_setting(tx, "disabled_channels", &json!(disabled))?;
                Ok(
                    json!({"ok":true,"disabled_channels":disabled,"name":name,"disabled":b["disabled"]}),
                )
            }
            ("PATCH", [name, "routing"]) => {
                let mut r = setting(tx, "channel_routing", json!({}))?;
                let (p, w) = (int(&b["priority"]), int(&b["weight"]));
                if !(-1000..=1000).contains(&p) || !(0..=1000).contains(&w) {
                    return Err(Error::bad("路由参数超出范围"));
                }
                r[*name] = json!({"priority":p,"weight":w});
                put_setting(tx, "channel_routing", &r)?;
                Ok(json!({"ok":true,"name":name,"priority":p,"weight":w,"routing":r}))
            }
            _ => Err(Error::missing()),
        }
    })
}
