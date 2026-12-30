use crate::storage::Connection;
use crate::{db::*, *};
use base64::{Engine, engine::general_purpose::URL_SAFE};
use fernet::Fernet;

const SCENES: [&str; 4] = [
    "turnstile_login",
    "turnstile_register",
    "turnstile_send_code",
    "turnstile_forgot",
];
const SMS_FIELDS: [&str; 11] = [
    "sms_enabled",
    "sms_provider",
    "sms_minutes",
    "sms_access_id",
    "sms_secret",
    "sms_app_id",
    "sms_sign",
    "sms_template",
    "sms_url",
    "sms_include_minutes",
    "sms_text",
];
pub fn cipher(app: &App, name: &str) -> Fernet {
    Fernet::new(&URL_SAFE.encode(auth::sign(&app.cfg.jwt, &format!("verification:{name}"))))
        .unwrap()
}
pub fn decrypt(app: &App, config: &Value, name: &str) -> Option<String> {
    cipher(app, name)
        .decrypt(text(&config[name]))
        .ok()
        .and_then(|v| String::from_utf8(v).ok())
        .filter(|s| !s.is_empty())
}
fn defaults() -> Value {
    json!({"code_minutes":15,"code_cooldown":60,"code_attempts":5,"turnstile_login":false,"turnstile_register":false,
        "turnstile_send_code":false,"turnstile_forgot":false,"turnstile_site_key":"","turnstile_secret":"","sms_enabled":false,
        "sms_provider":"aliyun","sms_minutes":5,"sms_access_id":"","sms_secret":"","sms_app_id":"","sms_sign":"","sms_template":"",
        "sms_url":"","sms_include_minutes":false,"sms_text":"您的验证码是 {code}，{minutes} 分钟内有效。"})
}
pub fn policy(c: &Connection) -> Result<Value> {
    let mut v = defaults();
    if let Some(m) = setting(c, "verification_policy", json!({}))?.as_object() {
        v.as_object_mut().unwrap().extend(m.clone());
    }
    Ok(v)
}
pub fn admin(app: &App, c: &Connection, out: &mut Value) -> Result<()> {
    let stored = setting(c, "verification_policy", json!({}))?;
    let v = policy(c)?;
    for (k, default) in defaults().as_object().unwrap() {
        out["from_db"][k] = json!(stored.get(k).is_some());
        if k.ends_with("_secret") {
            out[format!("{k}_set")] = json!(decrypt(app, &v, k).is_some());
        } else {
            out[k] = v[k].clone();
            out["defaults"][k] = default.clone();
        }
    }
    out["sms_providers"] = sms::providers();
    Ok(())
}
pub fn accepts(k: &str) -> bool {
    SCENES.contains(&k)
        || SMS_FIELDS.contains(&k)
        || matches!(
            k,
            "code_minutes"
                | "code_cooldown"
                | "code_attempts"
                | "turnstile_secret"
                | "turnstile_site_key"
        )
}
pub fn merge(app: &App, c: &Connection, b: &Value) -> Result<Value> {
    let mut cfg = setting(c, "verification_policy", json!({}))?;
    let before = policy(c)?;
    for (k, value) in b.as_object().ok_or_else(|| Error::bad("无效的验证设置"))? {
        if !accepts(k) {
            continue;
        }
        let normalized = if let Some(s) = value.as_str() {
            json!(s.trim())
        } else {
            value.clone()
        };
        let v = &normalized;
        if text(v).chars().any(|x| x.is_control()) || text(v).len() > 2048 {
            return Err(Error::bad("验证配置含非法字符或过长"));
        }
        match k.as_str() {
            "code_minutes" if (1..=60).contains(&int(v)) => {}
            "code_cooldown" if (30..=600).contains(&int(v)) => {}
            "code_attempts" if (1..=10).contains(&int(v)) => {}
            "sms_minutes" if (1..=15).contains(&int(v)) => {}
            "sms_access_id" | "sms_sign" | "sms_template" | "sms_app_id"
                if v.is_string() && text(v).chars().count() <= 128 => {}
            "sms_text" if v.is_string() && text(v).chars().count() <= 500 => {}
            "sms_provider" if v.is_string() => {}
            "sms_url" if v.is_string() && text(v).len() <= 1024 => {}
            "turnstile_site_key" if v.is_string() && text(v).len() <= 255 => {}
            "turnstile_secret" | "sms_secret" if v.is_string() => {
                cfg[k] = if text(v).is_empty() {
                    json!("")
                } else {
                    json!(cipher(app, k).encrypt(text(v).as_bytes()))
                };
                continue;
            }
            field
                if (SCENES.contains(&field)
                    || matches!(field, "sms_enabled" | "sms_include_minutes"))
                    && v.is_boolean() => {}
            _ => return Err(Error::bad("验证码或人机验证配置无效")),
        }
        cfg[k] = normalized;
    }
    let mut current = defaults();
    current
        .as_object_mut()
        .unwrap()
        .extend(cfg.as_object().ok_or_else(Error::internal)?.clone());
    for (secret, identity) in [
        (
            "sms_secret",
            &["sms_provider", "sms_url", "sms_access_id"][..],
        ),
        ("turnstile_secret", &["turnstile_site_key"][..]),
    ] {
        if b.get(secret).is_none() && identity.iter().any(|k| before[*k] != current[*k]) {
            cfg.as_object_mut().unwrap().remove(secret);
            current[secret] = json!("");
        }
    }
    if SCENES.iter().any(|k| current[*k] == true)
        && (text(&current["turnstile_site_key"]).is_empty()
            || decrypt(app, &current, "turnstile_secret").is_none())
    {
        return Err(Error::bad("请填写站点密钥与人机验证密钥"));
    }
    let current = decrypt_sms(app, current);
    sms::validate(&current, current["sms_enabled"] == true)?;
    Ok(cfg)
}
fn decrypt_sms(app: &App, mut cfg: Value) -> Value {
    cfg["sms_secret"] = json!(decrypt(app, &cfg, "sms_secret").unwrap_or_default());
    cfg
}
pub(crate) fn sms_config(app: &App, c: &Connection, edits: Option<&Value>) -> Result<Value> {
    let cfg = match edits {
        Some(b) => draft(app, c, b)?,
        None => policy(c)?,
    };
    Ok(decrypt_sms(app, cfg))
}
fn draft(app: &App, c: &Connection, b: &Value) -> Result<Value> {
    let mut cfg = defaults();
    cfg.as_object_mut()
        .unwrap()
        .extend(merge(app, c, b)?.as_object().unwrap().clone());
    Ok(cfg)
}
pub fn reset(app: &App, c: &Connection, key: &str) -> Result<Value> {
    let mut cfg = merge(app, c, &json!({(key):defaults()[key]}))?;
    cfg.as_object_mut().unwrap().remove(key);
    put_setting(c, "verification_policy", &cfg)?;
    Ok(json!({"ok":true,"reset":key}))
}
pub async fn check(app: &App, cx: &Call) -> Result<Option<Response>> {
    if cx.method != "POST" {
        return Ok(None);
    }
    let scene = match cx.path.as_str() {
        path if edition::current()
            .login
            .is_some_and(|login| path == login.start())
            && cx.body["purpose"] != "bind" =>
        {
            "login"
        }
        "/api/login" => "login",
        "/api/register" => "register",
        "/api/register/code" | "/api/register/sms-code" | "/api/email/bind" => "send_code",
        "/api/password/forgot" => "forgot",
        "/api/admin/settings/test/turnstile" => "settings",
        _ => return Ok(None),
    };
    let extra = (scene == "settings").then(|| (app.clone(), cx.body.clone()));
    let cfg = app
        .db
        .run(move |c| {
            if let Some((app, b)) = extra {
                draft(&app, c, &b)
            } else {
                policy(c)
            }
        })
        .await?;
    if scene != "settings" && cfg[format!("turnstile_{scene}")] != true {
        return Ok(None);
    }
    let private =
        decrypt(app, &cfg, "turnstile_secret").ok_or_else(|| Error::bad("人机验证服务未就绪"))?;
    let key = required(&cfg, "turnstile_site_key")?;
    let token = cx.header("x-bitapi-turnstile");
    if token.is_empty() {
        return Ok(Some((StatusCode::FORBIDDEN,Json(json!({"detail":{"code":"turnstile_required","site_key":key,"action":scene,"message":"请完成人机验证"}}))).into_response()));
    }
    if token.len() > 2048 {
        return Err(Error::forbidden("人机验证无效"));
    }
    let error = || {
        Error::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "人机验证服务暂不可用".into(),
        )
    };
    let result: Value = app
        .client
        .post("https://challenges.cloudflare.com/turnstile/v0/siteverify")
        .timeout(Duration::from_secs(10))
        .form(&[("secret", private.as_str()), ("response", token)])
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|_| error())?
        .json()
        .await
        .map_err(|_| error())?;
    let host = cx
        .header("host")
        .parse::<axum::http::uri::Authority>()
        .map_err(|_| Error::bad("站点地址无效"))?;
    if result["success"] != true
        || result["action"] != scene
        || !text(&result["hostname"]).eq_ignore_ascii_case(host.host())
    {
        return Err(Error::forbidden("人机验证未通过或已过期，请重新验证"));
    }
    if scene == "settings" {
        return Ok(Some(Json(json!({"ok":true})).into_response()));
    }
    Ok(None)
}
