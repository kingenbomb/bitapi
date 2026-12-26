//! A donated key is probed without a write lock. Recheck the channel and policy
//! under the same transaction that inserts the account and any reward.
use crate::storage::Connection;
use crate::{db::*, *};
use rusqlite::params;
use std::collections::BTreeSet;

// Bound the number of real, potentially billable probes in one submission.
const MAX_MODELS: usize = 16;

pub fn defaults() -> Value {
    json!({"amount":2.0,"enabled":false,"channels":[],"max_per_user":0})
}
pub fn policy(c: &Connection) -> Result<Value> {
    let mut rules = setting(c, "share_rewards", Value::Null)?;
    let installed = setting(c, "plugin_shared_key", json!(!rules.is_null()))? == true;
    if rules.is_null() {
        rules = defaults();
    }
    if !installed {
        rules["enabled"] = json!(false);
    }
    Ok(json!({"id":"shared-key","installed":installed,"policy":rules}))
}
pub fn enabled(c: &Connection) -> Result<bool> {
    Ok(policy(c)?["policy"]["enabled"] == true)
}
// A channel may switch protocols after a Key was contributed. Only the
// original OpenAI chat protocol was verified for a donation.
pub(crate) fn supports_protocol(ch: &Value) -> bool {
    ch["type"] == "openai"
}
fn supported(ch: &Value) -> bool {
    supports_protocol(ch) && ch["disabled"] == false && ch["models"][0].is_string()
}
// A donation may use a site's public chat aliases, never another account's
// private mapping. The client does not receive the site's upstream names.
fn choices(ch: &Value) -> impl Iterator<Item = &str> {
    ch.get("default_models")
        .unwrap_or(&ch["models"])
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|m| channels::chat_model(ch, m) && !channels::has(&ch["paused_models"], m))
}
fn allowed(rules: &Value, ch: &Value) -> bool {
    supported(ch)
        && (int(&ch["shared_key"]) != 0
            || rules["channels"] == json!([])
            || channels::has(&rules["channels"], text(&ch["name"])))
}
pub fn plugins(c: &Connection) -> Result<Value> {
    let shared = if edition::plugin_enabled(c, "shared-key")? {
        policy(c)?
    } else {
        Value::Null
    };
    let choices: Vec<_> = channels::load(c)?
        .into_iter()
        .filter(|x| supported(x) && int(&x["shared_key"]) == 0)
        .map(|x| x["name"].clone())
        .collect();
    Ok(
        json!({"shared":shared,"providers":[],"pages":[],"extensions":[],"deployed":[],"installation":null,"reward_channels":choices}),
    )
}
fn validate(c: &Connection, p: &Value) -> Result<Value> {
    let amount = p["amount"]
        .as_f64()
        .filter(|a| (0.0..=1000.0).contains(a) && (a * 1e4).round() / 1e4 == *a)
        .ok_or_else(|| Error::bad("奖励应在 0 到 1000 美元之间，最多四位小数"))?;
    let limit = p["max_per_user"]
        .as_i64()
        .filter(|n| *n >= 0)
        .ok_or_else(|| Error::bad("请填写非负整数上限"))?;
    let enabled = p["enabled"]
        .as_bool()
        .ok_or_else(|| Error::bad("共享开关无效"))?;
    if enabled && amount <= 0.0 {
        return Err(Error::bad("启用前请设置奖励金额"));
    }
    let names = p["channels"]
        .as_array()
        .ok_or_else(|| Error::bad("渠道列表无效"))?;
    let mut selected = BTreeSet::new();
    for ch in names {
        if scalar(
            c,
            "SELECT count(*) FROM channels WHERE type='openai' AND shared_key=0 AND name=?",
            [text(ch)],
        )? != 1
        {
            return Err(Error::bad("请选择可接收共享 Key 的渠道"));
        }
        selected.insert(text(ch));
    }
    Ok(json!({"amount":amount,"max_per_user":limit,"channels":selected,"enabled":enabled}))
}
pub fn update(c: &Connection, b: &Value) -> Result<Value> {
    write(c, |tx| {
        market::lifecycle::check(tx, "shared-key")?;
        if b["action"] == "delete" {
            market::lifecycle::confirm(b, "shared-key")?;
            market::lifecycle::delete(tx, "shared-key")?;
            put_setting(tx, "plugin_shared_key", &json!(false))?;
            tx.execute("DELETE FROM settings WHERE key='share_rewards'", [])?;
            return Ok(json!({"ok":true}));
        }
        let state = policy(tx)?;
        let mut rules = state["policy"].clone();
        let action = required(b, "action")?;
        if (action == "install") == (state["installed"] == true) {
            return Err(Error::conflict("插件安装状态已变化，请刷新"));
        }
        match action {
            "configure" => {
                let next = validate(tx, &b["policy"])?;
                if next["enabled"] != rules["enabled"] {
                    return Err(Error::conflict("请单独操作共享开关"));
                }
                rules = next;
            }
            "enable" => {
                if validate(tx, &b["policy"])? != validate(tx, &rules)? {
                    return Err(Error::conflict("共享规则已变化，请刷新"));
                }
                rules["enabled"] = json!(true);
                rules = validate(tx, &rules)?;
            }
            "install" | "disable" | "uninstall" => rules["enabled"] = json!(false),
            _ => return Err(Error::bad("不支持此操作")),
        }
        put_setting(tx, "plugin_shared_key", &json!(action != "uninstall"))?;
        put_setting(tx, "share_rewards", &rules)?;
        policy(tx)
    })
}
fn count(c: &Connection, uid: i64) -> Result<Value> {
    one(
        c,
        "SELECT count(*) n,coalesce(sum(amount),0) earned FROM credit_ledger WHERE user_id=? AND reason='share_key'",
        [uid],
    )
}
fn items(c: &Connection, uid: Option<i64>, limit: i64) -> Result<Vec<Value>> {
    let mut records=rows(c,"SELECT channel,identity,status,json_extract(meta,'$.shared_by') shared_by,
        coalesce(json_extract(meta,'$.shared_at'),created_at) shared_at,coalesce(json_extract(meta,'$.probe_model'),'') probe_model,
        json_extract(meta,'$.shared_key') shared_key,json_extract(meta,'$.shared_models') shared_models
        FROM accounts WHERE json_valid(meta)
        AND json_extract(meta,'$.shared_by') IS NOT NULL AND (?1 IS NULL OR json_extract(meta,'$.shared_by')=?1)
        ORDER BY shared_at DESC,id DESC LIMIT ?2",params![uid,limit])?;
    for r in &mut records {
        r["shared_key"] = json!(int(&r["shared_key"]) != 0);
        r["shared_models"] = decode(&r["shared_models"], Value::Null);
        if uid.is_some() {
            r.as_object_mut().unwrap().remove("shared_by");
        }
    }
    Ok(records)
}
pub fn contributions(c: &Connection, limit: i64) -> Result<Value> {
    Ok(json!({"contributions":items(c,None,limit.clamp(1,1000))?}))
}
pub fn summary(c: &Connection, uid: i64) -> Result<Value> {
    let mut r = policy(c)?["policy"].clone();
    let mut names = vec![];
    let mut endpoints = json!({});
    let mut channel_models = json!({});
    for ch in channels::load(c)? {
        if !allowed(&r, &ch) {
            continue;
        }
        let name = text(&ch["name"]);
        names.push(ch["name"].clone());
        if int(&ch["shared_key"]) != 0 {
            endpoints[name] = ch["base_url"].clone();
        } else {
            channel_models[name] = json!(choices(&ch).collect::<Vec<_>>());
        }
    }
    let rewards = count(c, uid)?;
    r["channels"] = json!(names);
    r["shared_endpoints"] = endpoints;
    r["channel_models"] = channel_models;
    r["max_models"] = json!(MAX_MODELS);
    r["rewarded_count"] = rewards["n"].clone();
    r["earned"] = rewards["earned"].clone();
    r["items"] = json!(items(c, Some(uid), 100)?);
    Ok(r)
}

struct Donation {
    name: String,
    identity: String,
    key: String,
    endpoint: String,
    model: String,
}
impl Donation {
    fn parse(b: &Value) -> Result<Self> {
        let name = required(b, "channel")?.to_ascii_lowercase();
        channels::check_name(&name)?;
        let key = required(b, "key")?;
        if !(8..=512).contains(&key.len())
            || !key.bytes().all(|x| x.is_ascii_graphic() && x != b',')
        {
            return Err(Error::bad("请填写一把长度在 8 到 512 之间的 Key"));
        }
        let base = text(&b["endpoint"]).trim().trim_end_matches('/');
        let endpoint = base
            .strip_suffix("/chat/completions")
            .or_else(|| base.strip_suffix("/models"))
            .unwrap_or(base);
        if !endpoint.is_empty()
            && (endpoint.len() > 2048
                || channels::base(endpoint)?.scheme() != "https"
                || endpoint
                    .chars()
                    .any(|x| x.is_control() || x.is_whitespace())
                || endpoint.contains(key))
        {
            return Err(Error::bad("请填写公网 HTTPS 端点"));
        }
        let model = text(&b["model"]).trim();
        if !model.is_empty() && (!channels::valid_model(model) || model.contains(key)) {
            return Err(Error::bad("模型名称不正确"));
        }
        Ok(Self {
            identity: channels::key_identity(&name, key),
            name,
            key: key.into(),
            endpoint: endpoint.into(),
            model: model.into(),
        })
    }
    fn inspect(&self, c: &Connection, uid: i64) -> Result<(Option<Value>, f64)> {
        let rules = &policy(c)?["policy"];
        if rules["enabled"] != true {
            return Err(Error::bad("共享功能未开启"));
        }
        if channels::has(&setting(c, "disabled_channels", json!([]))?, &self.name) {
            return Err(Error::bad("渠道已下线"));
        }
        let identity = channels::import_identity(c, &self.name, &self.key, false)?;
        if scalar(
            c,
            "SELECT count(*) FROM accounts WHERE channel=? AND identity=?",
            params![self.name, identity],
        )? > 0
        {
            return Err(Error::conflict("这把 Key 已在号池中"));
        }
        let ch = channels::load(c)?
            .into_iter()
            .find(|ch| ch["name"] == self.name);
        let Some(ref existing) = ch else {
            if self.endpoint.is_empty() {
                return Err(Error::bad("请填写新渠道的端点"));
            }
            return Ok((None, 0.0));
        };
        if !allowed(rules, existing) {
            return Err(Error::bad("该渠道不接收共享 Key"));
        }
        let shared = int(&existing["shared_key"]) != 0;
        if (shared || !self.endpoint.is_empty())
            && self.endpoint != text(&existing["base_url"]).trim_end_matches('/')
        {
            return Err(Error::bad("端点与已有渠道不匹配"));
        }
        let limit = int(&rules["max_per_user"]);
        if !shared && limit > 0 && int(&count(c, uid)?["n"]) >= limit {
            return Err(Error::bad("已达每人奖励上限"));
        }
        Ok((ch, if shared { 0.0 } else { num(&rules["amount"]) }))
    }
    fn route(&self, ch: Option<&Value>, model: &str) -> Result<(String, String)> {
        if model.contains(&self.key) || !channels::valid_model(model) {
            return Err(Error::bad("模型名称不正确"));
        }
        if let Some(ch) = ch {
            if int(&ch["shared_key"]) == 0 {
                if !choices(ch).any(|id| id == model) {
                    return Err(Error::bad("请选择该渠道已启用的对话模型"));
                }
                return Ok((model.into(), mapped(ch, model).into()));
            }
            // Reuse the public alias of legacy contributed channels.
            if let Some(alias) = choices(ch).find(|m| mapped(ch, m) == model) {
                return Ok((alias.into(), model.into()));
            }
        }
        if !valid(model, &self.key) {
            return Err(Error::bad("模型名称不正确"));
        }
        let alias = format!("shared/{}/{model}", self.name);
        if ch.is_some_and(|c| {
            channels::has(&c["paused_models"], &alias)
                || channels::has(&c["models"], &alias)
                    && mapped(c, &alias) != model
                    && c["model_map"][&alias].is_string()
        }) {
            return Err(Error::bad("该模型已暂停或已绑定其他型号"));
        }
        Ok((alias, model.into()))
    }
    fn accept(
        &self,
        tx: &Connection,
        uid: i64,
        prior: Option<&Value>,
        verified: &[(String, String)],
    ) -> Result<Value> {
        let (ch, reward) = self.inspect(tx, uid)?;
        if ch.as_ref() != prior
            || scalar(
                tx,
                "SELECT count(*) FROM users WHERE id=? AND status='active'",
                [uid],
            )? != 1
        {
            return Err(Error::conflict("验活期间配置已变化，请重新提交"));
        }
        let shared = prior.is_none_or(|ch| int(&ch["shared_key"]) != 0);
        let models: Vec<_> = verified.iter().map(|(alias, _)| alias).collect();
        channels::ensure_models(tx, &models)?;
        let routes: std::collections::BTreeMap<_, _> =
            verified.iter().map(|(a, m)| (a, m)).collect();
        if shared {
            for alias in &models {
                if prior.is_some_and(|ch| channels::has(&ch["models"], alias)) {
                    continue;
                }
                if scalar(
                    tx,
                    "SELECT count(*) FROM channels ch,json_each(ch.models) m WHERE m.value COLLATE NOCASE IN (?,?)",
                    params![self.name, alias],
                )? > 0
                {
                    return Err(Error::conflict("渠道名或模型标识已被占用"));
                }
            }
        }
        if prior.is_none() {
            if scalar(
                tx,
                "SELECT count(*) FROM accounts WHERE channel=?",
                [&self.name],
            )? > 0
            {
                return Err(Error::conflict("渠道名已被占用"));
            }
            tx.execute("INSERT INTO channels(name,base_url,models,model_map,headers,shared_key,created_at,updated_at) VALUES(?,?,?,?, '{}',1,?,?)",
                params![self.name,self.endpoint,json!(models).to_string(),json!(routes).to_string(),now(),now()])?;
        }
        let alias = models[0];
        let meta = json!({"shared_by":uid,"shared_at":now(),"probe_model":alias,"source":"user_share","shared_key":shared,
            "shared_models":models, "model_routes":routes});
        tx.execute("INSERT INTO accounts(channel,identity,secret,status,meta,created_at,updated_at) VALUES(?,?,?,'active',?,?,?)",
            params![self.name,self.identity,json!({"api_key":self.key}).to_string(),meta.to_string(),now(),now()])?;
        if reward > 0.0 {
            let idem = format!("sharekey:{}:{}", self.name, self.identity);
            if scalar(
                tx,
                "SELECT count(*) FROM credit_ledger WHERE idem_key=?",
                [&idem],
            )? > 0
            {
                return Err(Error::conflict("该 Key 已被收录"));
            }
            wallet::credit(
                tx,
                uid,
                reward,
                "share_key",
                &idem,
                json!({"channel":self.name,"identity":self.identity}),
            )?;
        }
        Ok(
            json!({"ok":true,"channel":self.name,"identity":self.identity,"reward":reward,"probe_model":alias,"shared_key":shared,"shared_models":models}),
        )
    }
}
fn mapped<'a>(ch: &'a Value, model: &'a str) -> &'a str {
    ch["model_map"][model].as_str().unwrap_or(model)
}
fn valid(m: &str, k: &str) -> bool {
    !m.is_empty()
        && m.len() <= 160
        && !m.contains(k)
        && m.bytes()
            .enumerate()
            .all(|(i, b)| b.is_ascii_alphanumeric() || (i != 0 && b"._:/+@-".contains(&b)))
}
async fn fetch(req: reqwest::RequestBuilder, max: usize) -> Result<Value> {
    let fail = || Error::bad("验活失败，请核对密钥、端点与模型");
    let mut res = req.send().await.map_err(|e| {
        if e.is_timeout() {
            Error::bad("测试超时，请稍后重试")
        } else {
            fail()
        }
    })?;
    if !res.status().is_success() {
        return Err(match res.status().as_u16() {
            401 => Error::bad("上游未接受这把 Key"),
            403 => Error::bad("上游拒绝访问，请检查模型权限"),
            404 => Error::bad("上游未找到该模型或对话接口"),
            429 => Error::bad("上游限流或额度不足，请稍后重试"),
            _ => fail(),
        });
    }
    let mut body = vec![];
    while let Some(chunk) = res.chunk().await.map_err(|_| fail())? {
        if body.len() + chunk.len() > max {
            return Err(fail());
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| fail())
}
// The site chooses a reward channel's URL, headers and alias mapping. User
// endpoints, including existing shared ones, always go through public_client.
struct Probe {
    client: reqwest::Client,
    base: String,
    headers: Value,
    path: String,
}
impl Probe {
    async fn new(app: &App, d: &Donation, ch: Option<&Value>) -> Result<Self> {
        let base = ch
            .map(|c| text(&c["base_url"]).trim_end_matches('/'))
            .unwrap_or(&d.endpoint);
        let client = if ch.is_some_and(|c| int(&c["shared_key"]) == 0) {
            app.client.clone()
        } else {
            channels::public_client(&channels::base(base)?).await?
        };
        Ok(Self {
            client,
            base: base.into(),
            headers: ch
                .map(|v| v["headers"].clone())
                .unwrap_or_else(|| json!({})),
            path: ch
                .map(|v| text(&v["chat_path"]).trim_start_matches('/'))
                .unwrap_or("chat/completions")
                .into(),
        })
    }
    async fn discover(&self, d: &Donation, ch: Option<&Value>) -> Result<Vec<String>> {
        let list = channels::models(
            self.client.clone(),
            &self.base,
            &d.key,
            &self.headers,
            false,
        )
        .await?;
        let ids = list["models"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str);
        let models: Vec<String> = if let Some(ch) = ch.filter(|c| int(&c["shared_key"]) == 0) {
            let ids: BTreeSet<_> = ids.collect();
            choices(ch)
                .filter(|m| !m.contains(&d.key) && ids.contains(mapped(ch, m)))
                .map(str::to_owned)
                .collect()
        } else {
            ids.filter(|m| d.route(ch, m).is_ok())
                .map(str::to_owned)
                .collect()
        };
        if models.is_empty() {
            return Err(Error::bad("没有匹配的对话模型，可手动选择模型测试"));
        }
        Ok(models)
    }
    async fn test(&self, key: &str, model: &str) -> Result<()> {
        let req = channels::with_headers(
            self.client.post(format!("{}/{}", self.base, self.path)),
            &self.headers,
        )?;
        let payload = json!({"model":model,"messages":[{"role":"user","content":"ping"}],"max_tokens":1,"temperature":0,"stream":false});
        let result = fetch(
            req.bearer_auth(key)
                .timeout(Duration::from_secs(15))
                .json(&payload),
            65536,
        )
        .await?;
        if !result["choices"][0]["message"].is_object() || !result["error"].is_null() {
            return Err(Error::bad("上游未返回对话结果"));
        }
        Ok(())
    }
}
pub async fn handle(app: &App, uid: i64, cx: &Call) -> Result<Value> {
    let d = Arc::new(Donation::parse(&cx.body)?);
    let req = d.clone();
    let (existing, _) = app.db.run(move |c| req.inspect(c, uid)).await?;
    let ch = existing.as_ref();
    let probe = Probe::new(app, &d, ch).await?;
    if cx.path.ends_with("/models") {
        return Ok(json!({"models":probe.discover(&d,ch).await?}));
    }
    if cx.path.ends_with("/test") {
        let (alias, target) = d.route(ch, &d.model)?;
        let start = std::time::Instant::now();
        probe.test(&d.key, &target).await?;
        return Ok(
            json!({"ok":true,"model":d.model,"probe_model":alias,"duration_ms":start.elapsed().as_millis()}),
        );
    }
    // Keep single-model clients compatible. An explicit list must never
    // silently fall back to the first model of a channel.
    let mut selected = Vec::new();
    if let Some(list) = cx.body.get("models") {
        let ids = list
            .as_array()
            .filter(|v| !v.is_empty() && v.len() <= MAX_MODELS)
            .ok_or_else(|| {
                Error::bad(format!("每把 Key 请选择 1 到 {MAX_MODELS} 个模型进行验活"))
            })?;
        for item in ids {
            let m = text(item).trim();
            if m.is_empty() || selected.iter().any(|s| s == m) {
                return Err(Error::bad("请选择有效且不重复的模型"));
            }
            selected.push(m.to_owned());
        }
        if !d.model.is_empty() {
            let index = selected
                .iter()
                .position(|s| s == &d.model)
                .ok_or_else(|| Error::bad("测试模型不在选择范围内"))?;
            selected.swap(0, index);
        }
    } else if !d.model.is_empty() {
        selected.push(d.model.clone());
    } else if let Some(ch) = ch {
        let m = choices(ch)
            .next()
            .ok_or_else(|| Error::bad("渠道没有启用的对话模型"))?;
        selected.push(
            if int(&ch["shared_key"]) != 0 {
                mapped(ch, m)
            } else {
                m
            }
            .to_owned(),
        );
    } else {
        selected.push(probe.discover(&d, None).await?.remove(0));
    }
    let routes = selected
        .iter()
        .map(|m| d.route(ch, m))
        .collect::<Result<Vec<_>>>()?;
    for ((_, target), id) in routes.iter().zip(&selected) {
        probe
            .test(&d.key, target)
            .await
            .map_err(|e| Error::bad(format!("{id} 验活未通过，{}", e.1)))?;
    }
    app.db
        .run(move |c| write(c, |tx| d.accept(tx, uid, existing.as_ref(), &routes)))
        .await
}

// Older shared endpoints may hold several keys with distinct verified
// upstream models. Single-model records store the public alias instead.
pub(crate) fn verified_for_test(ch: &Value, meta: &Value, model: &str) -> bool {
    if meta["shared_models"].is_array() {
        channels::has(&meta["shared_models"], model)
    } else if meta["verified_models"].is_array() {
        let mapped = ch["model_map"][model].as_str().unwrap_or(model);
        channels::has(&meta["verified_models"], mapped)
    } else {
        meta["probe_model"] == model
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn self_hosted_contributions_keep_separate_verified_models() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("schema.sql"))?;
        c.execute("INSERT INTO users(email,password_hash,aff_code) VALUES('user@example.org','fixture','test')",[])?;
        let mut rules = defaults();
        rules["enabled"] = json!(true);
        put_setting(&c, "share_rewards", &rules)?;
        for (key, models) in [
            ("sample-one", vec!["first", "second"]),
            ("sample-two", vec!["third"]),
        ] {
            let d = Donation::parse(
                &json!({"channel":"custom","endpoint":"https://example.org/v1","key":key}),
            )?;
            let (prior, _) = d.inspect(&c, 1)?;
            let routes = models
                .iter()
                .map(|m| d.route(prior.as_ref(), m))
                .collect::<Result<Vec<_>>>()?;
            let result = write(&c, |tx| d.accept(tx, 1, prior.as_ref(), &routes))?;
            assert_eq!(result["reward"], 0.0);
            assert_eq!(
                result["shared_models"][0],
                format!("shared/custom/{}", models[0])
            );
        }
        let view = summary(&c, 1)?;
        assert_eq!(view["rewarded_count"], 0);
        assert_eq!(
            view["items"][0]["shared_models"],
            json!(["shared/custom/third"])
        );
        assert_eq!(
            view["items"][1]["shared_models"],
            json!(["shared/custom/first", "shared/custom/second"])
        );
        let ch = channels::load(&c)?.remove(0);
        assert_eq!(ch["models"].as_array().unwrap().len(), 3);
        let meta = decode(
            &one(&c, "SELECT meta FROM accounts WHERE id=2", [])?["meta"],
            Value::Null,
        );
        assert!(verified_for_test(&ch, &meta, "shared/custom/third"));
        assert!(!verified_for_test(&ch, &meta, "shared/custom/first"));
        Ok(())
    }
}
