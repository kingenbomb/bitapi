//! Persist pending actions before dispatch and retain only display-safe field changes.
use crate::storage::{Connection, params_from_iter};
use crate::{db::*, *};
use rusqlite::params;
const ACCOUNT: &[&str] = &[
    "role",
    "group_id",
    "status",
    "balance",
    "email_verified_at",
    "password_changed_at",
    "totp_enabled",
];
const POLICY: &[&str] = &[
    "registration_closed",
    "payment_enabled",
    "checkin_enabled",
    "signup_concurrency",
    "signup_rpm",
    "require_invite",
    "default_group",
    "default_output_tokens",
];
const CONSUMPTION_POLICY: &[&str] = &["consumption_enabled", "consumption_percent"];

fn safe(action: &str) -> String {
    if let Some((p, _)) = action.split_once("/api/admin/codes/") {
        format!("{p}/api/admin/codes/***")
    } else {
        action.to_owned()
    }
}
fn event_name(method: &str, path: &str) -> String {
    let verb = match method {
        "POST" => "create",
        "PATCH" | "PUT" => "update",
        "DELETE" => "delete",
        _ => "other",
    };
    let mut parts = path
        .trim_start_matches('/')
        .trim_start_matches("api/")
        .split('/')
        .take(4)
        .filter(|x| {
            x.starts_with(|c: char| c.is_ascii_lowercase())
                && x.bytes()
                    .all(|c| c.is_ascii_lowercase() || b"_-".contains(&c))
        })
        .collect::<Vec<_>>();
    parts.push(verb);
    parts.join(".")
}
fn snapshot(c: &Connection, path: &str) -> Result<Value> {
    let parts = path.trim_start_matches('/').split('/').collect::<Vec<_>>();
    match parts.as_slice() {
        ["api", "ops", "staff", id] => staff::access(c, id.parse::<i64>().unwrap_or(0)),
        ["api", "admin", "codes", code] => one(
            c,
            "SELECT id code_id FROM redeem_codes WHERE code=?",
            [code.trim().to_uppercase()],
        ),
        ["api", "admin", "users", id, ..] => one(
            c,
            "SELECT role,group_id,status,balance,email_verified_at,password_changed_at,coalesce(totp_secret,'')<>'' totp_enabled FROM users WHERE id=?",
            [id],
        ),
        ["api", "admin", "checkout", "referrals", "consumption"] => {
            let r = setting(
                c,
                "referral_consumption",
                json!({"enabled":false,"percent":5}),
            )?;
            Ok(json!({"consumption_enabled":r["enabled"],"consumption_percent":r["percent"]}))
        }
        ["api", "admin", "settings", ..] => {
            let mut v = json!({});
            for key in POLICY {
                v[*key] = setting(c, key, Value::Null)?;
            }
            v["checkin_enabled"] = site::published(c)?["features"]["checkin"].clone();
            Ok(v)
        }
        _ => Ok(Value::Null),
    }
}
pub(crate) fn agent(raw: &str) -> String {
    let prefix = raw.chars().take(300).collect::<String>();
    let lower = prefix.to_ascii_lowercase();
    if ["bearer ", "sk-", "key=", "key:"]
        .iter()
        .any(|s| lower.contains(s))
    {
        "[redacted]".into()
    } else {
        prefix
    }
}
pub fn start(c: &Connection, cx: &Call, u: &Value) -> Result<i64> {
    let path = safe(&cx.path);
    let key = crate::identifiers::random_hex::<16>();
    let fields: Vec<_> = cx
        .body
        .as_object()
        .into_iter()
        .flat_map(|o| o.keys())
        .filter(|k| k.len() <= 64 && k.bytes().all(|v| v.is_ascii_alphanumeric() || v == b'_'))
        .collect();
    let auth = if u["service"] == true {
        "admin_key"
    } else if cx.header("authorization").is_empty() {
        "cookie"
    } else {
        "bearer"
    };
    let state = snapshot(c, &cx.path)?;
    c.execute("INSERT INTO admin_audit(at,actor,action,ip,changes,status,request_id,actor_email,actor_role,event,auth_type,user_agent,before_state)
        VALUES(?,?,?,?,?,0,?,?,?,?,?,?,?)",params![now(),if u["service"]==true{"admin_key".to_owned()}else{format!("user:{}",u["id"])},format!("{} {path}",cx.method),
        cx.ip.to_string(),json!({"fields":fields,"reason":if path.starts_with("/api/ops/"){cx.body.get("reason").or_else(||cx.body.get("note")).and_then(Value::as_str).filter(|s|s.len()<=1200)}else{None}}).to_string(),key,text(&u["email"]),text(&u["role"]),event_name(&cx.method,&path),
        auth,agent(cx.header("user-agent")),state.to_string()])?;
    Ok(c.last_insert_rowid())
}
pub fn complete(c: &Connection, id: i64, path: &str, status: u16, ms: i64) -> Result<()> {
    let after = snapshot(c, path)?;
    c.execute(
        "UPDATE admin_audit SET status=?,duration_ms=?,after_state=? WHERE id=?",
        params![status, ms, after.to_string(), id],
    )?;
    Ok(())
}
fn view(r: &mut Value, summary: bool) {
    let path = safe(text(&r["action"]));
    r["action"] = json!(path);
    for key in ["target", "before_state", "after_state", "changes"] {
        let mut v = decode(&r[key], Value::Null);
        if let Some(o) = v.as_object_mut()
            && let Some(secret) = o.remove("totp_secret")
        {
            v["totp_enabled"] = json!(secret == true || !text(&secret).is_empty());
        }
        r[key] = v;
    }
    if !summary {
        return;
    }
    let obj = r.as_object_mut().unwrap();
    let (before, after, changes) = (
        obj.remove("before_state").unwrap(),
        obj.remove("after_state").unwrap(),
        obj.remove("changes").unwrap(),
    );
    obj.remove("target");
    r["fields"] = changes.get("fields").cloned().unwrap_or(json!([]));
    if path.contains("/api/admin/codes/") {
        r["code_id"] = before["code_id"].clone()
    }
    if path.contains("/api/ops/staff/") {
        r["before"] = before.clone();
        r["after"] = after.clone();
    }
    if path.contains("/api/ops/") {
        r["reason"] = changes
            .get("reason")
            .or_else(|| changes.get("note"))
            .cloned()
            .unwrap_or_default();
    }
    let (key, fields) = if path.contains("/api/admin/users/") {
        ("account", ACCOUNT)
    } else if path.contains("/api/admin/settings") {
        ("policy", POLICY)
    } else if path.contains("/api/admin/checkout/referrals/consumption") {
        ("policy", CONSUMPTION_POLICY)
    } else {
        return;
    };
    if int(&r["status"]) == 0 {
        return;
    }
    let list = fields
        .iter()
        .filter(|k| before[**k] != after[**k])
        .map(|k| json!({"field":k,"before":before[*k],"after":after[*k]}))
        .collect();
    r[key] = Value::Array(list);
}
pub fn list(c: &Connection, cx: &Call, summary: bool) -> Result<Value> {
    let mut filter = " WHERE 1=1".to_owned();
    let mut args = Vec::new();
    if summary {
        let q = cx.query("q").trim();
        if !q.is_empty() {
            filter.push_str(" AND (instr(CASE WHEN instr(action,'/api/admin/codes/')>0 THEN substr(action,1,instr(action,'/api/admin/codes/')+16) ELSE action END,?1)>0
                OR instr(actor,?1)>0 OR cast(id AS TEXT)=?1 OR instr(lower(actor_email),lower(?1))>0 OR instr(request_id,?1)>0 OR instr(event,?1)>0 OR instr(ip,?1)>0)");
            args.push(json!(q));
        }
        for (k, sql) in [
            ("actor", "actor=?"),
            ("ip", "ip=?"),
            ("auth_type", "auth_type=?"),
            ("email", "instr(lower(actor_email),lower(?))>0"),
            ("event", "instr(lower(event),lower(?))>0"),
            // Legacy action labels may not include an HTTP method and path.
            (
                "method",
                "CASE WHEN instr(action,' ')>0 THEN substr(action,1,instr(action,' ')-1) END=?",
            ),
            ("since", "at>=?"),
            ("until", "at<?"),
        ] {
            let v = cx.query(k).trim();
            if !v.is_empty() {
                filter.push_str(" AND ");
                filter.push_str(sql);
                args.push(if matches!(k, "since" | "until") {
                    json!(v.parse::<i64>().map_err(|_| Error::bad("时间格式无效"))?)
                } else {
                    json!(v)
                });
            }
        }
        filter.push_str(match cx.query("result") {
            "" => "",
            "pending" => " AND status=0",
            "success" => " AND status BETWEEN 200 AND 399",
            "failed" => " AND status>=400",
            _ => return Err(Error::bad("结果筛选无效")),
        });
    }
    let tx = c.unchecked_transaction()?;
    let mut data = if summary {
        one(&tx,&format!("SELECT count(*) total,count(CASE WHEN status BETWEEN 200 AND 399 THEN 1 END) success,
        count(CASE WHEN status>=400 THEN 1 END) failed,count(CASE WHEN status=0 THEN 1 END) pending FROM admin_audit{filter}"),params_from_iter(args.iter().map(bind)))?
    } else {
        json!({})
    };
    args.push(json!(if summary {
        30
    } else {
        cx.n("limit", 100).clamp(1, 500)
    }));
    args.push(json!(cx.page().1));
    let mut items = rows(
        &tx,
        &format!("SELECT * FROM admin_audit{filter} ORDER BY id DESC LIMIT ? OFFSET ?"),
        params_from_iter(args.iter().map(bind)),
    )?;
    tx.commit()?;
    for v in &mut items {
        view(v, summary);
    }
    data[if summary { "items" } else { "rows" }] = Value::Array(items);
    Ok(data)
}
