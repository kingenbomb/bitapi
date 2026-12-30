//! Account-bound upstream operations. A timed-out POST is never retried.
//! Persist its outcome before attempting any optional quota refresh.
use super::*;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
const CREDITS: &str = "wham/rate-limit-reset-credits";
fn backend() -> String {
    let base = base();
    opt(
        "GPT_BACKEND_URL",
        base.strip_suffix("/codex").unwrap_or(&base),
    )
    .trim_end_matches('/')
    .to_owned()
}
fn bad() -> Error {
    Error::upstream("上游账号响应无效")
}
fn stale() -> Error {
    Error::conflict("操作已过期或资格已变化，请重新预览")
}
fn parent(c: &Connection, id: i64) -> Result<Value> {
    let r = account(c, id)?;
    if !crate::pool::native_parent(&r, &decode(&r["secret"], json!({}))) {
        return Err(Error::bad("请在原生主账号上执行"));
    }
    Ok(r)
}
struct Client {
    app: App,
    id: i64,
    auth: Value,
    http: reqwest::Client,
}
impl Client {
    async fn new(app: &App, id: i64) -> Result<Self> {
        let (auth, p) = authorize(app, id, false).await?;
        Ok(Self {
            app: app.clone(),
            id,
            auth,
            http: proxies::client(app, &p)?,
        })
    }
    fn request(&self, path: &str, method: reqwest::Method) -> Result<reqwest::RequestBuilder> {
        let url = endpoint(&format!("{}/{path}", backend()))?;
        let mut req = client_headers(self.http.request(method, url))
            .bearer_auth(required(&self.auth, "access_token")?)
            .timeout(Duration::from_secs(25));
        if !text(&self.auth["account_id"]).is_empty() {
            req = req.header("chatgpt-account-id", text(&self.auth["account_id"]))
        }
        Ok(req)
    }
    async fn get(&self, path: &str, query: &[(&str, &str)]) -> Result<Value> {
        let r = self
            .request(path, reqwest::Method::GET)?
            .query(query)
            .send()
            .await
            .map_err(|_| bad())?;
        if !r.status().is_success() {
            return Err(Error::upstream(format!(
                "查询账号返回 HTTP {}",
                r.status().as_u16()
            )));
        }
        let v: Value =
            serde_json::from_slice(&outbound::read_response(r).await?).map_err(|_| bad())?;
        if v["account_id"].is_string()
            && !text(&self.auth["account_id"]).is_empty()
            && self.auth["account_id"] != v["account_id"]
        {
            return Err(Error::conflict("账号身份不一致"));
        }
        Ok(v)
    }
    async fn cache(&self, field: &'static str, v: &Value) -> Result<()> {
        let id = self.id;
        let value = v.to_string();
        self.app.db.run(move|c|{
            if c.execute("UPDATE accounts SET meta=json_set(coalesce(meta,'{}'),?,json(?)) WHERE id=? AND channel='gpt'",params![format!("$.pool_{field}"),value,id])?!=1{return Err(Error::missing())}
            Ok(())
        }).await
    }
    async fn profile(&self, previous: &Value) -> Result<bool> {
        let doc = self.get("accounts/check/v4-2023-04-27", &[]).await?;
        let expected = text(&self.auth["account_id"]);
        let mut matches = Vec::new();
        for (key, item) in doc["accounts"].as_object().ok_or_else(bad)? {
            if !item.is_object() {
                continue;
            }
            let actual = text(&item["account"]["account_id"]);
            let id = if actual.is_empty() {
                key.as_str()
            } else {
                actual
            };
            if expected.is_empty() || expected == id {
                matches.push((id, item));
            }
        }
        if expected.is_empty() && matches.len() > 1 {
            matches.retain(|(_, item)| item["account"]["is_default"] == true);
        }
        let [(id, selected)] = matches.as_slice() else {
            return Err(Error::conflict("无法唯一确定账号工作区"));
        };
        let info = &selected["account"];
        let plan = first(&[
            &info["plan_type"],
            &selected["entitlement"]["subscription_plan"],
        ]);
        let email = first(&[&info["email"], &doc["user"]["email"], &self.auth["email"]]);
        let mut expires = epoch(&selected["entitlement"]["expires_at"]);
        let mut partial = false;
        if expires <= 0 && !matches!(plan.as_str(), "" | "free") {
            match self.get("subscriptions", &[("account_id", id)]).await {
                Ok(subscription) => expires = epoch(&subscription["active_until"]),
                Err(_) => {
                    partial = true;
                    if previous["account_id"] == *id {
                        expires = epoch(&previous["subscription_expires_at"]);
                    }
                }
            }
        }
        self.cache(
            "gpt_profile",
            &json!({"account_id":id,"email":email,"user_id":self.auth["user_id"],
            "plan_type":plan,"subscription_expires_at":(expires>0).then_some(expires),
            "workspace_name":info["name"].as_str(),"synced_at":now()}),
        )
        .await?;
        Ok(partial)
    }
    async fn invites(&self) -> Result<Value> {
        let program = match text(&self.auth["plan_type"]) {
            "team"
            | "business"
            | "self_serve_business_prolite"
            | "self_serve_business_usage_based"
            | "free_workspace"
            | "enterprise"
            | "enterprise_cbp_usage_based"
            | "enterprise_cbp_automation"
            | "edu"
            | "education" => "codex_referral_workspace",
            _ => "codex_referral_consumer",
        };
        let v = self
            .get(
                "referrals/invite/eligibility",
                &[("program_id", program), ("entrypoint", "persistent")],
            )
            .await?;
        let mut count = v["remaining_send_capacity"].as_i64().map(|n| n.max(0));
        let grants:Vec<_>=v["grants"].as_array().into_iter().flatten().map(|g|json!({"grant_type":g["grant_type"],"recipient":g["recipient"],"amount":g["amount"]})).collect();
        if !grants.is_empty() || !matches!(text(&v["offer_id"]), "" | "none") {
            count = count
                .zip(v["remaining_reward_capacity"].as_i64())
                .map(|(a, b)| a.min(b.max(0)));
        }
        if v["should_show"] != true {
            count = Some(0)
        }
        let out = json!({"program_id":program,"should_show":v["should_show"]==true,"requires_confirmation":v["requires_explicit_confirmation"]!=false,"available_invites":count,"grants":grants,"rules":v["rules"],"title":v["title"],"description":v["description"],"fetched_at":now()});
        self.cache("gpt_referrals", &out).await?;
        Ok(out)
    }

