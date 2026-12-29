use crate::storage::Connection;
use crate::{db::*, *};
use rusqlite::params;

pub fn current(c: &Connection) -> Result<Value> {
    let mut value = read_snapshot(c, portal::site)?;
    let obj = value.as_object_mut().unwrap();
    obj.remove("api_endpoints");
    obj.remove("notices");
    Ok(value)
}
pub fn publish(c: &Connection, b: &Value, uid: i64) -> Result<Value> {
    let prev = current(c)?;
    let flags = &b["features"];
    if prev["revision"] != b["revision"] {
        return Err(Error::conflict("站点已更新，请刷新"));
    }
    if flags.as_object().map(|v| v.len()) != prev["features"].as_object().map(|v| v.len())
        || prev["features"]
            .as_object()
            .unwrap()
            .keys()
            .any(|k| !flags[k].is_boolean())
    {
        return Err(Error::conflict("开关列表已变化，请刷新"));
    }
    let name = required(b, "name")?;
    if name.chars().count() > 64 || name.contains(['\r', '\n']) {
        return Err(Error::bad("站点名称无效"));
    }
    let mode = b["mode"].as_str().unwrap_or("standard");
    if !matches!(mode, "standard" | "compact") {
        return Err(Error::bad("无效的显示方式"));
    }
    let mut data = json!({"features":flags,"mode":mode});
    for (key, limit) in [("intro", 240), ("company", 140), ("contact", 180)] {
        let s = text(&b[key]).trim();
        if s.chars().count() > limit {
            return Err(Error::bad("站点资料过长"));
        }
        data[key] = json!(s);
    }
    if flags["company"] == true && data["company"] == "" && data["contact"] == "" {
        return Err(Error::conflict("请先填写主体或联系方式"));
    }
    if flags["public_ranking"] == true && flags["home"] != true {
        return Err(Error::conflict("公开排行需要启用官网"));
    }
    put_setting(c, "site_name", &json!(name))?;
    put_setting(c, "published_site", &data)?;
    data["name"] = json!(name);
    c.execute("INSERT INTO site_versions(domain,object_id,actor,at,action,snapshot) VALUES('site','main',?,?,'publish',?)",
        params![uid,now(),data.to_string()])?;
    data["revision"] = json!(c.last_insert_rowid());
    Ok(data)
}
pub fn public(c: &Connection) -> Result<Value> {
    read_snapshot(c, public_in)
}
fn public_in(c: &Connection) -> Result<Value> {
    let mut value = portal::site(c)?;
    if value["features"]["home"] == true && value["features"]["announcements"] == true {
        value["notices"] = notices::public(c)?;
    }
    if value["features"]["home"] != true || value["features"]["company"] != true {
        value["company"] = json!("");
        value["contact"] = json!("");
    }
    Ok(value)
}
fn endpoints(c: &Connection, b: &Value) -> Result<Value> {
    let list = b["api_endpoints"]
        .as_array()
        .filter(|a| a.len() <= 32)
        .ok_or_else(|| Error::bad("最多配置 32 个端点"))?;
    let mut out = vec![];
    for entry in list {
        let name = required(entry, "name")?;
        let raw = required(entry, "url")?;
        let url = url::Url::parse(raw).map_err(|_| Error::bad("端点地址无效"))?;
        if name.chars().count() > 40
            || raw.len() > 512
            || !matches!(url.scheme(), "http" | "https")
            || url.host().is_none()
            || url.port() == Some(0)
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || raw.contains(['\\', '%', '@'])
            || raw.chars().any(char::is_whitespace)
            || raw.split('/').any(|p| p == "..")
            || !url
                .path()
                .bytes()
                .all(|x| x.is_ascii_alphanumeric() || b"/._~-".contains(&x))
        {
            return Err(Error::bad("请检查端点名及 HTTP(S) 地址"));
        }
        let normalized = url.as_str().trim_end_matches('/');
        if normalized.ends_with("/v1")
            || out
                .iter()
                .any(|v: &Value| v["name"] == name || v["url"] == normalized)
        {
            return Err(Error::bad("请去掉末尾 /v1 并检查重复端点"));
        }
        out.push(json!({"name":name,"url":normalized}));
    }
    put_setting(c, "api_endpoints", &json!(out))?;
    Ok(json!({"api_endpoints":out}))
}
fn defaults(app: &App) -> Value {
    let mut defaults = json!({"invite_rewards":referrals::fixed_defaults(),"share_rewards":sharing::defaults(),
        "site_url":opt("SITE_URL","http://127.0.0.1:8181"),"mail_enabled":!matches!(opt("MAIL_ENABLED","true").to_lowercase().as_str(),"0"|"false"|"off"),
        "signup_bonus":0,"signup_concurrency":0,"signup_rpm":0,"email_domains":["qq.com","gmail.com"],"registration_closed":false,
        "default_output_tokens":crate::wallet::DEFAULT_OUTPUT_TOKENS,
        "default_group":app.cfg.group,"require_invite":true,"disabled_channels":[],"checkin_min":0.01,"checkin_max":0.1,
        "channel_routing":{},"site_name":"bit-api","backup_interval":86400,"backup_keep":7});
    if let Some(login) = edition::current().login {
        login.settings(&mut defaults);
    }
    defaults
}
fn with_overrides(c: &Connection, defaults: Value) -> Result<Value> {
    let keys: Vec<_> = defaults.as_object().unwrap().keys().collect();
    let mut v = defaults.clone();
    let mut from = json!({});
    for k in &keys {
        from[k.as_str()] = json!(false);
    }
    for row in rows(
        c,
        "SELECT key,value FROM settings WHERE key IN (SELECT value FROM json_each(?))",
        [json!(keys).to_string()],
    )? {
        let k = text(&row["key"]);
        let stored: Value =
            serde_json::from_str(text(&row["value"])).map_err(|_| Error::internal())?;
        if !stored.is_null() {
            from[k] = json!(true);
            v[k] = stored;
        }
    }
    v["defaults"] = defaults;
    v["from_db"] = from;
    Ok(v)
}
fn get(app: &App, c: &Connection) -> Result<Value> {
    let mut v = with_overrides(c, defaults(app))?;
    v["site"] = current(c)?;
    v["api_endpoints"] = setting(c, "api_endpoints", json!([]))?;
    v["pricing_catalog"] = pricing::status();
    v["referral_defaults"] = referrals::defaults(c)?;
    v["invite_rewards"] = referrals::fixed(c, &Value::Null)?;
    v["share_rewards"] = sharing::policy(c)?["policy"].clone();
    v["plugins"] = json!([]);
    mail::admin(c, &mut v)?;
    verification::admin(app, c, &mut v)?;
    payment::admin(app, c, &mut v)?;

    if let Some(login) = edition::current().login {
        login.admin(&mut v);
    }
    v["registration_policy"] = registration::policy(c)?;
    Ok(v)
}
const EXPECTED_OUTPUT_TOKENS: &str = "expected_default_output_tokens";

