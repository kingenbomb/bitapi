use crate::storage::Connection;
use crate::{App, Call, Config, Error, Result, db::*, int, now, required, text};
use axum::{
    Json,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use hmac::{Hmac, Mac};
use rand::{RngCore, rngs::OsRng};
use rusqlite::params;
use serde_json::{Value, json};
use sha2::Sha256;
use std::{fs::OpenOptions, io::Write};
use subtle::ConstantTimeEq;

mod activity;

pub fn random(n: usize) -> String {
    let mut bytes = vec![0u8; n];
    OsRng.fill_bytes(&mut bytes);
    B64.encode(bytes)
}
pub fn random_hex<const N: usize>() -> String {
    let mut bytes = [0u8; N];
    OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}
pub fn equal(a: &str, b: &str) -> bool {
    !a.is_empty() && bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}

pub fn secrets(config: &mut Config, fresh: bool) -> anyhow::Result<()> {
    let mut name = config.path.as_os_str().to_owned();
    name.push(".secrets.json");
    let path = std::path::PathBuf::from(name);
    let mut missing = vec![];
    for (key, default, v) in [
        ("BITAPI_JWT_SECRET", "change-me-bitapi-jwt", &mut config.jwt),
        ("BITAPI_API_KEY", "sk-bitapi", &mut config.api_key),
        ("BITAPI_ADMIN_KEY", "adm-bitapi", &mut config.admin_key),
    ] {
        if v.trim().is_empty() || v == default || v.contains("换成") {
            missing.push((key, v))
        }
    }
    if missing.is_empty() {
        return Ok(());
    }
    if fresh && !path.exists() {
        let mut doc = json!({});
        for (k, _) in &missing {
            doc[*k] = json!(random(36));
        }
        let mut opts = OpenOptions::new();
        opts.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&path)?;
        file.write_all(&serde_json::to_vec(&doc)?)?;
        file.sync_all()?;
    }
    let saved: Value = serde_json::from_slice(
        &std::fs::read(path)
            .map_err(|_| anyhow::anyhow!("请恢复原库的 .secrets.json 或设置完整的环境密钥"))?,
    )?;
    for (k, out) in missing {
        let value = text(&saved[k]);
        anyhow::ensure!(value.len() >= 32, "缺少 {k}，请恢复原有密钥");
        *out = value.to_owned();
    }
    Ok(())
}
pub fn pending(c: &Connection) -> Result<bool> {
    Ok(scalar(c, "SELECT EXISTS(SELECT 1 FROM users)", [])? == 0
        && setting(c, "setup_completed", json!(false))? != true)
}
fn derive(password: &str, salt: &[u8], rounds: u32) -> [u8; 32] {
    let mut dk = [0; 32];
    pbkdf2::pbkdf2_hmac::<Sha256>(password.as_bytes(), salt, rounds, &mut dk);
    dk
}
pub fn hash(password: &str) -> String {
    let mut salt = [0u8; 16];
    OsRng.fill_bytes(&mut salt);
    format!(
        "pbkdf2$sha256$200000\x24{}\x24{}",
        hex::encode(salt),
        hex::encode(derive(password, &salt, 200000))
    )
}
pub fn verify(password: &str, stored: &str) -> bool {
    let parts: Vec<_> = stored.split('$').collect();
    let ["pbkdf2", "sha256", n, s, dk] = parts.as_slice() else {
        return false;
    };
    let (Ok(n @ 1..=2_000_000), Ok(salt), Ok(expected)) =
        (n.parse::<u32>(), hex::decode(s), hex::decode(dk))
    else {
        return false;
    };
    bool::from(derive(password, &salt, n).as_slice().ct_eq(&expected))
}
pub fn setup(c: &Connection, email: &str, password: &str) -> Result<Value> {
    let mail = email.trim().to_lowercase();
    let (local, domain) = mail
        .split_once('@')
        .ok_or_else(|| Error::bad("管理员邮箱格式不正确"))?;
    if local.is_empty()
        || mail.len() > 254
        || mail.chars().any(char::is_whitespace)
        || !domain.contains('.')
        || domain.contains('@')
    {
        return Err(Error::bad("管理员邮箱格式不正确"));
    }
    if !password.is_empty()
        && (!(8..=128).contains(&password.chars().count()) || password.trim().is_empty())
    {
        return Err(Error::bad("管理员密码须为 8 至 128 位，不能全为空格"));
    }
    let generated = password.is_empty().then(|| random(18));
    let digest = hash(generated.as_deref().unwrap_or(password));
    write(c, |tx| {
        if !pending(tx)? {
            return Err(Error::conflict("初始化已完成"));
        }
        let gid = scalar(
            tx,
            "SELECT coalesce(min(id),0) FROM groups WHERE status='active' AND key_access='public'",
            [],
        )?;
        tx.execute("INSERT INTO users(email,password_hash,role,group_id,aff_code,created_at) VALUES(?,?,'admin',?,?,?)",
        params![mail,digest,(gid!=0).then_some(gid),random_hex::<4>().to_uppercase(),now()])?;
        event(tx, tx.last_insert_rowid(), "初始化管理员", "")?;
        put_setting(tx, "setup_completed", &json!(true))?;
        Ok(json!({"email":mail,"generated_password":generated}))
    })
}
pub(crate) fn sign(key: &str, msg: &str) -> [u8; 32] {
    let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes()).expect("HMAC");
    mac.update(msg.as_bytes());
    mac.finalize().into_bytes().into()
}
fn encode(app: &App, claims: Value) -> String {
    let data = format!(
        "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.{}",
        B64.encode(claims.to_string())
    );
    format!("{data}.{}", B64.encode(sign(&app.cfg.jwt, &data)))
}
fn decode_token(app: &App, token: &str) -> Option<Value> {
    let (data, sig) = token.rsplit_once('.')?;
    if !equal(&B64.encode(sign(&app.cfg.jwt, data)), sig) {
        return None;
    }
    let (header, body) = data.split_once('.')?;
    let head: Value = serde_json::from_slice(&B64.decode(header).ok()?).ok()?;
    let claims: Value = serde_json::from_slice(&B64.decode(body).ok()?).ok()?;
    if head["alg"] != "HS256" || int(&claims["exp"]) <= now() || int(&claims["iat"]) > now() {
        return None;
    }
    Some(claims)
}
fn active_user_for(c: &Connection, payload: &Value) -> Result<(i64, Value)> {
    let uid = text(&payload["sub"])
        .parse::<i64>()
        .map_err(|_| Error::unauthorized())?;
    let user = one(
        c,
        "SELECT * FROM users WHERE id=? AND status='active'",
        [uid],
    )?;
    if user.is_null() || int(&payload["iat"]) < int(&user["password_changed_at"]) {
        return Err(Error::unauthorized());
    }
    Ok((uid, user))
}
fn user_for(c: &Connection, payload: &Value) -> Result<Value> {
    let (uid, user) = active_user_for(c, payload)?;
    let sid = payload
        .get("sid")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(Error::unauthorized)?;
    let active: i64 = c
        .query_optional(
            "SELECT coalesce(last_active_at,issued_at) FROM personal_sessions
             WHERE sid=? AND user_id=? AND expires_at=? AND revoked_at IS NULL",
            params![sid, uid, int(&payload["exp"])],
            |r| r.get(0),
        )?
        .ok_or_else(Error::unauthorized)?;
    let at = now();
    if active <= at - 60 {
        // Activity is approximate. A read-only database must still permit
        // authentication, and concurrent reads must not overwrite a newer touch.
        let _ = c.execute(
            "UPDATE personal_sessions SET last_active_at=?
             WHERE sid=? AND user_id=? AND revoked_at IS NULL AND coalesce(last_active_at,issued_at)<=?",
            params![at, sid, uid, at - 60],
        );
    }
    Ok(user)
}
#[cfg(test)]
#[test]
fn login_ticket_is_not_a_session_and_revocation_takes_effect() -> Result<()> {
    let c = Connection::open_in_memory()?;
    c.execute_batch(include_str!("schema.sql"))?;
    c.execute("INSERT INTO users(email,password_hash,aff_code) VALUES('auth@example.org','fixture','test')", [])?;
    let mut claims = json!({"sub":"1","scope":"totp","iat":now(),"exp":now()+300});
    assert_eq!(active_user_for(&c, &claims)?.0, 1);
    claims.as_object_mut().unwrap().remove("scope");
    assert!(user_for(&c, &claims).is_err());
    claims["sid"] = json!("");
    assert!(user_for(&c, &claims).is_err());
    c.execute("INSERT INTO personal_sessions(sid,user_id,device,issued_at,expires_at) VALUES('current',1,'test',?,?)",
        params![int(&claims["iat"]), int(&claims["exp"])])?;
    claims["sid"] = json!("current");
    assert_eq!(user_for(&c, &claims)?["id"], 1);
    c.execute(
        "UPDATE personal_sessions SET revoked_at=? WHERE sid='current'",
        [now()],
    )?;
    assert!(user_for(&c, &claims).is_err());
    Ok(())
}
fn same_origin(cx: &Call) -> bool {
    let origin = cx.header("origin");
    origin.is_empty()
        || url::Url::parse(origin).is_ok_and(|url| {
            matches!(url.scheme(), "https" | "http")
                && url[url::Position::BeforeHost..url::Position::AfterPort]
                    .eq_ignore_ascii_case(cx.header("host"))
        })
}
fn session_token(cx: &Call) -> &str {
    if cx.header("authorization").is_empty() {
        cx.cookie("bitapi_session")
    } else {
        cx.bearer()
    }
}
pub(crate) fn authorize(app: &App, c: &Connection, cx: &Call) -> Result<Value> {
    let cookie = cx.header("authorization").is_empty();
    let token = session_token(cx);
    let payload = decode_token(app, token).filter(|v| v.get("scope").is_none());
    if !matches!(cx.method.as_str(), "GET" | "HEAD" | "OPTIONS") {
        if !same_origin(cx) {
            return Err(Error::forbidden("cross-origin request denied"));
        }
        if cookie && payload.is_some() {
            let csrf = cx.header("x-csrf-token");
            if !equal(csrf, cx.cookie("bitapi_csrf"))
                || !equal(csrf, &hex::encode(sign(&app.cfg.jwt, token)))
            {
                return Err(Error::forbidden("CSRF token required"));
            }
        }
    }
    if cx.path.starts_with("/admin/") && !app.pending() {
        let raw = cx.header("x-bitapi-admin-key").trim();
        let key = if raw.is_empty() {
            cx.bearer()
        } else {
            raw.strip_prefix("Bearer ").unwrap_or(raw)
        };
        if equal(key, &app.cfg.admin_key) {
            return Ok(json!({"id":0,"role":"admin","service":true}));
        }
    }
    let cookie_logout = cookie
        && cx.method == "POST"
        && cx.path == "/api/logout"
        && (!token.is_empty() || !cx.cookie("bitapi_csrf").is_empty());
    if crate::edition::login_path(&cx.path) || cookie_logout {
        // A stale cookie must not block re-login or its own removal. Binding still
        // requires a verified user, and storage errors must reach the caller.
        let Some(payload) = payload else {
            return Ok(Value::Null);
        };
        return match user_for(c, &payload) {
            Err(error) if cookie && error.0 == StatusCode::UNAUTHORIZED => Ok(Value::Null),
            result => result,
        };
    }
    if matches!(
        cx.path.as_str(),
        "/api/status"
            | "/api/login"
            | "/api/login/totp"
            | "/api/setup"
            | "/api/setup/status"
            | "/api/registration-policy"
            | "/api/register"
            | "/api/register/code"
            | "/api/register/sms-code"
            | "/api/terms"
            | "/api/site"
            | "/api/password/forgot"
            | "/api/password/reset"
    ) {
        return Ok(Value::Null);
    }
    let public = matches!(
        cx.path.as_str(),
        "/pricing-seed.json" | "/api/models" | "/api/models/estimate" | "/api/site/ranking"
    );
    if public && payload.is_none() && cookie {
        return Ok(Value::Null);
    }
    let user = user_for(c, &payload.ok_or_else(Error::unauthorized)?)?;
    if (cx.path.starts_with("/api/admin/") || cx.path.starts_with("/admin/"))
        && user["role"] != "admin"
    {
        return Err(Error::forbidden("admin only"));
    }
    Ok(user)
}