    async fn credits(&self) -> Result<(i64, Vec<(i64, String)>)> {
        let doc = self.get(CREDITS, &[]).await?;
        let mut cur = &doc;
        let mut count = None;
        while cur.is_object() {
            count = count.or_else(|| {
                cur.get("available_count")
                    .unwrap_or(&cur["availableCount"])
                    .as_i64()
                    .filter(|n| *n >= 0)
            });
            let Some(next) = ["credits", "rate_limit_reset_credits", "items", "data"]
                .iter()
                .find_map(|k| cur.get(k).filter(|v| v.is_object() || v.is_array()))
            else {
                break;
            };
            cur = next;
        }
        let mut candidates = vec![];
        let mut valid = 0;
        let mut exp = vec![];
        for item in cur.as_array().into_iter().flatten() {
            if !item.is_object()
                || item["is_supported_by_plan"] == false
                || !matches!(
                    text(&item["status"]).to_lowercase().as_str(),
                    "" | "available"
                )
                || !matches!(
                    text(item.get("reset_type").unwrap_or(&item["resetType"])),
                    "" | "codex_rate_limits"
                )
            {
                continue;
            }
            let until = epoch(item.get("expires_at").unwrap_or(&item["expiresAt"]));
            if until > 0 && until <= now() {
                continue;
            }
            valid += 1;
            if until > 0 {
                exp.push(until)
            }
            let id = first(&[&item["id"], &item["credit_id"], &item["creditId"]]);
            if !id.is_empty() && until > now() {
                candidates.push((until, id))
            }
        }
        let n = count
            .or_else(|| cur.is_array().then_some(valid))
            .ok_or_else(bad)?;
        exp.sort_unstable();
        candidates.sort();
        self.cache(
            "gpt_reset_credits",
            &json!({"available_count":n,"expirations":exp,"fetched_at":now()}),
        )
        .await?;
        Ok((n, candidates))
    }
    async fn usage(&self, shadow: bool) -> Result<Value> {
        let data = self.get("wham/usage", &[]).await?;
        let limits = if shadow {
            &data["additional_rate_limits"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|s| s["metered_feature"] == "codex_bengalfox")
                .ok_or_else(bad)?["rate_limit"]
        } else {
            &data["rate_limit"]
        };
        if !limits.is_object() {
            return Err(bad());
        }
        let a = &limits["primary_window"];
        let b = &limits["secondary_window"];
        let (short, long) = match (
            int(&a["limit_window_seconds"]),
            int(&b["limit_window_seconds"]),
        ) {
            (n, m) if n > 0 && m > 0 => {
                if n < m {
                    (a, b)
                } else {
                    (b, a)
                }
            }
            (n, _) if (1..=21600).contains(&n) => (a, b),
            (0, m) if m > 21600 => (a, b),
            _ => (b, a),
        };
        let window = |v: &Value, default: i64| {
            if !v.is_object() {
                return Value::Null;
            }
            let mut until = epoch(&v["reset_at"]);
            if until == 0
                && let Some(delay) = v["reset_after_seconds"].as_i64()
            {
                until = now().saturating_add(delay);
            }
            let used = v["used_percent"].as_f64();
            json!({"utilization":used,"used_percent":used,"reset_at":(until>0).then_some(until),"limit_window_seconds":v["limit_window_seconds"].as_i64().unwrap_or(default)})
        };
        let value = json!({"five_hour":window(short,18000),"seven_day":window(long,604800),"allowed":limits["allowed"],"limit_reached":limits["limit_reached"],"plan_type":data["plan_type"],"fetched_at":now()});
        let id = self.id;
        let copy = value.clone();
        self.app
            .db
            .run(move |c| {
                write(c, |tx| {
                    let row = account(tx, id)?;
                    let mut meta = decode(&row["meta"], json!({}));
                    let mut until = 0;
                    for (key, setting) in [("five_hour", "pause_5h"), ("seven_day", "pause_7d")] {
                        let threshold = meta["gpt_settings"]
                            .get(setting)
                            .map_or(Some(1.), Value::as_f64);
                        if threshold.is_some_and(|t| {
                            copy[key]["utilization"]
                                .as_f64()
                                .is_some_and(|p| p >= 100. * t)
                        }) && int(&copy[key]["reset_at"]) > now()
                        {
                            until = until.max(int(&copy[key]["reset_at"]));
                        }
                    }
                    meta["pool_upstream_usage"] = copy;
                    tx.execute(
                        "UPDATE accounts SET meta=?1,
                         upstream_until=CASE WHEN upstream_reason=?5 AND upstream_until>?6 AND upstream_until>?2 THEN upstream_until ELSE ?2 END,
                         upstream_reason=CASE WHEN upstream_reason=?5 AND upstream_until>?6 AND upstream_until>?2 THEN upstream_reason ELSE ?3 END
                         WHERE id=?4",
                        params![
                            meta.to_string(),
                            until,
                            if until > 0 {
                                "上游用量达到阈值"
                            } else {
                                ""
                            },
                            id,
                            crate::gateway::cooldown::REASON,
                            now()
                        ],
                    )?;
                    Ok(())
                })
            })
            .await?;
        Ok(value)
    }
    async fn intent(&self, action: &str, b: &Value) -> Result<Value> {
        match action {
            "referral" => {
                let email = required(b, "email")?;
                mail::address(email)?;
                let eligibility = self.invites().await?;
                if int(&eligibility["available_invites"]) < 1 {
                    return Err(Error::bad("没有可用邀请名额"));
                }
                Ok(
                    json!({"email":email,"program_id":eligibility["program_id"],"available_invites":eligibility["available_invites"],"requires_confirmation":eligibility["requires_confirmation"],"automatic":false}),
                )
            }
            "reset" => {
                let (n, credits) = self.credits().await?;
                if n < 1 {
                    return Err(Error::bad("没有可用的重置券"));
                }
                Ok(
                    json!({"units":1,"available_count":n,"expires_at":credits.first().map(|c|c.0),"credit_id":credits.first().map(|c|&c.1),"automatic":false}),
                )
            }
            _ => Err(Error::bad("未知上游操作")),
        }
    }
}
fn epoch(v: &Value) -> i64 {
    let n = v
        .as_i64()
        .or_else(|| {
            OffsetDateTime::parse(text(v), &Rfc3339)
                .ok()
                .map(|dt| dt.unix_timestamp())
        })
        .unwrap_or(0);
    if n > 10_000_000_000 { n / 1000 } else { n }
}
fn available(c: &Connection, id: i64, action: &str) -> Result<()> {
    if scalar(
        c,
        "SELECT count(*) FROM gpt_actions WHERE account_id=? AND action=? AND state IN ('unknown','running')",
        params![id, action],
    )? != 0
    {
        return Err(Error::conflict("已有同类操作尚未核对"));
    }
    Ok(())
}
fn preview(c: &Connection, id: i64, uid: i64, action: &str, mut v: Value) -> Result<Value> {
    parent(c, id)?;
    available(c, id, action)?;
    let key = crate::identifiers::random_hex::<16>();
    let request = format!(
        "{}-{}-4{}-8{}-{}",
        &key[..8],
        &key[8..12],
        &key[13..16],
        &key[17..20],
        &key[20..]
    );
    let at = now();
    c.execute("INSERT INTO gpt_actions(request_id,account_id,admin_id,action,state,created_at,intent) VALUES(?,?,?,?,'prepared',?,?)",params![request,id,uid,action,at,v.to_string()])?;
    v.as_object_mut().unwrap().remove("credit_id");
    v["expires_at"] = json!(v["expires_at"].as_i64().unwrap_or(at + 600).min(at + 600));
    v["request_id"] = json!(request);
    v["account_id"] = json!(id);
    v["action"] = json!(action);
    Ok(v)
}
fn claim(
    c: &Connection,
    id: i64,
    actor: i64,
    request: &str,
) -> Result<std::result::Result<Value, Value>> {
    let record = one(
        c,
        "SELECT * FROM gpt_actions WHERE request_id=? AND account_id=? AND admin_id=?",
        params![request, id, actor],
    )?;
    if record.is_null() {
        return Err(stale());
    }
    if record["state"] != "prepared" {
        return Ok(Err(decode(
            &record["result"],
            json!({"ok":false,"state":record["state"],"request_id":request}),
        )));
    }
    if int(&record["created_at"]) <= now() - 600 {
        return Err(stale());
    }
    available(c, id, text(&record["action"]))?;
    c.execute("UPDATE gpt_actions SET state='running',intent=json_set(intent,'$.started',?) WHERE request_id=?",params![now(),request])?;
    Ok(Ok(record))
}

