//! A donated key is probed without a write lock. Recheck the channel and policy
//! under the same transaction that inserts the account and any reward.
use crate::storage::Connection;
use crate::{db::*, *};
use rusqlite::params;
use std::collections::BTreeSet;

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
fn supported(ch: &Value) -> bool {
    ch["type"] == "openai" && ch["disabled"] == false && ch["models"][0].is_string()
}
fn allowed(rules: &Value, ch: &Value) -> bool {
    supported(ch)
        && (int(&ch["shared_key"]) != 0
            || rules["channels"] == json!([])
            || channels::has(&rules["channels"], text(&ch["name"])))
}
pub fn plugins(c: &Connection) -> Result<Value> {
    let choices: Vec<_> = channels::load(c)?
        .into_iter()
        .filter(|x| supported(x) && int(&x["shared_key"]) == 0)
        .map(|x| x["name"].clone())
        .collect();
    Ok(
        json!({"shared":policy(c)?,"providers":[],"pages":[],"extensions":[],"deployed":[],"installation":null,"reward_channels":choices}),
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
        json_extract(meta,'$.shared_key') shared_key FROM accounts WHERE json_valid(meta)
        AND json_extract(meta,'$.shared_by') IS NOT NULL AND (?1 IS NULL OR json_extract(meta,'$.shared_by')=?1)
        ORDER BY shared_at DESC,id DESC LIMIT ?2",params![uid,limit])?;
    for r in &mut records {
        r["shared_key"] = json!(int(&r["shared_key"]) != 0);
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
    for ch in channels::load(c)? {
        if !allowed(&r, &ch) {
            continue;
        }
        let name = text(&ch["name"]);
        names.push(ch["name"].clone());
        if int(&ch["shared_key"]) != 0 {
            endpoints[name] = ch["base_url"].clone();
        }
    }
    let rewards = count(c, uid)?;
    r["channels"] = json!(names);
    r["shared_endpoints"] = endpoints;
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
        let endpoint = base.strip_suffix("/chat/completions").unwrap_or(base);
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
        if !model.is_empty() && !valid(model, key) {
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
        if scalar(
            c,
            "SELECT count(*) FROM accounts WHERE channel=? AND identity=?",
            params![self.name, self.identity],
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
        if shared && !self.model.is_empty() && upstream(existing) != self.model {
            return Err(Error::bad("此渠道已绑定其他模型"));
        }
        let limit = int(&rules["max_per_user"]);
        if !shared && limit > 0 && int(&count(c, uid)?["n"]) >= limit {
            return Err(Error::bad("已达每人奖励上限"));
        }
        Ok((ch, if shared { 0.0 } else { num(&rules["amount"]) }))
    }
    fn accept(
        &self,
        tx: &Connection,
        uid: i64,
        prior: Option<&Value>,
        verified: &str,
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
        let alias = if let Some(ch) = prior {
            text(&ch["models"][0]).to_owned()
        } else {
            let alias = format!("shared/{}/{verified}", self.name);
            if scalar(
                tx,
                "SELECT count(*) FROM accounts WHERE channel=?",
                [&self.name],
            )? > 0
                || scalar(
                    tx,
                    "SELECT count(*) FROM channels ch,json_each(ch.models) m WHERE m.value COLLATE NOCASE IN (?,?)",
                    params![self.name, alias],
                )? > 0
            {
                return Err(Error::conflict("渠道名或模型标识已被占用"));
            }
            tx.execute("INSERT INTO channels(name,base_url,models,model_map,headers,shared_key,created_at,updated_at) VALUES(?,?,?,?, '{}',1,?,?)",
                params![self.name,self.endpoint,json!([alias]).to_string(),json!({(alias.clone()):verified}).to_string(),now(),now()])?;
            alias
        };
        let meta = json!({"shared_by":uid,"shared_at":now(),"probe_model":alias,"source":"user_share","shared_key":shared});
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
            json!({"ok":true,"channel":self.name,"identity":self.identity,"reward":reward,"probe_model":alias,"shared_key":shared}),
        )
    }
}
fn upstream(ch: &Value) -> &str {
    let model = text(&ch["models"][0]);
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
    let mut res = req.send().await.map_err(|_| fail())?;
    if !res.status().is_success() {
        return Err(fail());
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
pub async fn submit(app: &App, uid: i64, b: &Value) -> Result<Value> {
    let d = Arc::new(Donation::parse(b)?);
    let req = d.clone();
    let (existing, _) = app.db.run(move |c| req.inspect(c, uid)).await?;
    let mut model = d.model.clone();
    let req = if let Some(ch) = &existing {
        model = upstream(ch).to_owned();
        let base = text(&ch["base_url"]).trim_end_matches('/');
        let client = if int(&ch["shared_key"]) != 0 {
            channels::public_client(&channels::base(base)?).await?
        } else {
            app.client.clone()
        };
        channels::with_headers(
            client.post(format!(
                "{base}/{}",
                text(&ch["chat_path"]).trim_start_matches('/')
            )),
            &ch["headers"],
        )?
    } else {
        let client = channels::public_client(&channels::base(&d.endpoint)?).await?;
        if model.is_empty() {
            let doc = fetch(
                client
                    .get(format!("{}/models", d.endpoint))
                    .bearer_auth(&d.key),
                262144,
            )
            .await?;
            model = doc["data"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|m| text(&m["id"]))
                .find(|m| valid(m, &d.key))
                .ok_or_else(|| Error::bad("请输入此 Key 支持的模型"))?
                .to_owned();
        }
        client.post(format!("{}/chat/completions", d.endpoint))
    };
    let result=fetch(req.bearer_auth(&d.key).timeout(Duration::from_secs(15)).json(&json!({"model":model,"messages":[{"role":"user","content":"ping"}],"max_tokens":1,"temperature":0,"stream":false})),65536).await?;
    if !result["choices"][0]["message"].is_object() {
        return Err(Error::bad("上游未返回对话结果"));
    }
    app.db
        .run(move |c| write(c, |tx| d.accept(tx, uid, existing.as_ref(), &model)))
        .await
}

// Older shared endpoints may hold several keys with distinct verified
// upstream models. Single-model records store the public alias instead.
pub(crate) fn verified_for_test(ch: &Value, meta: &Value, model: &str) -> bool {
    if meta["verified_models"].is_array() {
        let mapped = ch["model_map"][model].as_str().unwrap_or(model);
        channels::has(&meta["verified_models"], mapped)
    } else {
        meta["probe_model"] == model
    }
}