pub(crate) fn verify_totp(secret: &str, code: &str, last: i64) -> Result<i64> {
    let raw = data_encoding::BASE32_NOPAD
        .decode(secret.as_bytes())
        .map_err(|_| Error::bad("无效的 TOTP 配置"))?;
    let center = now() / 30;
    for step in center - 1..=center + 1 {
        if step <= last {
            continue;
        }
        let mut mac = Hmac::<sha1::Sha1>::new_from_slice(&raw).map_err(|_| Error::internal())?;
        mac.update(&step.to_be_bytes());
        let sum = mac.finalize().into_bytes();
        let i = (sum[19] & 15) as usize;
        let num = u32::from_be_bytes(sum[i..i + 4].try_into().unwrap()) & 0x7fff_ffff;
        if equal(&format!("{:06}", num % 1_000_000), code.trim()) {
            return Ok(step);
        }
    }
    Err(Error::unauthorized())
}
const BROWSERS: &[(&str, &str)] = &[
    ("Edg/", "Edge"),
    ("EdgA/", "Edge"),
    ("EdgiOS/", "Edge"),
    ("OPR/", "Opera"),
    ("Firefox/", "Firefox"),
    ("FxiOS/", "Firefox"),
    ("Chrome/", "Chrome"),
    ("CriOS/", "Chrome"),
    ("Safari/", "Safari"),
];
const PLATFORMS: &[(&str, &str)] = &[
    ("Android", "Android"),
    ("iPhone", "iOS"),
    ("iPad", "iPadOS"),
    ("Windows", "Windows"),
    ("Macintosh", "macOS"),
    ("CrOS", "ChromeOS"),
    ("Linux", "Linux"),
];
fn device_name(agent: &str) -> String {
    let browser = BROWSERS
        .iter()
        .find(|(key, _)| agent.contains(key))
        .map_or("客户端", |(_, name)| *name);
    let platform = PLATFORMS.iter().find(|(key, _)| agent.contains(key));
    match platform {
        Some((_, os)) => format!("{browser} · {os}"),
        None => browser.to_owned(),
    }
}
pub(crate) fn issue(
    app: &App,
    c: &Connection,
    cx: &Call,
    u: &Value,
    step: Option<i64>,
) -> Result<Value> {
    let sid = random_hex::<16>();
    let at = now();
    let expires = at + app.cfg.ttl;
    let uid = int(&u["id"]);
    let device = device_name(cx.header("user-agent"));
    let method = match cx.path.as_str() {
        "/api/login" => Some("密码"),
        "/api/login/totp" => Some("双因素认证"),
        "/api/register" => Some("注册"),
        path if crate::edition::login_path(path) => Some("第三方登录"),
        _ => None,
    };
    write(c, |tx| {
        let fresh = one(
            tx,
            "SELECT * FROM users WHERE id=? AND status='active'",
            [uid],
        )?;
        if fresh["password_hash"] != u["password_hash"] || fresh["totp_secret"] != u["totp_secret"]
        {
            return Err(Error::unauthorized());
        }
        if let Some(n) = step
            && tx.execute(
                "UPDATE users SET totp_last_step=? WHERE id=? AND coalesce(totp_last_step,0)<?",
                params![n, uid, n],
            )? != 1
        {
            return Err(Error::unauthorized());
        }
        tx.execute(
            "INSERT INTO personal_sessions(sid,user_id,device,issued_at,expires_at,login_network,login_method,last_active_at)
             VALUES(?,?,?,?,?,?,?,?)",
            params![sid,uid,device,at,expires,cx.ip.to_string(),method,at],
        )?;
        event(tx, uid, "登录", &device)
    })?;
    let token = encode(
        app,
        json!({"sub":uid.to_string(),"role":u["role"],"iat":at,"exp":expires,"sid":sid}),
    );
    Ok(json!({"ok":true,"token":token,"role":u["role"]}))
}
fn login(app: &App, c: &Connection, cx: &Call) -> Result<Value> {
    let b = &cx.body;
    let second = cx.path.ends_with("/totp");
    let mail = text(&b["email"]).to_lowercase();
    let ip = format!("login:{}", cx.ip);
    let ticket = if second {
        Some(
            decode_token(app, required(b, "ticket")?)
                .filter(|v| v["scope"] == "totp")
                .ok_or_else(Error::unauthorized)?,
        )
    } else {
        None
    };
    let account = if let Some(p) = &ticket {
        format!("totp:{}", p["sub"])
    } else {
        format!("account:{}", mail.trim())
    };
    let at = now();
    {
        let mut limits = app.throttle.lock().map_err(|_| Error::internal())?;
        for (k, max) in [(&ip, 20), (&account, 8)] {
            let log = limits.entry(k.clone()).or_default();
            log.retain(|v| v + 600 > at);
            if log.len() >= max {
                if app.alerts.target.is_some() {
                    let scope = if second { "totp" } else { "login" };
                    app.alert(
                        "auth.throttled",
                        &crate::privacy::digest(k),
                        "登录触发限速",
                        "请核对登录记录",
                        json!({"scope":scope,"retry_after":(log[0]+600-at).max(1)}),
                    );
                }
                return Err(Error::limited());
            }
            log.push(at);
        }
    }
    let (user, step) = if let Some(ticket) = ticket {
        let (_, u) = active_user_for(c, &ticket)?;
        let step = verify_totp(
            required(&u, "totp_secret")?,
            required(b, "code")?,
            int(&u["totp_last_step"]),
        )?;
        (u, Some(step))
    } else {
        let u = one(c, "SELECT * FROM users WHERE email=?", [mail.trim()])?;
        if !verify(text(&b["password"]), text(&u["password_hash"])) || u["status"] != "active" {
            return Err(Error::new(
                axum::http::StatusCode::UNAUTHORIZED,
                "邮箱或密码不正确".into(),
            ));
        }
        (u, None)
    };
    {
        let mut limits = app.throttle.lock().map_err(|_| Error::internal())?;
        limits.remove(&account);
        if let Some(hits) = limits.get_mut(&ip)
            && let Some(i) = hits.iter().position(|v| *v == at)
        {
            hits.remove(i);
        }
    }
    complete(app, c, cx, &user, step, second)
}
pub fn complete(
    app: &App,
    c: &Connection,
    cx: &Call,
    user: &Value,
    step: Option<i64>,
    second: bool,
) -> Result<Value> {
    let at = now();
    if !text(&user["totp_secret"]).is_empty() && !second {
        let ticket = encode(
            app,
            json!({"sub":user["id"].to_string(),"role":user["role"],"scope":"totp","iat":at,"exp":at+300}),
        );
        return Ok(json!({"ok":false,"needs_totp":true,"ticket":ticket}));
    }
    let session = issue(app, c, cx, user, step)?;
    let uid = int(&user["id"]);
    let db = app.db.clone();
    tokio::spawn(async move {
        if db
            .run(move |c| crate::mail::notify_login(c, uid))
            .await
            .is_err()
        {
            eprintln!("Login mail failed for user {uid}");
        }
    });
    Ok(session)
}
fn session_id(app: &App, cx: &Call) -> Result<String> {
    let claims = decode_token(app, session_token(cx)).ok_or_else(Error::unauthorized)?;
    claims["sid"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(Error::unauthorized)
}
fn sessions(app: &App, c: &Connection, cx: &Call, u: &Value) -> Result<Value> {
    let sid = session_id(app, cx)?;
    let at = now();
    let mut sessions = rows(
        c,
        "SELECT sid,device,login_network AS ip,login_method,last_active_at,issued_at,expires_at
         FROM personal_sessions WHERE user_id=? AND revoked_at IS NULL AND expires_at>? AND issued_at>=?
         ORDER BY CASE WHEN sid=? THEN 0 ELSE 1 END,coalesce(last_active_at,issued_at) DESC,sid",
        params![int(&u["id"]), at, int(&u["password_changed_at"]), sid],
    )?;
    if sessions.first().is_none_or(|s| s["sid"] != sid) {
        return Err(Error::unauthorized());
    }
    for s in &mut sessions {
        let current = s["sid"] == sid;
        s["current"] = json!(current);
        if current {
            s["last_active_at"] = json!(at);
        }
    }
    Ok(json!({"sessions":sessions}))
}
fn revoke_session(app: &App, c: &Connection, cx: &Call, u: &Value, target: &str) -> Result<Value> {
    let sid = session_id(app, cx)?;
    if target == sid {
        return Err(Error::bad("请通过退出登录结束当前会话"));
    }
    let uid = int(&u["id"]);
    write(c, |tx| {
        let at = now();
        if scalar(
            tx,
            "SELECT COUNT(*) FROM personal_sessions WHERE sid=? AND user_id=? AND revoked_at IS NULL AND expires_at>?",
            params![sid, uid, at],
        )? == 0
        {
            return Err(Error::unauthorized());
        }
        let count = tx.execute(
            "UPDATE personal_sessions SET revoked_at=?
             WHERE user_id=? AND revoked_at IS NULL AND expires_at>? AND issued_at>=?
               AND sid<>? AND (?='others' OR sid=?)",
            params![
                at,
                uid,
                at,
                int(&u["password_changed_at"]),
                sid,
                target,
                target
            ],
        )?;
        if count == 0 && target != "others" {
            return Err(Error::missing());
        }
        if count > 0 {
            let action = if target == "others" {
                "退出其他会话"
            } else {
                "退出设备"
            };
            event(tx, uid, action, "")?;
        }
        Ok(json!({"ok":true,"revoked":count}))
    })
}
pub(crate) fn handle(app: &App, c: &Connection, cx: &Call, u: &Value) -> Result<Value> {
    let b = &cx.body;
    let uid = int(&u["id"]);
    match (cx.method.as_str(), cx.path.as_str()) {
        ("GET", "/api/setup/status") => Ok(json!({"needs_setup":app.pending()})),
        ("POST", "/api/setup") => {
            let mut code = app.setup.lock().map_err(|_| Error::internal())?;
            let expected = code
                .as_deref()
                .ok_or_else(|| Error::conflict("初始化已完成"))?;
            if !equal(expected, required(b, "setup_code")?) {
                return Err(Error::forbidden("安装码不正确"));
            }
            let result = setup(
                c,
                b["email"].as_str().unwrap_or("admin@example.com"),
                text(&b["password"]),
            )?;
            *code = None;
            Ok(result)
        }
        ("POST", "/api/login" | "/api/login/totp") => login(app, c, cx),
        ("POST", "/api/2fa/setup") => {
            let mut bytes = [0u8; 20];
            OsRng.fill_bytes(&mut bytes);
            let secret = data_encoding::BASE32_NOPAD.encode(&bytes);
            if c.execute(
                "UPDATE users SET totp_pending=? WHERE id=? AND coalesce(totp_secret,'')=''",
                params![secret, uid],
            )? != 1
            {
                return Err(Error::conflict("已开启二次验证，请先关闭再重新绑定"));
            }
            let issuer = crate::site::published(c)?["name"].clone();
            let escape = |s: &str| {
                url::form_urlencoded::byte_serialize(s.as_bytes())
                    .collect::<String>()
                    .replace('+', "%20")
            };
            let label = escape(text(&issuer));
            let account = escape(text(&u["email"]));
            let uri = format!(
                "otpauth://totp/{label}:{account}?secret={secret}&issuer={label}&digits=6&period=30"
            );
            Ok(json!({"secret":secret,"otpauth_uri":uri,"issuer":issuer,"account":u["email"]}))
        }
        ("POST", "/api/2fa/enable" | "/api/2fa/disable") => {
            let enable = cx.path.ends_with("/enable");
            let field = if enable {
                "totp_pending"
            } else {
                "totp_secret"
            };
            let secret = required(u, field)?;
            if !enable && !verify(text(&b["password"]), text(&u["password_hash"])) {
                return Err(Error::forbidden("密码不正确"));
            }
            let step = verify_totp(
                secret,
                required(b, "code")?,
                if enable { 0 } else { int(&u["totp_last_step"]) },
            )?;
            write(c, |tx| {
                let n = if enable {
                    tx.execute("UPDATE users SET totp_secret=totp_pending,totp_pending=NULL,totp_last_step=? WHERE id=? AND totp_pending=? AND coalesce(totp_secret,'')=''",params![step,uid,secret])?
                } else {
                    tx.execute("UPDATE users SET totp_secret=NULL,totp_pending=NULL,totp_last_step=0 WHERE id=? AND totp_secret=? AND password_hash=? AND coalesce(totp_last_step,0)<?",params![uid,secret,text(&u["password_hash"]),step])?
                };
                if n != 1 {
                    return Err(Error::conflict("二次验证状态已改变，请刷新"));
                }
                event(
                    tx,
                    uid,
                    if enable {
                        "开启二次验证"
                    } else {
                        "关闭二次验证"
                    },
                    "",
                )?;
                Ok(json!({"ok":true}))
            })
        }
        ("GET", "/api/account/activity") => activity::list(c, cx, uid),
        ("GET", "/api/me/sessions") => sessions(app, c, cx, u),
        ("DELETE", path) => revoke_session(
            app,
            c,
            cx,
            u,
            path.strip_prefix("/api/me/sessions/")
                .ok_or_else(Error::missing)?,
        ),
        ("POST", "/api/logout") => {
            if !u.is_null()
                && let Some(p) = decode_token(app, session_token(cx))
            {
                write(c, |tx| {
                    if tx.execute(
                        "UPDATE personal_sessions SET revoked_at=? WHERE sid=? AND user_id=? AND revoked_at IS NULL",
                        params![now(), text(&p["sid"]), uid],
                    )? == 1 {
                        event(tx, uid, "退出登录", "")?;
                    }
                    Ok(())
                })?;
            }
            Ok(json!({"ok":true}))
        }
        ("PATCH", "/api/me") => {
            let name = b.get("display_name").unwrap_or(&u["display_name"]);
            let avatar = b.get("avatar").unwrap_or(&u["avatar"]);
            if text(name).chars().count() > 32
                || text(avatar).len() > 30000
                || (!text(avatar).is_empty()
                    && !["png", "webp", "jpeg", "gif"]
                        .iter()
                        .any(|s| text(avatar).starts_with(&format!("data:image/{s};base64,"))))
            {
                return Err(Error::bad("昵称或头像不合法"));
            }
            write(c, |tx| {
                if tx.execute(
                    "UPDATE users SET display_name=coalesce(?,display_name),avatar=coalesce(?,avatar)
                     WHERE id=? AND status='active'",
                    params![b.get("display_name").map(text), b.get("avatar").map(text), uid],
                )? != 1
                {
                    return Err(Error::unauthorized());
                }
                let mut saved = one(
                    tx,
                    "SELECT display_name,avatar FROM users WHERE id=?",
                    [uid],
                )?;
                if b.get("display_name").is_some() || b.get("avatar").is_some() {
                    event(tx, uid, "更新个人资料", "")?;
                }
                saved["ok"] = json!(true);
                Ok(saved)
            })
        }
        ("POST", "/api/me/password") => {
            let pw = text(&b["new_password"]);
            if !(8..=128).contains(&pw.chars().count())
                || !verify(text(&b["old_password"]), text(&u["password_hash"]))
            {
                return Err(Error::bad("原密码错误或新密码长度无效"));
            }
            let digest = hash(pw);
            write(c, |tx| {
                if tx.execute("UPDATE users SET password_hash=?,password_changed_at=? WHERE id=? AND password_hash=?",params![digest,now(),uid,text(&u["password_hash"])])?!=1{return Err(Error::conflict("密码已变更"))}
                tx.execute("UPDATE personal_sessions SET revoked_at=? WHERE user_id=? AND revoked_at IS NULL",params![now(),uid])?;
                tx.execute(
                    "UPDATE password_resets SET used_at=? WHERE user_id=? AND used_at=0",
                    params![now(), uid],
                )?;
                event(tx, uid, "修改密码", "")
            })?;
            Ok(json!({"ok":true}))
        }
        _ => Err(Error::missing()),
    }
}
pub(crate) fn no_store(body: impl IntoResponse) -> Response {
    let mut r = body.into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

pub fn response(app: &App, cx: &Call, mut out: Value) -> Result<Response> {
    let cookie = cx.header("x-bitapi-session") == "cookie"
        && (matches!(
            cx.path.as_str(),
            "/api/login" | "/api/login/totp" | "/api/register"
        ) || crate::edition::current()
            .login
            .is_some_and(|login| cx.path == login.finish()));
    let token = if cookie {
        out.as_object_mut().and_then(|x| x.remove("token"))
    } else {
        None
    };
    if token.is_some() {
        out["authenticated"] = json!(true);
    }
    let mut r = no_store(Json(out));
    if token.is_some()
        || matches!(
            (cx.method.as_str(), cx.path.as_str()),
            ("POST", "/api/logout" | "/api/me/close" | "/api/me/password")
        )
    {
        let value = token.as_ref().and_then(Value::as_str).unwrap_or("");
        let csrf = if value.is_empty() {
            String::new()
        } else {
            hex::encode(sign(&app.cfg.jwt, value))
        };
        let ttl = if token.is_none() { 0 } else { app.cfg.ttl };
        let secure = if app.cfg.secure { "; Secure" } else { "" };
        for (name, v, attr) in [
            ("bitapi_session", value, "; HttpOnly"),
            ("bitapi_csrf", csrf.as_str(), ""),
        ] {
            let h = format!("{name}={v}; Path=/; Max-Age={ttl}; SameSite=Lax{attr}{secure}");
            r.headers_mut().append(
                header::SET_COOKIE,
                h.parse().map_err(|_| Error::internal())?,
            );
        }
    }
    Ok(r)
}