async fn submit(client: &Client, record: &Value, posted: &mut bool) -> Result<Value> {
    let intent = decode(&record["intent"], json!({}));
    let reset = record["action"] == "reset";
    let (path, body) = if reset {
        let automatic = intent["automatic"] == true;
        let aid = client.id;
        if automatic {
            if !intent["credit_id"].is_string()
                || client
                    .app
                    .db
                    .run(move |c| eligible(c, aid))
                    .await?
                    .is_none()
            {
                return Err(stale());
            }
            client.usage(false).await?;
            if client
                .app
                .db
                .run(move |c| eligible(c, aid))
                .await?
                .is_none()
            {
                return Err(Error::conflict("上游额度已恢复或自动重置已关闭"));
            }
        }
        let (n, credits) = client.credits().await?;
        let mut payload = json!({"redeem_request_id":record["request_id"]});
        if n <= 0 || n != int(&intent["available_count"]) {
            return Err(stale());
        }
        if let Some(id) = intent["credit_id"].as_str() {
            if !credits
                .iter()
                .any(|(t, s)| s == id && *t == int(&intent["expires_at"]))
            {
                return Err(stale());
            }
            payload["credit_id"] = json!(id)
        }
        if automatic
            && client
                .app
                .db
                .run(move |c| eligible(c, aid))
                .await?
                .is_none()
        {
            return Err(stale());
        }
        ("wham/rate-limit-reset-credits/consume", payload)
    } else {
        let latest = client.invites().await?;
        if int(&latest["available_invites"]) < 1
            || latest["program_id"] != intent["program_id"]
            || latest["requires_confirmation"] != intent["requires_confirmation"]
        {
            return Err(stale());
        }
        (
            "referrals/invite",
            json!({"program_id":intent["program_id"],"entrypoint":"persistent","emails":[intent["email"]]}),
        )
    };
    let req = client.request(path, reqwest::Method::POST)?.json(&body);
    *posted = true;
    let res = req.send().await.map_err(|_| bad())?;
    if !res.status().is_success() {
        *posted = !matches!(
            res.status().as_u16(),
            400 | 401 | 403 | 404 | 409 | 422 | 429
        );
        return Err(Error::upstream(format!(
            "上游返回 HTTP {}",
            res.status().as_u16()
        )));
    }
    let v: Value =
        serde_json::from_slice(&outbound::read_response(res).await?).map_err(|_| bad())?;
    if !v["error"].is_null() || v["success"] == false {
        return Err(bad());
    }
    if reset {
        if v["code"].is_null() && v["windows_reset"].is_null() {
            return Err(bad());
        }
        Ok(
            json!({"code":v["code"],"windows_reset":v["windows_reset"],"expires_at":v["credit"]["expires_at"]}),
        )
    } else {
        if v["invites"]
            .as_array()
            .is_none_or(|a| a.len() != 1 || a[0].is_null())
        {
            return Err(bad());
        }
        Ok(json!({"sent":true,"email":intent["email"]}))
    }
}
async fn execute(app: &App, id: i64, uid: i64, key: String) -> Result<Value> {
    let request = key.clone();
    let record = match app
        .db
        .run(move |c| write(c, |tx| claim(tx, id, uid, &request)))
        .await?
    {
        Ok(v) => v,
        Err(prev) => return Ok(prev),
    };
    let mut posted = false;
    let outcome = async {
        let client = Client::new(app, id).await?;
        let value = submit(&client, &record, &mut posted).await?;
        Ok::<_, Error>((client, value))
    }
    .await;
    let mut result = match &outcome {
        Ok((_, output)) => json!({"state":"done","ok":true,"output":output}),
        Err(e) => {
            json!({"state":if posted{"unknown"}else{"failed"},"ok":false,"error":if posted{"上游结果未知，请先核对"}else{e.1.as_str()}})
        }
    };
    result["request_id"] = json!(key);
    result["action"] = record["action"].clone();
    let persisted = result.clone();
    app.db
        .run(move |c| {
            if c.execute(
                "UPDATE gpt_actions SET state=?,result=? WHERE request_id=? AND state='running'",
                params![text(&persisted["state"]), persisted.to_string(), key],
            )? != 1
            {
                return Err(stale());
            }
            Ok(())
        })
        .await?;
    if let Ok((client, _)) = outcome
        && record["action"] == "reset"
        && (client.usage(false).await.is_err() || client.credits().await.is_err())
    {
        result["warning"] = json!("重置成功，额度刷新未完成")
    }
    Ok(result)
}