fn validate_output_tokens(value: &Value) -> Result<()> {
    if !value.as_i64().is_some_and(|v| (1..=128_000).contains(&v)) {
        return Err(Error::bad("每份回答的预估输出量须为 1 到 128000 的整数"));
    }
    Ok(())
}

// Compare the stored override inside the caller's write transaction. An
// explicit override equal to the default is distinct from no override.
fn check_output_tokens(tx: &Connection, body: &Value) -> Result<()> {
    let Some(expected) = body.get(EXPECTED_OUTPUT_TOKENS) else {
        return Ok(());
    };
    if !expected.is_null() {
        validate_output_tokens(expected)?;
    }
    if setting(tx, "default_output_tokens", Value::Null)? != *expected {
        return Err(Error::conflict(
            "每份回答的预估输出量已在其他位置修改。请重新载入本分区后再编辑。",
        ));
    }
    Ok(())
}

fn patch(app: &App, c: &Connection, b: &Value, uid: i64) -> Result<Value> {
    let fields = b.as_object().ok_or_else(|| Error::bad("需要设置对象"))?;
    let mut site = current(c)?;
    let mut changed = false;
    if fields.keys().any(|k| verification::accepts(k)) {
        put_setting(c, "verification_policy", &verification::merge(app, c, b)?)?;
    }
    for (key, val) in fields {
        match key.as_str() {
            _ if payment::accepts(key) => {
                payment::set(app, c, key, val)?;
                continue;
            }
            "checkin_enabled" if val.is_boolean() => {
                site["features"]["checkin"] = val.clone();
                changed = true;
                continue;
            }
            "site_name" if val.is_string() => {
                site["name"] = val.clone();
                changed = true;
                continue;
            }
            "checkin_min" | "checkin_max"
                if val.is_number() && (0.0001..=100.).contains(&num(val)) => {}
            "disabled_channels" => {
                let names = keys::list_values(val)?;
                let loaded = channels::load(c)?;
                if *val != json!(names)
                    || names
                        .iter()
                        .any(|name| !loaded.iter().any(|ch| ch["name"] == *name))
                {
                    return Err(Error::bad("无效的渠道"));
                }
            }
            "default_group"
                if val.is_string()
                    && scalar(
                        c,
                        "SELECT count(*) FROM groups WHERE status='active' AND name=? AND key_access<>'exclusive'",
                        [text(val)],
                    )? == 1 => {}
            "signup_rpm" | "signup_concurrency" if val.is_u64() && val.is_i64() => {}
            "default_output_tokens" => {
                validate_output_tokens(val)?;
                check_output_tokens(c, b)?;
            }
            EXPECTED_OUTPUT_TOKENS if fields.contains_key("default_output_tokens") => continue,
            "signup_bonus" if val.is_number() && (0.0..=10000.0).contains(&num(val)) => {}
            "backup_interval"
                if val
                    .as_i64()
                    .is_some_and(|v| v == 0 || (600..=31536000).contains(&v)) => {}
            "backup_keep" if val.as_i64().is_some_and(|v| (0..=365).contains(&v)) => {}
            k if edition::current()
                .login
                .is_some_and(|l| l.accepts(k, Some(val))) => {}
            "require_invite" if val.is_boolean() => {}
            "registration_closed" if val.is_boolean() => {}
            "email_domains" => {
                let list = keys::list_values(val)?
                    .into_iter()
                    .map(|x| x.to_ascii_lowercase())
                    .collect::<Vec<_>>();
                if list.len() > 100
                    || list.iter().any(|x| {
                        !x.contains('.')
                            || x.len() > 253
                            || !x
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
                    })
                {
                    return Err(Error::bad("邮箱域名不正确"));
                }
                put_setting(c, key, &json!(list))?;
                continue;
            }
            _ if verification::accepts(key) => continue,
            _ if mail::valid(key, val) => {}
            _ => return Err(Error::bad(format!("设置暂不可用或无效 {key}"))),
        }
        put_setting(c, key, val)?;
    }
    rewards::range(c)?;
    if fields.keys().any(|k| payment::accepts(k)) {
        payment::validate(app, c)?;
    }
    if changed {
        publish(c, &site, uid)?;
    }
    let updated = fields
        .keys()
        .filter(|k| k.as_str() != EXPECTED_OUTPUT_TOKENS)
        .collect::<Vec<_>>();
    Ok(
        json!({"ok":true,"updated":updated,"active_providers":[],"disabled_channels":setting(c,"disabled_channels",json!([]))?}),
    )
}
pub fn handle(app: &App, c: &Connection, cx: &Call, uid: i64, path: &[&str]) -> Result<Value> {
    match (cx.method.as_str(), path) {
        ("GET", []) => read_snapshot(c, |tx| get(app, tx)),
        ("POST", ["test", "sms"]) => sms::preview(app, c, &cx.body),
        ("PATCH", []) => write(c, |tx| patch(app, tx, &cx.body, uid)),
        ("PUT", ["endpoints"]) => endpoints(c, &cx.body),
        ("DELETE", [key]) if verification::accepts(key) => {
            write(c, |tx| verification::reset(app, tx, key))
        }
        ("DELETE", [key]) if payment::accepts(key) => write(c, |tx| {
            tx.execute("DELETE FROM settings WHERE key=?", [key])?;
            payment::validate(app, tx)?;
            Ok(json!({"ok":true,"reset":key}))
        }),
        ("DELETE", [k])
            if matches!(
                *k,
                "checkin_min"
                    | "checkin_max"
                    | "disabled_channels"
                    | "default_group"
                    | "default_output_tokens"
                    | "signup_rpm"
                    | "signup_concurrency"
                    | "signup_bonus"
                    | "require_invite"
                    | "backup_keep"
                    | "backup_interval"
            ) || edition::current().login.is_some_and(|l| l.accepts(k, None)) =>
        {
            write(c, |tx| {
                if *k == "default_output_tokens" {
                    check_output_tokens(tx, &cx.body)?;
                }
                tx.execute("DELETE FROM settings WHERE key=?", [*k])?;
                rewards::range(tx)?;
                Ok(json!({"ok":true,"reset":k}))
            })
        }
        _ => Err(Error::missing()),
    }
}

