//! Published site policy and the built-in personal workspace. Reads always use
//! the caller's connection so a transaction sees its own changes.
use crate::{
    Error, Result,
    db::{put_setting, read_snapshot, scalar, setting},
    edition, now, opt, required,
    storage::Connection,
    text,
};
use rusqlite::params;
use serde_json::{Value, json};

pub(crate) fn personal_project(uid: i64) -> Value {
    json!({"id":format!("personal-{uid}"),"name":"默认项目","workspace":"个人空间","owner_id":uid})
}

fn probes(stored: &Value) -> bool {
    stored["features"]["probes"]
        .as_bool()
        .unwrap_or(edition::current().site_defaults)
}

// Sample selection and commit only need this flag, not the full site metadata.
pub(crate) fn probes_enabled(c: &Connection) -> Result<bool> {
    Ok(probes(&setting(c, "published_site", Value::Null)?))
}

pub(crate) fn published(c: &Connection) -> Result<Value> {
    let stored = setting(c, "published_site", json!({}))?;
    let prior_defaults = edition::current().site_defaults;
    let mut s = json!({
        "intro": "", "company": "", "contact": "", "mode": "standard",
        "features": {
            "home": true, "company": false, "public_models": true,
            "model_prices": true, "prices_login": false, "public_status": true,
            "announcements": true, "leaderboard": true, "public_ranking": false,
            "plaza": true, "status": true, "orders": true, "invite": true,
            "playground": true, "media": true, "teams": true, "checkin": true,
            "recharge": prior_defaults, "redeem": true, "invoices": prior_defaults,
            "purchases": true
        },
        "name": setting(c, "site_name", json!(opt("SITE_NAME", "bit-api")))?,
        "revision": scalar(c, "SELECT coalesce(max(id),0) FROM site_versions WHERE domain='site'", [])?,
        "api_endpoints": setting(c, "api_endpoints", json!([]))?,
        "notices": []
    });
    for k in ["intro", "company", "contact", "mode"] {
        if let Some(v) = stored.get(k) {
            s[k] = v.clone();
        }
    }
    for (k, v) in s["features"].as_object_mut().unwrap() {
        if let Some(b) = stored["features"][k].as_bool() {
            *v = json!(b);
        }
    }
    s["features"]["probes"] = json!(probes(&stored));
    Ok(s)
}

pub(crate) fn current(c: &Connection) -> Result<Value> {
    let mut value = read_snapshot(c, published)?;
    let obj = value.as_object_mut().unwrap();
    obj.remove("api_endpoints");
    obj.remove("notices");
    Ok(value)
}
pub(crate) fn publish(c: &Connection, b: &Value, uid: i64) -> Result<Value> {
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