pub(super) async fn disable_training(app: &App, id: i64) -> Result<Value> {
    app.db.run(move |c| parent(c, id).map(|_| ())).await?;
    let client = Client::new(app, id).await?;
    let response = client
        .request("settings/account_user_setting", reqwest::Method::PATCH)?
        .query(&[("feature", "training_allowed"), ("value", "false")])
        .send()
        .await
        .map_err(|_| bad())?;
    if !response.status().is_success() {
        return Err(Error::upstream(format!(
            "上游隐私设置返回 HTTP {}",
            response.status().as_u16()
        )));
    }
    client.cache("privacy_mode", &json!("training_off")).await?;
    Ok(json!({"ok":true,"result":"training_off"}))
}

// The pool automatically syncs visible rows. Share the in-flight request across tabs
// and keep a partial result if only one of the upstream endpoints failed.
struct SyncGuard<'a>(&'a State, i64);
impl Drop for SyncGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut running) = self.0.syncing.lock() {
            running.remove(&self.1);
        }
    }
}
pub(super) async fn sync_account(app: &App, id: i64, cx: &Call) -> Result<Value> {
    let guard = app
        .native
        .syncing
        .lock()
        .map_err(|_| Error::internal())?
        .insert(id)
        .then(|| SyncGuard(&app.native, id));
    let meta = app
        .db
        .run(move |c| Ok(decode(&account(c, id)?["meta"], json!({}))))
        .await?;
    let mut snapshot = meta
        .get("pool_gpt_sync")
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or(json!({}));
    let failed = snapshot["errors"]
        .as_object()
        .is_some_and(|m| !m.is_empty());
    let at = now();
    let cached = cx.body["force"] != true
        && at.saturating_sub(int(&snapshot["attempted_at"])) < if failed { 60 } else { 300 };
    let mut updated = false;
    if guard.is_some() && !cached {
        let mut errors = json!({});
        match Client::new(app, id).await {
            Err(e) => errors["credentials"] = json!(e.1),
            Ok(client) => {
                let shadow = meta["parent_account_id"].is_i64();
                match client.usage(shadow).await {
                    Ok(_) => updated = true,
                    Err(e) => errors["usage"] = json!(e.1),
                }
                if !shadow {
                    match client.profile(&meta["pool_gpt_profile"]).await {
                        Ok(partial) => {
                            updated = true;
                            if partial {
                                errors["subscription"] = json!("订阅到期时间读取失败")
                            }
                        }
                        Err(e) => errors["profile"] = json!(e.1),
                    }
                    match client.credits().await {
                        Ok(_) => updated = true,
                        Err(e) => errors["reset_credits"] = json!(e.1),
                    }
                }
            }
        }
        snapshot["attempted_at"] = json!(at);
        if updated {
            snapshot["updated_at"] = json!(now())
        }
        if errors == json!({}) {
            snapshot["synced_at"] = json!(now())
        }
        snapshot["errors"] = errors;
        let data = snapshot.to_string();
        app.db.run(move|c|{
            if c.execute("UPDATE accounts SET meta=json_set(coalesce(meta,'{}'),'$.pool_gpt_sync',json(?)) WHERE id=? AND channel='gpt'",params![data,id])?!=1{return Err(Error::missing())}
            Ok(())
        }).await?;
    }
    let (worker, call) = (app.clone(), cx.clone());
    let mut out = app
        .db
        .run(move |c| list(&worker, c, &call, Some(id)))
        .await?;
    let ok = snapshot["errors"].as_object().is_none_or(|m| m.is_empty());
    out["ok"] = json!(ok);
    out["partial"] = json!(!ok && updated);
    out["errors"] = snapshot["errors"].clone();
    out["cached"] = json!(cached);
    out["syncing"] = json!(guard.is_none());
    Ok(out)
}