#[cfg(test)]
#[test]
fn settings_overrides_keep_explicit_false_and_skip_unrelated_rows() -> Result<()> {
    let c = Connection::open_in_memory()?;
    c.execute_batch(include_str!("schema.sql"))?;
    put_setting(&c, "mail_enabled", &json!(false))?;
    put_setting(&c, "signup_bonus", &Value::Null)?;
    put_setting(&c, "unrelated", &json!(42))?;
    let v = with_overrides(
        &c,
        json!({"mail_enabled":true,"signup_bonus":2,"backup_keep":7}),
    )?;
    assert_eq!(v["mail_enabled"], false);
    assert_eq!(v["signup_bonus"], 2);
    assert_eq!(
        v["from_db"],
        json!({"mail_enabled":true,"signup_bonus":false,"backup_keep":false})
    );
    assert!(v.get("unrelated").is_none());
    Ok(())
}

pub fn terms(c: &Connection, uid: i64, b: &Value) -> Result<Value> {
    let active = b["active"]
        .as_bool()
        .ok_or_else(|| Error::bad("请选择状态"))?;
    let lang = b["language"].as_str().unwrap_or("zh-CN");
    write(c, |tx| {
        if b["previous"]
            != scalar(
                tx,
                "SELECT coalesce(max(id),0) FROM portal_terms WHERE active=1",
                [],
            )?
        {
            return Err(Error::conflict("协议已换版，请刷新"));
        }
        tx.execute("UPDATE portal_terms SET active=0 WHERE active=1", [])?;
        if active {
            let title = required(b, "title")?;
            let content = required(b, "content")?;
            if title.chars().count() > 100
                || content.chars().count() > 30000
                || !(2..=16).contains(&lang.chars().count())
            {
                return Err(Error::bad("协议内容或语言无效"));
            }
            tx.execute("INSERT INTO portal_terms(title,content,language,active,actor_id,created_at) VALUES(?,?,?,1,?,?)",params![title,content,lang,uid,now()])?;
        }
        Ok(json!({"ok":true}))
    })
}
