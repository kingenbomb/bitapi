//! The native channel accepts administrator-authorized accounts. The endpoint
//! and client ID are deployment configuration, never part of an imported file.
use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use sha2::{Digest, Sha256};
use url::Url;
pub(crate) mod actions;
const CALLBACK: &str = "http://localhost:1455/auth/callback";

struct Flow {
    actor: i64,
    state: String,
    verifier: String,
    expires: i64,
    account: Option<i64>,
    previous: String,
    proxy: Option<i64>,
}

#[derive(Default)]
pub(crate) struct State {
    flows: Mutex<HashMap<String, Flow>>,
    syncing: Mutex<std::collections::HashSet<i64>>,
    refresh: Mutex<HashMap<i64, std::sync::Weak<tokio::sync::Mutex<()>>>>,
}

fn client_id() -> String {
    opt("GPT_CLIENT_ID", "app_EMoamEEZ73f0CkXaXp7hrann")
}
pub(crate) fn base() -> String {
    opt("GPT_BASE_URL", "https://chatgpt.com/backend-api/codex")
        .trim_end_matches('/')
        .to_owned()
}
fn models() -> Vec<String> {
    opt("GPT_MODELS", "gpt-5.6-sol,gpt-5.6-terra,gpt-5.6-luna")
        .split(',')
        .map(str::trim)
        .filter(|x| channels::valid_model(x))
        .map(str::to_owned)
        .collect()
}
fn endpoint(s: &str) -> Result<Url> {
    let u = Url::parse(s).map_err(|_| Error::bad("原生渠道地址无效"))?;
    if !u.username().is_empty()
        || u.password().is_some()
        || u.fragment().is_some()
        || u.query().is_some()
        || (u.scheme() != "https"
            && !(u.scheme() == "http" && matches!(u.host_str(), Some("127.0.0.1" | "[::1]"))))
    {
        return Err(Error::bad("原生渠道请使用 HTTPS"));
    }
    Ok(u)
}
pub(super) fn option() -> Value {
    json!({"name":"gpt","channel_type":"gpt","models":models(),"loaded":true,"capabilities":["chat"],"can_proxy":true,"pool_kinds":["account"]})
}
fn selected_proxy(b: &Value) -> Result<Option<i64>> {
    b.get("proxy_id")
        .filter(|id| !id.is_null())
        .map(proxies::selected_id)
        .transpose()
}
fn proxy(c: &Connection, id: Option<i64>) -> Result<String> {
    let Some(id) = id else {
        return Ok(String::new());
    };
    c.query_row(
        "SELECT url FROM pool_proxies WHERE id=? AND enabled=1",
        [id],
        |r| r.get(0),
    )
    .map_err(|_| Error::bad("代理不存在或已停用"))
}
fn account(c: &Connection, id: i64) -> Result<Value> {
    let r = one(
        c,
        "SELECT a.id,a.identity,a.secret,a.token,a.token_exp,a.proxy_id,a.meta FROM accounts a WHERE a.id=? AND a.channel='gpt' AND coalesce((SELECT type='gpt' FROM channels WHERE name='gpt'),?2)",
        params![id, edition::current().legacy_accounts],
    )?;
    if r.is_null() {
        return Err(Error::missing());
    }
    Ok(r)
}
fn unpack(app: &App, row: &Value) -> Result<Value> {
    let secret = decode(&row["secret"], json!({}));
    if edition::current().legacy_accounts && secret["native"].is_null() {
        let mut v = secret;
        let access = first(&[&row["token"], &v["access_token"]]);
        if access.is_empty() && text(&v["refresh_token"]).is_empty() {
            return Err(Error::conflict("请重新授权此账号"));
        }
        v["expires_at"] = if access.is_empty() {
            json!(1)
        } else {
            row["token_exp"].clone()
        };
        v["access_token"] = json!(access);
        if v["account_id"].is_null() {
            v["account_id"] = v["chatgpt_account_id"].clone()
        }
        return Ok(v);
    }
    let raw = verification::cipher(app, &format!("gpt:{}", text(&row["identity"])))
        .decrypt(text(&secret["native"]))
        .map_err(|_| Error::conflict("请重新授权此账号"))?;
    serde_json::from_slice(&raw).map_err(|_| Error::conflict("无法读取账号授权"))
}
fn token_claims(s: &str) -> Value {
    s.split('.')
        .nth(1)
        .and_then(|v| B64.decode(v).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(Value::Null)
}
fn first(values: &[&Value]) -> String {
    values
        .iter()
        .map(|v| text(v).trim())
        .find(|s| !s.is_empty())
        .unwrap_or("")
        .to_owned()
}
// Claims are labels for routing only. They never grant a local permission.
fn normalized(data: &Value, prev: &Value) -> Result<Value> {
    let raw = data
        .get("tokens")
        .or_else(|| data.get("credentials"))
        .unwrap_or(data);
    let access = required(raw, "access_token")?;
    let refresh = first(&[&raw["refresh_token"], &prev["refresh_token"]]);
    if access.len() > 32768
        || refresh.len() > 32768
        || !access.bytes().all(|x| x.is_ascii_graphic())
    {
        return Err(Error::bad("凭据格式无效"));
    }
    let claims = token_claims(access);
    let profile = token_claims(text(&raw["id_token"]));
    let info = &claims["https://api.openai.com/auth"];
    let account = first(&[
        &info["chatgpt_account_id"],
        &profile["https://api.openai.com/auth"]["chatgpt_account_id"],
        &raw["account_id"],
        &raw["chatgpt_account_id"],
        &prev["account_id"],
    ]);
    let user = first(&[
        &info["chatgpt_user_id"],
        &claims["sub"],
        &profile["sub"],
        &raw["user_id"],
        &prev["user_id"],
    ]);
    let email = first(&[
        &profile["email"],
        &claims["https://api.openai.com/profile"]["email"],
        &claims["email"],
        &raw["email"],
        &data["email"],
        &prev["email"],
    ])
    .to_lowercase();
    if (account.is_empty() && user.is_empty() && email.is_empty())
        || [&email, &user, &account].iter().any(|v| {
            v.len() > 254
                || v.contains(access)
                || !refresh.is_empty() && v.contains(&refresh)
                || v.chars().any(char::is_control)
        })
    {
        return Err(Error::bad("凭据缺少有效的账号身份"));
    }
    let mut expiry = int(&claims["exp"]);
    if expiry <= 0 {
        expiry = int(&raw["expires_at"]);
        if expiry > 10_000_000_000 {
            expiry /= 1000
        }
    }
    if expiry <= 0 && int(&raw["expires_in"]) > 0 {
        expiry = now().saturating_add(int(&raw["expires_in"]))
    }
    if expiry > 0 && expiry <= now() && refresh.is_empty() {
        return Err(Error::bad("凭据已过期"));
    }
    let plan = first(&[
        &info["chatgpt_plan_type"],
        &raw["plan_type"],
        &prev["plan_type"],
    ]);
    let v = json!({"access_token":access,"refresh_token":refresh,"email":email,"account_id":account,"user_id":user,"expires_at":expiry,"plan_type":plan,"auth_mode":if access.starts_with("at-"){"personal_access_token"}else{"oauth"}});
    for key in ["account_id", "user_id", "email"] {
        if !text(&prev[key]).is_empty() && prev[key] != v[key] {
            return Err(Error::conflict("重新授权的账号身份不一致"));
        }
    }
    Ok(v)
}
fn store(
    app: &App,
    c: &Connection,
    identity: &str,
    id: i64,
    v: &Value,
    authorization_revision: Option<&str>,
) -> Result<()> {
    let encrypted =
        verification::cipher(app, &format!("gpt:{identity}")).encrypt(v.to_string().as_bytes());
    let secret = json!({"native":encrypted,"refreshable":!text(&v["refresh_token"]).is_empty(),
        "auth_mode":v["auth_mode"],"authorization_revision":authorization_revision});
    c.execute("UPDATE accounts SET secret=?,token=NULL,token_exp=?,updated_at=? WHERE id=? AND channel='gpt'",params![secret.to_string(),int(&v["expires_at"]),now(),id])?;
    Ok(())
}
fn save(
    app: &App,
    c: &Connection,
    raw: &Value,
    flow: Option<&Flow>,
    replace: bool,
) -> Result<(i64, &'static str)> {
    let mut v = normalized(raw, &Value::Null)?;
    let identity = first(&[&v["email"], &v["user_id"], &v["account_id"]]);
    let id = if let Some(id) = flow.and_then(|f| f.account) {
        id
    } else {
        scalar(
            c,
            "SELECT coalesce(max(id),0) FROM accounts WHERE channel='gpt' AND identity=?",
            [&identity],
        )?
    };
    let at = now();
    let (aid, action) = if id > 0 {
        let row = account(c, id)?;
        if !replace {
            return Ok((id, "skipped"));
        }
        if flow.is_some_and(|f| f.previous != crate::sha256_hex(text(&row["secret"]))) {
            return Err(Error::conflict("账号已变更，请重新授权"));
        }
        let old = unpack(app, &row)?;
        if !["user_id", "account_id", "email"]
            .iter()
            .any(|k| !text(&old[k]).is_empty() && old[k] == v[k])
        {
            return Err(Error::conflict("账号不匹配"));
        }
        v = normalized(raw, &old)?;
        (id, "updated")
    } else {
        let base = base();
        endpoint(&base)?;
        if models().is_empty() {
            return Err(Error::bad("未配置有效的 GPT 模型"));
        }
        c.execute("INSERT INTO channels(name,type,base_url,chat_path,models,headers,model_map,created_at,updated_at)
          VALUES('gpt','gpt',?,'/responses',?,'{}','{}',?,?) ON CONFLICT(name) DO NOTHING",params![base,json!(models()).to_string(),at,at])?;
        if scalar(
            c,
            "SELECT count(*) FROM channels WHERE name='gpt' AND type='gpt'",
            [],
        )? != 1
        {
            return Err(Error::conflict("gpt 渠道名已占用"));
        }
        c.execute("INSERT INTO accounts(channel,identity,account_type,status,secret,meta,created_at,updated_at)
         VALUES('gpt',?,'oauth','active','{}','{}',?,?)",params![identity,at,at])?;
        (c.last_insert_rowid(), "imported")
    };
    let actual: String = c.query_row("SELECT identity FROM accounts WHERE id=?", [aid], |r| {
        r.get(0)
    })?;
    // A new import or manual authorization invalidates in-flight diagnostics.
    // Keep this revision on automatic refresh, including absent legacy values.
    store(
        app,
        c,
        &actual,
        aid,
        &v,
        Some(&crate::identifiers::random_hex::<16>()),
    )?;
    if let Some(f) = flow {
        proxy(c, f.proxy)?;
        c.execute(
            "UPDATE accounts SET proxy_id=? WHERE id=?",
            params![f.proxy, aid],
        )?;
    }
    Ok((aid, action))
}
pub(crate) fn import(app: &App, c: &Connection, b: &Value, preview: bool) -> Result<Value> {
    let mut raw = vec![];
    for file in std::iter::once(&b["content"]).chain(b["contents"].as_array().into_iter().flatten())
    {
        let s = text(file).trim().trim_start_matches('\u{feff}');
        if s.is_empty() {
            continue;
        }
        // The GPT import form also accepts one access token per line. As with
        // JSON input, normalized() must find an account identity in the data.
        if !s.starts_with(['{', '[', '"']) {
            for line in s.lines().map(str::trim).filter(|v| !v.is_empty()) {
                if line.split('.').count() != 3 {
                    return Err(Error::bad(
                        "请提供 JSON 凭据文件或每行一个带账号身份的访问令牌",
                    ));
                }
                raw.push(json!({"access_token":line}));
            }
            continue;
        }
        for entry in serde_json::Deserializer::from_str(s).into_iter::<Value>() {
            let obj = entry.map_err(|_| Error::bad("请选择 JSON 凭据文件或逐行 JSON"))?;
            if let Some(list) = obj.as_array().or_else(|| obj["accounts"].as_array()) {
                raw.extend(list.iter().cloned())
            } else {
                raw.push(obj)
            }
        }
    }
    if raw.is_empty() && b["accounts"].is_array() {
        raw = b["accounts"].as_array().unwrap().clone()
    }
    if raw.is_empty() || raw.len() > 1000 {
        return Err(Error::bad("请提供 1 到 1000 个账号"));
    }
    let tx = c.write_transaction()?;
    let mut result = json!({"total":raw.len(),"imported":0,"updated":0,"failed":0,"skipped":0,"warnings":[],"preview":preview});
    let mut items = vec![];
    for (i, mut v) in raw.into_iter().enumerate() {
        if v["accessToken"].is_string() && v["access_token"].is_null() {
            v["access_token"] = v["accessToken"].take();
            if v["email"].is_null() && v["user"]["email"].is_string() {
                v["email"] = v["user"]["email"].clone();
            }
        }
        tx.execute_batch("SAVEPOINT native_import")?;
        let (id, action, msg) = match save(app, &tx, &v, None, b["update_existing"] == true) {
            Ok((id, a)) => (Some(id), a, ""),
            Err(e) if e.0.is_client_error() => {
                tx.execute_batch("ROLLBACK TO native_import")?;
                (None, "failed", "请核对身份、凭据和渠道配置")
            }
            Err(e) => return Err(e),
        };
        tx.execute_batch("RELEASE native_import")?;
        if action == "imported" && b["setup_models"] == true {
            tx.execute("UPDATE accounts SET status='unchecked' WHERE id=?", [id])?;
        }
        result[action] = json!(int(&result[action]) + 1);
        let mut item = json!({"index":i+1,"account_id":id,"action":action,"message":msg});
        api_fields::preserve_large_ids(&mut item, &["account_id"]);
        items.push(item);
    }
    result["items"] = json!(items);
    if preview {
        tx.rollback()?
    } else {
        if int(&result["imported"]) > 0 {
            rebuild(&tx)?;
        }
        tx.commit()?
    }
    Ok(result)
}

pub(crate) fn start(app: &App, c: &Connection, b: &Value, actor: i64) -> Result<Value> {
    let id = match &b["account_id"] {
        Value::Null => None,
        value => Some(
            api_fields::record_id(value)
                .filter(|id| *id > 0)
                .ok_or_else(|| Error::bad("账号 ID 无效"))?,
        ),
    };
    let previous = if let Some(aid) = id {
        account(c, aid)?
    } else {
        Value::Null
    };
    if id.is_some() && !decode(&previous["meta"], json!({}))["parent_account_id"].is_null() {
        return Err(Error::bad("请在主账号上重新授权"));
    }
    let pid = selected_proxy(b)?.or(previous["proxy_id"].as_i64());
    proxy(c, pid)?;
    let state = crate::identifiers::random(32);
    let verifier = crate::identifiers::random(48);
    let challenge = B64.encode(Sha256::digest(verifier.as_bytes()));
    let sid = crate::identifiers::random(32);
    let mut url = endpoint(&opt(
        "GPT_AUTHORIZE_URL",
        "https://auth.openai.com/oauth/authorize",
    ))?;
    url.query_pairs_mut().extend_pairs([
        ("client_id", client_id().as_str()),
        ("response_type", "code"),
        ("redirect_uri", CALLBACK),
        ("scope", "openid profile email offline_access"),
        ("state", state.as_str()),
        ("code_challenge", &challenge),
        ("code_challenge_method", "S256"),
        ("id_token_add_organizations", "true"),
        ("codex_cli_simplified_flow", "true"),
    ]);
    let mut flows = app.native.flows.lock().map_err(|_| Error::internal())?;
    let at = now();
    flows.retain(|_, f| f.expires > at);
    let expires = at + 1800;
    flows.insert(
        sid.clone(),
        Flow {
            actor,
            state,
            verifier,
            account: id,
            previous: crate::sha256_hex(text(&previous["secret"])),
            proxy: pid,
            expires,
        },
    );
    Ok(json!({"session_id":sid,"auth_url":url.as_str(),"expires_at":expires}))
}
fn consume(app: &App, b: &Value, actor: i64) -> Result<(Flow, String)> {
    let bad = || Error::bad("请输入本次授权跳转后的完整回调地址");
    let url = Url::parse(required(b, "callback_url")?).map_err(|_| bad())?;
    if &url[..url::Position::AfterPath] != CALLBACK || url.fragment().is_some() {
        return Err(bad());
    }
    let field = |key: &str| -> Result<String> {
        let mut v = url.query_pairs().filter(|(k, _)| k == key);
        let (_, s) = v.next().ok_or_else(bad)?;
        if s.is_empty() || s.len() > 10000 || v.next().is_some() {
            return Err(bad());
        }
        Ok(s.into_owned())
    };
    let state = field("state")?;
    let code = field("code")?;
    let sid = required(b, "session_id")?;
    let mut flows = app.native.flows.lock().map_err(|_| Error::internal())?;
    let flow = flows.get(sid).ok_or_else(bad)?;
    if flow.actor != actor || flow.expires <= now() || !auth::equal(&state, &flow.state) {
        return Err(bad());
    }
    Ok((flows.remove(sid).ok_or_else(bad)?, code))
}
async fn exchange(app: &App, p: &str, form: &[(&str, &str)]) -> Result<Value> {
    let url = endpoint(&opt("GPT_TOKEN_URL", "https://auth.openai.com/oauth/token"))?;
    let res = proxies::client(app, p)?
        .post(url)
        .timeout(Duration::from_secs(30))
        .header("Accept", "application/json")
        .form(form)
        .send()
        .await
        .map_err(|_| Error::upstream("无法连接授权服务"))?;
    if !res.status().is_success() {
        return Err(Error::bad(format!(
            "授权服务返回 HTTP {}",
            res.status().as_u16()
        )));
    }
    let raw = outbound::read_response(res).await?;
    serde_json::from_slice(&raw).map_err(|_| Error::upstream("授权服务响应无效"))
}
pub(crate) async fn finish(app: &App, cx: &Call, actor: i64) -> Result<Value> {
    let (flow, code) = consume(app, &cx.body, actor)?;
    let pid = flow.proxy;
    let p = app.db.run(move |c| proxy(c, pid)).await?;
    let v = exchange(
        app,
        &p,
        &[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("code_verifier", &flow.verifier),
            ("client_id", &client_id()),
            ("redirect_uri", CALLBACK),
        ],
    )
    .await?;
    let (worker, call) = (app.clone(), cx.clone());
    app.db
        .run(move |c| {
            write(c, |tx| {
                if proxy(tx, pid)? != p {
                    return Err(Error::conflict("授权期间代理已变化"));
                }
                let (id, action) = save(&worker, tx, &v, Some(&flow), flow.account.is_some())?;
                if action == "imported" && call.body["setup_models"] == true {
                    tx.execute("UPDATE accounts SET status='unchecked' WHERE id=?", [id])?;
                }
                rebuild(tx)?;
                let mut out = list(&worker, tx, &call, Some(id))?;
                out["action"] = json!(action);
                out["ok"] = json!(true);
                Ok(out)
            })
        })
        .await
}

async fn authorize(app: &App, id: i64, force: bool) -> Result<(Value, String)> {
    let id=app.db.run(move|c|{
        let source=one(c,"SELECT json_extract(meta,'$.parent_account_id') parent FROM accounts WHERE id=? AND channel='gpt'",[id])?;
        if let Some(parent)=source["parent"].as_i64(){
            if force||scalar(c,"SELECT count(*) FROM accounts WHERE id=?1 AND channel='gpt' AND status='active' AND coalesce(json_extract(meta,'$.admin_paused'),0)=0 AND (auto_pause_on_expired=0 OR account_expires_at=0 OR account_expires_at>?2) AND temp_until<=?2",[parent,now()])?!=1{
                return Err(Error::conflict("请核对主账号状态"));
            }
            Ok(parent)
        }else{Ok(id)}
    }).await?;
    let lock = {
        let mut map = app.native.refresh.lock().map_err(|_| Error::internal())?;
        map.retain(|_, l| l.strong_count() > 0);
        let lock = map
            .get(&id)
            .and_then(std::sync::Weak::upgrade)
            .unwrap_or_default();
        map.insert(id, Arc::downgrade(&lock));
        lock
    };
    let _token = lock.lock().await;
    let (row, p) = app
        .db
        .run(move |c| {
            let row = account(c, id)?;
            let p = proxy(c, row["proxy_id"].as_i64())?;
            Ok((row, p))
        })
        .await?;
    let prev = unpack(app, &row)?;
    let expiry = int(&prev["expires_at"]);
    if !force
        && (expiry == 0
            || expiry > now() + 90
            || expiry > now() && text(&prev["refresh_token"]).is_empty())
    {
        return Ok((prev, p));
    }
    let refresh =
        required(&prev, "refresh_token").map_err(|_| Error::conflict("请重新授权此账号"))?;
    let raw = exchange(
        app,
        &p,
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh),
            ("client_id", &client_id()),
        ],
    )
    .await?;
    let v = normalized(&raw, &prev)?;
    let (worker, updated) = (app.clone(), v.clone());
    app.db
        .run(move |c| {
            write(c, |tx| {
                let current = account(tx, id)?;
                if current["secret"] != row["secret"] || current["proxy_id"] != row["proxy_id"] {
                    return Err(Error::conflict("刷新期间账号已修改"));
                }
                // Explicit refresh supersedes probes that used the old credential.
                // A request's own automatic renewal belongs to its original revision.
                let explicit = force.then(crate::identifiers::random_hex::<16>);
                let secret = decode(&row["secret"], Value::Null);
                store(
                    &worker,
                    tx,
                    text(&row["identity"]),
                    id,
                    &updated,
                    explicit
                        .as_deref()
                        .or_else(|| secret["authorization_revision"].as_str()),
                )
            })
        })
        .await?;
    Ok((v, p))
}

pub(crate) async fn request(
    app: &App,
    id: i64,
    method: reqwest::Method,
    path: &str,
) -> Result<reqwest::RequestBuilder> {
    let (auth, p) = authorize(app, id, false).await?;
    authorized(app, &auth, &p, method, path)
}

pub(crate) fn session_headers(
    req: reqwest::RequestBuilder,
    headers: &Value,
    session_id: &str,
) -> Result<reqwest::RequestBuilder> {
    // Do not allow a legacy override to append a second, unscoped session.
    let mut headers = headers.clone();
    if let Some(values) = headers.as_object_mut() {
        values.retain(|name, _| !name.eq_ignore_ascii_case("session_id"));
    }
    Ok(channels::with_headers(req, &headers)?.header("session_id", session_id))
}

pub(crate) async fn socket_request(
    app: &App,
    id: i64,
    headers: &Value,
    session_id: &str,
) -> Result<(reqwest::RequestBuilder, [u8; 32])> {
    let (auth, p) = authorize(app, id, false).await?;
    let req = authorized(app, &auth, &p, reqwest::Method::GET, "responses")?;
    let mut key = Sha256::new();
    key.update(id.to_be_bytes());
    for v in [
        &p,
        text(&auth["access_token"]),
        text(&auth["account_id"]),
        session_id,
        &headers.to_string(),
    ] {
        key.update(v.as_bytes());
        key.update([0]);
    }
    Ok((
        session_headers(req, headers, session_id)?,
        key.finalize().into(),
    ))
}

fn client_headers(req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    let version = opt("GPT_CLIENT_VERSION", "0.177.4");
    req.header("originator", "codex_cli_rs")
        .header("version", &version)
        .header(
            reqwest::header::USER_AGENT,
            format!("codex_cli_rs/{version}"),
        )
}

fn authorized(
    app: &App,
    auth: &Value,
    p: &str,
    method: reqwest::Method,
    path: &str,
) -> Result<reqwest::RequestBuilder> {
    let url = endpoint(&format!("{}/{path}", base()))?;
    let mut req = client_headers(proxies::client(app, p)?.request(method, url))
        .bearer_auth(required(auth, "access_token")?);
    if let Some(account) = auth["account_id"].as_str().filter(|s| !s.is_empty()) {
        req = req.header("chatgpt-account-id", account);
    }
    Ok(req)
}

pub(super) async fn sync(app: &App, id: i64, action: &str, cx: &Call) -> Result<Value> {
    if action == "refresh" {
        authorize(app, id, true).await?;
    } else if action == "usage" {
        return Ok(json!({"ok":true,"result":actions::refresh_usage(app, id).await?}));
    } else if action == "privacy" {
        return actions::disable_training(app, id).await;
    } else if action == "sync" {
        return actions::sync_account(app, id, cx).await;
    } else {
        let before = if cx.body["preview"] == true {
            None
        } else {
            Some(
                app.db
                    .run(move |c| read_snapshot(c, |tx| probe_snapshot(tx, id, None)))
                    .await?,
            )
        };
        let res = request(app, id, reqwest::Method::GET, "models")
            .await?
            .query(&[("client_version", opt("GPT_CLIENT_VERSION", "0.166.0"))])
            .timeout(Duration::from_secs(25))
            .send()
            .await
            .map_err(|_| Error::upstream("模型列表请求失败"))?;
        if !res.status().is_success() {
            return Err(Error::upstream(format!(
                "模型列表返回 HTTP {}",
                res.status().as_u16()
            )));
        }
        let v: Value = serde_json::from_slice(&outbound::read_response(res).await?)
            .map_err(|_| Error::upstream("模型列表无效"))?;
        let ids: std::collections::BTreeSet<_> = v
            .get("models")
            .unwrap_or(&v["data"])
            .as_array()
            .into_iter()
            .flatten()
            .filter(|x| x["visibility"] != "hide" && x["supported_in_api"] != false)
            .map(|x| first(&[&x["slug"], &x["id"], x]))
            .filter(|s| channels::valid_model(s))
            .take(1000)
            .collect();
        if ids.is_empty() {
            return Err(Error::upstream("未获取到可用模型"));
        }
        let Some(before) = before else {
            return Ok(json!({"upstream_models":ids,"source":"upstream"}));
        };
        // Two detections can finish in the same second, with identical lists.
        let keep = json!({"models":ids,"checked_at":now(),"revision":crate::identifiers::random_hex::<16>()});
        let result = app
            .db
            .run(move |c| {
                write(c, |tx| {
                    if probe_snapshot(tx, id, None)? != before {
                        return Err(Error::conflict("检测期间账号、渠道或模型已变化"));
                    }
                    let r = account(tx, id)?;
                    let mut meta = decode(&r["meta"], json!({}));
                    meta["pool_gpt_manifest"] = keep;
                    tx.execute(
                        "UPDATE accounts SET meta=?,last_check=? WHERE id=?",
                        params![meta.to_string(), now(), id],
                    )?;
                    rebuild(tx)?;
                    catalog(tx, id)
                })
            })
            .await?;
        return Ok(result);
    }
    let (worker, call) = (app.clone(), cx.clone());
    app.db.run(move |c| list(&worker, c, &call, Some(id))).await
}

pub(super) fn policy(v: &Value) -> Result<Value> {
    if !v.is_object() {
        return Err(Error::bad("账号策略无效"));
    }
    let mut out = v.clone();
    for field in ["model_mapping", "compact_model_mapping"] {
        if let Some(mapping) = v.get(field)
            && mapping.as_object().is_none_or(|map| {
                map.len() > 1000
                    || map
                        .iter()
                        .any(|(k, v)| !channels::valid_model(k) || !channels::valid_model(text(v)))
            })
        {
            return Err(Error::bad("模型映射无效"));
        }
    }
    if let Some(list) = v.get("model_whitelist")
        && list
            .as_array()
            .is_none_or(|a| a.len() > 1000 || a.iter().any(|s| !channels::valid_model(text(s))))
    {
        return Err(Error::bad("模型白名单无效"));
    }
    for k in ["compact_mode", "image_tool"] {
        if !matches!(text(&v[k]), "" | "auto" | "disabled" | "enabled") {
            return Err(Error::bad("请检查压缩和生图策略"));
        }
    }
    for key in ["reset_5h", "reset_7d", "pause_5h", "pause_7d"] {
        if let Some(value) = v.get(key)
            && !(value.is_null() && key.starts_with("pause_"))
            && value.as_f64().is_none_or(|n| !(0.01..=1.).contains(&n))
        {
            return Err(Error::bad("账号阈值应介于 1% 到 100%"));
        }
    }
    if [
        "flatten_namespaces",
        "cli_only",
        "passthrough",
        "auto_reset",
    ]
    .into_iter()
    .any(|k| v.get(k).is_some_and(|f| !f.is_boolean()))
        || (!v["plan_override"].is_null()
            && v["plan_override"]
                .as_str()
                .is_none_or(|s| s.chars().count() > 64))
    {
        return Err(Error::bad("账号策略无效"));
    }
    if !matches!(text(&v["ws_mode"]), "" | "off" | "ctx_pool" | "passthrough") {
        return Err(Error::bad("上游 WebSocket 模式无效"));
    }
    if !matches!(text(&v["fingerprint_mode"]), "" | "canonical") {
        return Err(Error::bad("当前版本不支持自定义客户端标识"));
    }
    let h = channels::headers(&v["header_overrides"])?;
    if h.as_object().unwrap().keys().any(|k| {
        k.eq_ignore_ascii_case("chatgpt-account-id")
            || k.eq_ignore_ascii_case("session_id")
            || k.eq_ignore_ascii_case("cookie")
            || k.to_ascii_lowercase().starts_with("sec-websocket-")
    }) {
        return Err(Error::bad("不允许覆盖账号身份"));
    }
    out["header_overrides"] = h;
    Ok(out)
}

pub(crate) fn visible(meta: &Value) -> Vec<String> {
    let policy = &meta["gpt_settings"];
    if meta["parent_account_id"].is_i64() {
        return policy["model_whitelist"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| s.as_str().map(str::to_owned))
            .collect();
    }
    let mut set = std::collections::BTreeSet::new();
    for v in meta["pool_gpt_manifest"]["models"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let name = first(&[&v["id"], &v["slug"], v]);
        if channels::valid_model(&name) {
            set.insert(name);
        }
    }
    if set.is_empty() {
        set.extend(models())
    }
    if let Some(mapped) = policy["model_mapping"].as_object() {
        set.extend(mapped.keys().cloned());
    }
    if let Some(allowed) = policy["model_whitelist"]
        .as_array()
        .filter(|a| !a.is_empty())
    {
        let allowed: HashSet<_> = allowed.iter().filter_map(Value::as_str).collect();
        set.retain(|v| allowed.contains(v.as_str()));
    }
    set.into_iter().collect()
}
// Credentials and updated_at change on a normal token refresh. The authorization
// revision, owner, transport, policy and requested model remain stable.
pub(crate) fn probe_snapshot(c: &Connection, id: i64, model: Option<&str>) -> Result<Value> {
    Ok(probe_state(c, id, model)?.0)
}

// Return the current model list separately for the extension's account
// lookup. Only visibility of the probed model belongs in the comparison.
pub(crate) fn probe_state(c: &Connection, id: i64, model: Option<&str>) -> Result<(Value, Value)> {
    let mut state = one(
        c,
        "SELECT a.identity,a.status,a.group_ids,a.meta,
        a.temp_until,a.upstream_until,a.account_expires_at,a.auto_pause_on_expired,
        owner.id owner_id,owner.identity owner_identity,owner.status owner_status,
        owner.temp_until owner_temp_until,owner.account_expires_at owner_expires,
        owner.auto_pause_on_expired owner_auto_pause,
        json_extract(owner.secret,'$.authorization_revision') authorization_revision,
        owner.proxy_id,p.url proxy,json_extract(owner.meta,'$.admin_paused') owner_paused
        FROM accounts a
        JOIN accounts owner ON owner.id=coalesce(json_extract(a.meta,'$.parent_account_id'),a.id)
            AND owner.channel=a.channel
        LEFT JOIN pool_proxies p ON p.id=owner.proxy_id AND p.enabled=1
        WHERE a.id=? AND a.channel='gpt'",
        [id],
    )?;
    if state.is_null() {
        return Err(Error::conflict("GPT 账号已变化，请重新读取"));
    }
    let mut channel = channels::gpt_definition(c)?;
    let models = channel["models"].take();
    state["channel"] = channel;
    let meta = decode(&state["meta"].take(), json!({}));
    if let Some(model) = model {
        state["visible"] = json!(
            api_fields::has(&decode(&models, json!([])), model)
                && visible(&meta).iter().any(|id| id == model)
        );
    } else {
        state["manifest"] = meta["pool_gpt_manifest"].clone();
    }
    for key in [
        "gpt_settings",
        "quota_dimension",
        "model_routes",
        "admin_paused",
    ] {
        state[key] = meta[key].clone();
    }
    Ok((state, models))
}

pub(super) fn rebuild(c: &Connection) -> Result<()> {
    let mut all = std::collections::BTreeSet::new();
    for row in rows(
        c,
        "SELECT meta FROM accounts WHERE channel='gpt' AND ((? AND (token IS NOT NULL OR json_extract(secret,'$.access_token') IS NOT NULL)) OR json_extract(secret,'$.native') IS NOT NULL OR json_extract(meta,'$.parent_account_id') IS NOT NULL)",
        [edition::current().legacy_accounts],
    )? {
        all.extend(visible(&decode(&row["meta"], json!({}))));
    }
    c.execute(
        "UPDATE channels SET models=?,updated_at=? WHERE name='gpt' AND type='gpt'",
        params![json!(all).to_string(), now()],
    )?;
    Ok(())
}

pub(super) fn catalog(c: &Connection, id: i64) -> Result<Value> {
    let row = account(c, id)?;
    let meta = decode(&row["meta"], json!({}));
    let latest = &meta["pool_gpt_manifest"];
    let list = visible(&meta)
        .iter()
        .map(|m| json!({"id":m,"name":m,"description":"","test_status":"untested"}))
        .collect::<Vec<_>>();
    Ok(
        json!({"models":list,"allow_custom":false,"checked_at":latest["checked_at"],"ok":true,"source":if latest.is_object(){"upstream"}else{"configured"}}),
    )
}

// Index only numeric parent links. Guard the legacy JSON before accessing
// it and compare decimal text on both backends, including IDs above 2^53.
pub(super) const SHADOW_PARENT: &str =
    "CAST(json_extract(CASE WHEN json_valid(meta) THEN meta END,'$.parent_account_id') AS TEXT)";
pub(super) const SHADOW_SCOPE: &str = "channel='gpt' AND json_type(CASE WHEN json_valid(meta) THEN meta END,'$.parent_account_id')='integer'";
const SHADOW_MODEL: &str =
    "EXISTS(SELECT 1 FROM json_each(accounts.meta,'$.gpt_settings.model_whitelist') WHERE value=?)";

pub(crate) fn shadow_index() -> String {
    format!(
        "CREATE INDEX IF NOT EXISTS ix_gpt_parent ON accounts(({SHADOW_PARENT})) WHERE {SHADOW_SCOPE};"
    )
}

// Use one row per parent. Paused shadows still reserve their models, just
// as they do for live requests. Keep separate arrays for legacy parents
// with more than one shadow, so the delimiter cannot split a model name.
pub(super) fn delegation_sql(scope: &str) -> String {
    format!(
        "SELECT {SHADOW_PARENT} AS parent_id,
            '[' || group_concat(json_extract(meta,'$.gpt_settings.model_whitelist'),',') || ']' AS model_lists
         FROM accounts WHERE {SHADOW_SCOPE} AND {scope}
           AND json_type(meta,'$.gpt_settings.model_whitelist')='array'
         GROUP BY 1"
    )
}

pub(super) fn delegated_names(lists: &Value) -> HashSet<String> {
    decode(lists, Value::Null)
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_array)
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

pub(super) fn delegated_models(
    c: &Connection,
    parents: &[i64],
) -> Result<HashMap<i64, HashSet<String>>> {
    let mut models = HashMap::new();
    if parents.is_empty() {
        return Ok(models);
    }
    let sql = delegation_sql(&format!(
        "{SHADOW_PARENT} IN (SELECT CAST(value AS TEXT) FROM json_each(?))"
    ));
    let mut stmt = c.prepare_cached(&sql)?;
    let mut rows = stmt.query([json!(parents).to_string()])?;
    while let Some(row) = rows.next_row()? {
        if let Ok(id) = row.get::<String>(0)?.parse() {
            models.insert(id, delegated_names(&Value::String(row.get(1)?)));
        }
    }
    Ok(models)
}

pub(crate) fn assigned_parents(c: &Connection, model: &str) -> Result<HashSet<i64>> {
    let sql = format!(
        "SELECT {SHADOW_PARENT} parent FROM accounts WHERE {SHADOW_SCOPE} AND {SHADOW_MODEL}"
    );
    Ok(rows(c, &sql, [model])?
        .into_iter()
        .filter_map(|row| text(&row["parent"]).parse().ok())
        .collect())
}

pub(crate) fn delegated(c: &Connection, id: i64, model: &str) -> Result<bool> {
    let sql = format!(
        "SELECT EXISTS(SELECT 1 FROM accounts WHERE {SHADOW_SCOPE} AND {SHADOW_PARENT}=CAST(? AS TEXT) AND {SHADOW_MODEL})"
    );
    Ok(scalar(c, &sql, params![id, model])? != 0)
}

pub(super) fn shadow(app: &App, c: &Connection, id: i64, cx: &Call) -> Result<Value> {
    let parent = account(c, id)?;
    if unpack(app, &parent).is_err() {
        return Err(Error::bad("请选择原生主账号"));
    }
    if scalar(
        c,
        &format!(
            "SELECT count(*) FROM accounts WHERE {SHADOW_SCOPE} AND {SHADOW_PARENT}=CAST(? AS TEXT)"
        ),
        [id],
    )? > 0
    {
        return Err(Error::conflict("该账号已有 Spark 影子账号"));
    }
    let allowed = &cx.body["models"];
    let settings = policy(&json!({"model_whitelist":allowed}))?;
    if allowed
        .as_array()
        .is_none_or(|a| a.is_empty() || a.len() > 100)
    {
        return Err(Error::bad("请选择 1 到 100 个模型"));
    }
    let name = text(&cx.body["name"]).trim();
    let label = if name.is_empty() {
        format!("{} (Spark)", text(&parent["identity"]))
    } else {
        name.to_owned()
    };
    let meta = json!({"parent_account_id":id,"quota_dimension":"spark","gpt_settings":settings});
    c.execute("INSERT INTO accounts(channel,identity,name,account_type,secret,meta,status,priority,concurrency,group_ids,proxy_id,created_at,updated_at)
       SELECT 'gpt',?,?,'oauth','{}',?,'active',priority,concurrency,group_ids,proxy_id,?4,?4 FROM accounts WHERE id=?5",
       params![format!("spark-shadow:{id}"),label.chars().take(100).collect::<String>(),meta.to_string(),now(),id])?;
    let aid = c.last_insert_rowid();
    rebuild(c)?;
    let mut result = list(app, c, cx, Some(aid))?;
    result["ok"] = json!(true);
    Ok(result)
}

pub(crate) async fn pat(app: &App, b: &Value) -> Result<Value> {
    let token = required(b, "token")?.to_owned();
    if !token.starts_with("at-")
        || token.len() < 4
        || token.len() > 10000
        || !token.bytes().all(|x| x.is_ascii_graphic())
    {
        return Err(Error::bad("请提供完整的 PAT"));
    }
    let pid = selected_proxy(b)?;
    let p = app.db.run(move |c| proxy(c, pid)).await?;
    let url = endpoint(&opt(
        "GPT_PAT_URL",
        "https://auth.openai.com/api/accounts/v1/user-auth-credential/whoami",
    ))?;
    let res = proxies::client(app, &p)?
        .get(url)
        .bearer_auth(&token)
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|_| Error::upstream("账号身份验证失败"))?;
    if !res.status().is_success() {
        return Err(Error::bad("未能验证账号身份"));
    }
    let who: Value = serde_json::from_slice(&outbound::read_response(res).await?)
        .map_err(|_| Error::upstream("账号身份响应无效"))?;
    let mut data = json!({"auth_mode":"personal_access_token"});
    for (key, name) in [
        ("email", "email"),
        ("chatgpt_account_id", "account_id"),
        ("chatgpt_user_id", "user_id"),
        ("chatgpt_plan_type", "plan_type"),
    ] {
        let field = required(&who, key)?;
        if field.contains(&token) || field.len() > 254 {
            return Err(Error::bad("账号身份字段无效"));
        }
        data[name] = json!(field);
    }
    if b["confirmed"] != true {
        return Ok(json!({"identity":data}));
    }
    data["access_token"] = json!(token);
    let setup = b["setup_models"] == true;
    let worker = app.clone();
    app.db.run(move |c|write(c,|tx|{
        if proxy(tx,pid)?!=p{return Err(Error::conflict("代理已变化，请重试"))}
        let (id,action)=save(&worker,tx,&data,None,false)?;
        if action=="imported"{
            tx.execute("UPDATE accounts SET proxy_id=?,status=? WHERE id=?",params![pid,if setup {"unchecked"} else {"active"},id])?;
            rebuild(tx)?;
        }
        let mut item=json!({"account_id":id,"index":1,"action":action});
        api_fields::preserve_large_ids(&mut item,&["account_id"]);
        Ok(json!({"items":[item],"total":1,"imported":i64::from(action=="imported"),"skipped":i64::from(action=="skipped"),"failed":0,"updated":0}))
    })).await
}