pub(super) async fn refresh_usage(app: &App, id: i64) -> Result<Value> {
    let shadow = app
        .db
        .run(move |c| Ok(decode(&account(c, id)?["meta"], json!({}))["parent_account_id"].is_i64()))
        .await?;
    let client = Client::new(app, id).await?;
    let u = client.usage(shadow).await?;
    if !shadow {
        let _ = client.credits().await;
    }
    Ok(u)
}
pub(crate) async fn handle(app: &App, cx: &Call, uid: i64) -> Result<Value> {
    let (id, op) = cx
        .path
        .trim_start_matches("/api/admin/pool/accounts/")
        .split_once('/')
        .ok_or_else(Error::missing)?;
    let id = id.parse::<i64>().map_err(|_| Error::missing())?;
    app.db.run(move |c| parent(c, id).map(|_| ())).await?;
    match (cx.method.as_str(),op){
        ("GET","referrals")=>Client::new(app,id).await?.invites().await,
        ("GET","gpt-actions")=>app.db.run(move|c|{
            let mut history=rows(c,"SELECT request_id,action,state,created_at,result,json_extract(intent,'$.email') email,json_extract(intent,'$.automatic') automatic FROM gpt_actions WHERE account_id=? ORDER BY created_at DESC,rowid DESC LIMIT 30",[id])?;
            for r in &mut history{
                r["result"]=decode(&r["result"],Value::Null);
                r["automatic"]=json!(int(&r["automatic"])==1);
            }
            Ok(json!({"history":history}))
        }).await,
        ("POST","gpt-actions/preview")=>{
            let action=required(&cx.body,"action")?.to_string();
            let v=Client::new(app,id).await?.intent(&action,&cx.body).await?;
            app.db.run(move|c|write(c,|tx|preview(tx,id,uid,&action,v))).await
        }
        ("POST","gpt-actions/execute"|"gpt-actions/acknowledge")=>{
            if cx.body["confirmed"]!=true{return Err(Error::bad("请先核对并确认操作"))}
            let req=required(&cx.body,"request_id")?.to_owned();
            if op.ends_with("/execute"){return execute(app,id,uid,req).await}
            app.db.run(move|c|{
                if c.execute("UPDATE gpt_actions SET state='acknowledged' WHERE request_id=? AND account_id=? AND admin_id IN (?,0) AND (state='unknown' OR (state='running' AND coalesce(json_extract(intent,'$.started'),created_at)<?))",params![req,id,uid,now()-180])?!=1{return Err(stale())}
                Ok(json!({"ok":true}))
            }).await
        }
        _=>Err(Error::missing())
    }
}

fn trigger(meta: &Value, at: i64) -> Option<&'static str> {
    let cfg = &meta["gpt_settings"];
    if cfg["auto_reset"] != true
        || meta["admin_paused"] == true
        || int(&meta["admin_paused"]) > 0
        || !meta["parent_account_id"].is_null()
    {
        return None;
    }
    for (window, key) in [("five_hour", "reset_5h"), ("seven_day", "reset_7d")] {
        let usage = &meta["pool_upstream_usage"][window];
        let threshold = cfg[key].as_f64().unwrap_or(1.);
        if (0.01..=1.).contains(&threshold)
            && usage["utilization"]
                .as_f64()
                .is_some_and(|u| u >= threshold * 100.)
            && int(&usage["reset_at"]) > at
        {
            return Some(window);
        }
    }
    None
}
fn eligible(c: &Connection, id: i64) -> Result<Option<&'static str>> {
    let v=one(c,"SELECT meta FROM accounts WHERE channel='gpt' AND id=?1 AND status IN ('active','cooldown')
        AND (auto_pause_on_expired=0 OR account_expires_at=0 OR account_expires_at>?2) AND temp_until<=?2",[id,now()])?;
    Ok(trigger(&decode(&v["meta"], json!({})), now()))
}
async fn auto(app: &App, id: i64) -> Result<Value> {
    let Some(window) = app
        .db
        .run(move |c| {
            available(c, id, "reset")?;
            eligible(c, id)
        })
        .await?
    else {
        return Ok(json!({"state":"watching"}));
    };
    let client = Client::new(app, id).await?;
    let mut intent = client.intent("reset", &json!({})).await?;
    if !intent["credit_id"].is_string() {
        return Err(Error::bad("自动重置需要有效的重置券编号和过期时间"));
    }
    intent["automatic"] = json!(true);
    let pending = app
        .db
        .run(move |c| write(c, |tx| preview(tx, id, 0, "reset", intent)))
        .await?;
    let outcome = execute(app, id, 0, required(&pending, "request_id")?.to_owned()).await?;
    Ok(
        json!({"state":outcome["state"],"trigger":window,"request_id":pending["request_id"],"error":outcome["error"]}),
    )
}
impl App {
    pub async fn maintain_accounts(&self) -> Result<()> {
        use futures_util::{StreamExt, stream};
        let ids=self.db.run(|c|write(c,|tx|{
            let at=now();
            let ids=rows(tx,"SELECT id FROM accounts WHERE channel='gpt' AND status IN ('active','cooldown') AND json_extract(meta,'$.gpt_settings.auto_reset')=1
                AND coalesce(json_extract(meta,'$.admin_paused'),0)=0 AND json_extract(meta,'$.parent_account_id') IS NULL
                AND coalesce(json_extract(meta,'$.gpt_auto_reset_state.checked_at'),0)<=? ORDER BY coalesce(json_extract(meta,'$.gpt_auto_reset_state.checked_at'),0),id LIMIT 20",[at-60])?;
            for id in &ids{
                tx.execute("UPDATE accounts SET meta=json_set(meta,'$.gpt_auto_reset_state.checked_at',?) WHERE id=?",[at,int(&id["id"])])?;
            }
            Ok(ids)
        })).await?;
        let mut jobs=stream::iter(ids).map(|row|async move{
            let id=int(&row["id"]);
            let mut state=auto(self,id).await.unwrap_or_else(|e|json!({"state":"failed","error":e.1}));
            state["checked_at"]=json!(now());
            self.db.run(move|c|{
                c.execute("UPDATE accounts SET meta=json_set(meta,'$.gpt_auto_reset_state',json(?)) WHERE id=? AND channel='gpt'",params![state.to_string(),id])?;
                Ok(())
            }).await
        }).buffer_unordered(4);
        while let Some(status) = jobs.next().await {
            status?
        }
        Ok(())
    }
    pub async fn account_worker(self) {
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            if !self.pending() && self.maintain_accounts().await.is_err() {
                eprintln!("Account maintenance failed")
            }
        }
    }
}
