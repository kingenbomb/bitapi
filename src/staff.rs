//! Platform positions are independent of a customer's team membership.
use crate::storage::Connection;
use crate::{db::*, *};
use rusqlite::params;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
const PROFILES: &[(&str, &[&str])] = &[
    (
        "support",
        &["customers", "traces", "requests", "desk", "tickets"],
    ),
    ("aftercare", &["desk", "care", "amounts", "prepare_case"]),
    ("examiner", &["desk", "care", "amounts", "review_case"]),
    ("settler", &["desk", "care", "amounts", "execute_case"]),
    (
        "operations",
        &["desk", "services", "traces", "incidents", "publish"],
    ),
    ("finance", &["finance", "traces", "amounts", "desk"]),
    (
        "treasury",
        &["desk", "finance", "amounts", "funds", "fund_request"],
    ),
    (
        "engineer",
        &[
            "desk",
            "services",
            "traces",
            "incidents",
            "respond",
            "probe",
            "proxies",
        ],
    ),
];
fn capabilities() -> BTreeSet<&'static str> {
    PROFILES
        .iter()
        .flat_map(|(_, v)| v.iter().copied())
        .collect()
}
pub fn access(c: &Connection, uid: i64) -> Result<Value> {
    let row = one(
        c,
        "SELECT profiles,denied,revision FROM staff_access WHERE user_id=?",
        [uid],
    )?;
    Ok(access_fields(&row))
}
fn access_fields(row: &Value) -> Value {
    let profiles = decode(&row["profiles"], json!([]));
    let denied = decode(&row["denied"], json!([]));
    let mut available = BTreeSet::new();
    for (name, grants) in PROFILES {
        if channels::has(&profiles, name) && denied.is_array() {
            available.extend(
                grants
                    .iter()
                    .copied()
                    .filter(|g| !channels::has(&denied, g)),
            );
        }
    }
    json!({"profiles":profiles,"denied":denied,"capabilities":available,"revision":int(&row["revision"])})
}
pub fn permissions(c: &Connection, user: &Value) -> Result<Value> {
    if user["role"] == "admin" {
        let mut all = capabilities();
        all.extend(["staff", "review", "audit", "terms", "case_audit"]);
        return Ok(json!(all));
    }
    Ok(access(c, int(&user["id"]))?["capabilities"].clone())
}
pub fn require(c: &Connection, u: &Value, keys: &[&str]) -> Result<()> {
    let p = permissions(c, u)?;
    if keys.iter().any(|k| !channels::has(&p, k)) {
        return Err(Error::forbidden("缺少操作权限"));
    }
    Ok(())
}
fn note<'a>(b: &'a Value, key: &str, len: usize) -> Result<&'a str> {
    let s = required(b, key)?;
    if s.chars().count() > len {
        return Err(Error::bad("说明过长"));
    }
    Ok(s)
}
fn assign(c: &Connection, uid: i64, actor: i64, b: &Value) -> Result<Value> {
    note(b, "reason", 240)?;
    let names = |key: &str| -> Result<BTreeSet<&str>> {
        b[key]
            .as_array()
            .ok_or_else(|| Error::bad("岗位列表无效"))?
            .iter()
            .map(|v| v.as_str().ok_or_else(|| Error::bad("无效岗位或权限")))
            .collect()
    };
    let profiles = names("profiles")?;
    let denied = names("denied")?;
    if !denied.is_subset(&capabilities())
        || profiles
            .iter()
            .any(|v| !PROFILES.iter().any(|(name, _)| name == v))
    {
        return Err(Error::bad("无效岗位或权限"));
    }
    let user = one(c, "SELECT role,status FROM users WHERE id=?", [uid])?;
    if user["role"] != "user" || !profiles.is_empty() && user["status"] != "active" {
        return Err(Error::bad("只能向启用的普通账号分配岗位"));
    }
    let current = access(c, uid)?;
    if current["revision"].as_i64() != portal::record_id(&b["revision"]) {
        return Err(Error::conflict("授权已变更，请刷新"));
    }
    let next = int(&current["revision"])
        .checked_add(1)
        .ok_or_else(|| Error::conflict("岗位版本超出范围"))?;
    c.execute("INSERT INTO staff_access(user_id,profiles,denied,revision,actor_id,changed_at) VALUES(?,?,?,?,?,?)
        ON CONFLICT(user_id) DO UPDATE SET profiles=excluded.profiles,denied=excluded.denied,revision=excluded.revision,actor_id=excluded.actor_id,changed_at=excluded.changed_at",
        params![uid,json!(profiles).to_string(),json!(denied).to_string(),next,actor,now()])?;
    let label = if profiles.is_empty() {
        "撤销员工岗位"
    } else {
        "变更员工岗位"
    };
    c.execute(
        "INSERT INTO personal_events(user_id,actor_id,action,item,at) VALUES(?,?,?,?,?)",
        params![
            uid,
            actor,
            label,
            profiles.into_iter().collect::<Vec<_>>().join("、"),
            now()
        ],
    )?;
    Ok(json!({"ok":true}))
}
fn reviewer(c: &Connection, actor: i64) -> Result<Value> {
    one(
        c,
        "SELECT role,status,coalesce(a.revision,0) revision FROM users u
        LEFT JOIN staff_access a ON a.user_id=u.id WHERE u.id=?",
        [actor],
    )
}
fn version(c: &Connection, uid: i64, actor: i64) -> Result<String> {
    let user = one(
        c,
        "SELECT u.id,status,role,group_id,coalesce(a.revision,0) revision,
            (SELECT max(id) FROM staff_requests WHERE target_id=u.id AND state='approved') prior
            FROM users u LEFT JOIN staff_access a ON a.user_id=u.id WHERE u.id=?",
        [uid],
    )?;
    if user.is_null() {
        return Err(Error::missing());
    }
    let ids = rows(
        c,
        "SELECT id,status,expires_at FROM api_keys WHERE user_id=? ORDER BY id DESC",
        [uid],
    )?;
    Ok(version_of(&user, &reviewer(c, actor)?, &ids))
}
fn version_of(user: &Value, source: &Value, keys: &[Value]) -> String {
    let ids: Vec<_> = keys
        .iter()
        .rev()
        .map(|r| json!([r["id"], r["status"], r["expires_at"]]))
        .collect();
    // Legacy hashes use json.dumps with a space after every comma. These arrays
    // contain only numeric identifiers and fixed ASCII status or role names.
    let data = json!([
        [user["id"], user["status"], user["role"], user["group_id"]],
        [source["role"], source["status"]],
        ids,
        user["prior"],
        source["revision"],
        user["revision"]
    ]);
    format!("{:x}", Sha256::digest(data.to_string().replace(',', ", ")))
}
fn directory(c: &Connection, cx: &Call, actor: i64, staff: bool) -> Result<Value> {
    let q = cx.query("q").trim();
    let team = staff && matches!(cx.query("team_only"), "true" | "1");
    let filter=" FROM users u WHERE (?1='' OR instr(lower(email),lower(?1))>0 OR instr(lower(display_name),lower(?1))>0
        OR aff_code=upper(?1) OR cast(id AS TEXT)=ltrim(?1,'#') OR id IN (SELECT owner FROM referral_codes WHERE active=1 AND code=upper(?1)))
        AND (?2=0 OR role='admin' OR EXISTS(SELECT 1 FROM staff_access a WHERE a.user_id=u.id AND json_array_length(a.profiles)>0))";
    let tx = c.unchecked_transaction()?;
    let total = if q.is_empty() && !team {
        scalar(&tx, "SELECT count(*) FROM users", [])?
    } else {
        scalar(&tx, &format!("SELECT count(*){filter}"), params![q, team])?
    };
    let fields = if staff {
        "a.denied"
    } else {
        "s.group_id signup_group,s.limits signup_limits,g.id effective_id,g.concurrency_limit,
         (SELECT max(id) FROM staff_requests WHERE target_id=p.id AND state='approved') prior"
    };
    let joins = if staff {
        ""
    } else {
        "LEFT JOIN signup_defaults s ON s.user_id=p.id LEFT JOIN groups g ON g.id=p.effective_group"
    };
    let list = rows(
        &tx,
        &format!(
            "WITH page AS (SELECT u.id,email,status,role,group_id,CASE WHEN plan_group_id IS NOT NULL
             AND (coalesce(plan_expires_at,0)=0 OR plan_expires_at>?4) THEN plan_group_id ELSE group_id END effective_group
             {filter} ORDER BY u.id DESC LIMIT 30 OFFSET ?3)
             SELECT p.*,a.profiles,coalesce(a.revision,0) revision,{fields}
             FROM page p LEFT JOIN staff_access a ON a.user_id=p.id {joins} ORDER BY p.id DESC"
        ),
        params![q, team, cx.page().1,now()],
    )?;
    let mut by_owner = HashMap::<i64, Vec<Value>>::new();
    let source = if staff {
        Value::Null
    } else {
        let ids: Vec<_> = list.iter().map(|u| int(&u["id"])).collect();
        for mut key in rows(&tx,"SELECT user_id,id,status,expires_at,created_at,quota>0 has_quota,
                allowed_models IS NOT NULL AND allowed_models!='[]' restrict_models,allowed_ips IS NOT NULL AND allowed_ips!='[]' restrict_ips
                FROM api_keys WHERE user_id IN (SELECT value FROM json_each(?)) ORDER BY user_id,id DESC",
                [json!(ids).to_string()])? {
            let owner = int(&key["user_id"]);
            key.as_object_mut().unwrap().remove("user_id");
            portal::preserve_large_ids(&mut key, &["id"]);
            by_owner.entry(owner).or_default().push(key);
        }
        reviewer(&tx, actor)?
    };
    let mut items = vec![];
    for u in list {
        let uid = int(&u["id"]);
        if staff {
            let mut a = access_fields(&u);
            for k in ["id", "email", "status", "role"] {
                a[k] = u[k].clone();
            }
            portal::preserve_large_ids(&mut a, &["id", "revision"]);
            items.push(a);
        } else {
            let keys = by_owner.remove(&uid).unwrap_or_default();
            let version = version_of(&u, &source, &keys);
            let mail = text(&u["email"]);
            let (local, domain) = mail.split_once('@').unwrap_or(("", ""));
            if u["effective_id"].is_null() {
                return Err(Error::forbidden("用户分组不存在"));
            }
            let mut item = json!({"id":uid,"email":format!("{}***@{}",local.chars().take(2).collect::<String>(),domain),
                "concurrency":u["concurrency_limit"],"group_id":u["effective_id"],"status":u["status"],"keys":keys,
                "signup_group":u["signup_group"],"signup_limits":decode(&u["signup_limits"],Value::Null),
                "eligible":u["role"]=="user"&&decode(&u["profiles"],json!([]))==json!([])&&uid!=actor,"version":version});
            portal::preserve_large_ids(&mut item, &["id", "group_id", "signup_group"]);
            items.push(item);
        }
    }
    tx.commit()?;
    let mut data = json!({"total":total,"items":items});
    if staff {
        data["templates"] = json!({});
        for (name, permissions) in PROFILES {
            data["templates"][*name] = json!(permissions.iter().collect::<BTreeSet<_>>());
        }
    }
    Ok(data)
}
fn validate(c: &Connection, uid: i64, actor: i64, action: &str, expected: &str) -> Result<()> {
    if !matches!(action, "issue_key" | "restore" | "freeze") {
        return Err(Error::bad("无效操作"));
    }
    if uid == actor || version(c, uid, actor)? != expected {
        return Err(Error::conflict("申请人权限或目标已变化"));
    }
    let u = one(c, "SELECT role,status FROM users WHERE id=?", [uid])?;
    if u["role"] != "user" || access(c, uid)?["profiles"] != json!([]) {
        return Err(Error::forbidden("不能通过客服流程操作员工账号"));
    }
    if u["status"]
        != if action == "restore" {
            "disabled"
        } else {
            "active"
        }
    {
        return Err(Error::conflict("账号状态与申请动作不匹配"));
    }
    if action == "issue_key"
        && scalar(c, "SELECT count(*) FROM api_keys WHERE user_id=?", [uid])? > 0
    {
        return Err(Error::conflict("仅支持首次签发"));
    }
    Ok(())
}
fn submit(c: &Connection, u: &Value, b: &Value) -> Result<Value> {
    require(c, u, &["requests", "customers"])?;
    let uid = portal::record_id(&b["target_id"]).ok_or_else(Error::missing)?;
    let actor = int(&u["id"]);
    let action = required(b, "action")?;
    let key = required(b, "version")?;
    let reason = note(b, "note", 300)?;
    validate(c, uid, actor, action, key)?;
    if scalar(
        c,
        "SELECT count(*) FROM staff_requests WHERE target_id=? AND state='pending' AND version=? AND action=? AND actor_id=?",
        params![uid, key, action, actor],
    )? > 0
    {
        return Err(Error::conflict("此申请已提交"));
    }
    c.execute("INSERT INTO staff_requests(actor_id,target_id,action,note,version,created_at) VALUES(?,?,?,?,?,?)",params![actor,uid,action,reason,key,now()])?;
    Ok(json!({"id":c.last_insert_rowid()}))
}
fn decide(c: &Connection, reviewer: i64, id: i64, b: &Value) -> Result<Value> {
    let approve = b["approve"]
        .as_bool()
        .ok_or_else(|| Error::bad("请选择复核结果"))?;
    let reason = note(b, "note", 300)?;
    let request = one(c, "SELECT * FROM staff_requests WHERE id=?", [id])?;
    if request["state"] != "pending" {
        return Err(Error::conflict("申请已处理或不存在"));
    }
    let actor = int(&request["actor_id"]);
    let uid = int(&request["target_id"]);
    if reviewer == actor {
        return Err(Error::forbidden("须由另一名管理员复核"));
    }
    if approve {
        let source = one(c, "SELECT id,status,role FROM users WHERE id=?", [actor])?;
        if source["status"] != "active" || require(c, &source, &["customers", "requests"]).is_err()
        {
            return Err(Error::conflict("申请人已失去权限"));
        }
        let action = text(&request["action"]);
        validate(c, uid, actor, action, text(&request["version"]))?;
        let label = if action == "issue_key" {
            c.execute("INSERT INTO api_keys(user_id,key,name,status,expires_at,created_at) VALUES(?,?,'首次签发','active',0,?)",
                params![uid,format!("sk-{}",auth::random_hex::<32>()),now()])?;
            "首次签发密钥"
        } else {
            let freeze = action == "freeze";
            c.execute(
                "UPDATE users SET status=? WHERE id=?",
                params![if freeze { "disabled" } else { "active" }, uid],
            )?;
            if freeze {
                c.execute("UPDATE personal_sessions SET revoked_at=? WHERE user_id=? AND revoked_at IS NULL",params![now(),uid])?;
                "冻结账号"
            } else {
                "恢复账号"
            }
        };
        c.execute(
            "INSERT INTO personal_events(user_id,actor_id,action,item,at) VALUES(?,?,?,?,?)",
            params![uid, reviewer, label, format!("申请 #{id}"), now()],
        )?;
    }
    c.execute(
        "UPDATE staff_requests SET state=?,reviewer=?,reviewed_at=?,result_note=? WHERE id=?",
        params![
            if approve { "approved" } else { "rejected" },
            reviewer,
            now(),
            reason,
            id
        ],
    )?;
    Ok(json!({"ok":true}))
}

fn finance(c: &Connection, cx: &Call) -> Result<Value> {
    let since = cx.n("since", 0);
    let until = cx.query("until").parse::<i64>().ok();
    let tx = c.unchecked_transaction()?;
    let filter = " FROM orders WHERE created_at>=?1 AND (?2 IS NULL OR created_at<?2)";
    let total = scalar(
        &tx,
        &format!("SELECT count(*){filter}"),
        params![since, until],
    )?;
    let mut items=rows(&tx,&format!("SELECT id,user_id,provider,amount,pay_amount,pay_amount_cny,pay_amount_mao,created_at,
        out_trade_no,payment_trade_no,paid_at,completed_at,expires_at,
        CASE WHEN status='pending' AND expires_at>0 AND expires_at<=?3 THEN 'expired' ELSE status END status,
        coalesce((SELECT kind FROM checkout_quotes WHERE order_id=orders.id),'recharge') kind{filter}
        ORDER BY id DESC LIMIT 30 OFFSET ?4"),params![since,until,now(),cx.page().1])?;
    let completed=one(&tx,"SELECT count(*) count,coalesce(sum(amount),0) usd,coalesce(sum(pay_amount_cny),0) cny,
        coalesce(sum(pay_amount_mao),0) mao,sum(pay_amount) FILTER(WHERE pay_amount_cny IS NOT NULL) received_cny,
        sum(pay_amount) FILTER(WHERE pay_amount_mao IS NOT NULL) received_mao
        FROM orders WHERE status='completed' AND completed_at>=?1 AND (?2 IS NULL OR completed_at<?2)",params![since,until])?;
    tx.commit()?;
    for item in &mut items {
        portal::preserve_large_ids(item, &["id", "user_id"]);
    }
    Ok(json!({"total":total,"items":items,"completed":completed}))
}
pub fn handle(c: &Connection, cx: &Call, u: &Value, path: &[&str]) -> Result<Value> {
    let admin = u["role"] == "admin";
    let uid = int(&u["id"]);
    let b = &cx.body;
    let parse = |s: &str| s.parse::<i64>().map_err(|_| Error::missing());
    match (cx.method.as_str(), path) {
        ("GET", ["staff"]) if admin => directory(c, cx, uid, true),
        ("PUT", ["staff", id]) if admin => write(c, |tx| assign(tx, parse(id)?, uid, b)),
        ("GET", ["customers"]) => {
            require(c, u, &["customers"])?;
            directory(c, cx, uid, false)
        }
        ("POST", ["requests"]) => write(c, |tx| submit(tx, u, b)),
        ("GET", ["requests"]) => {
            require(c, u, &["requests"])?;
            let tx = c.unchecked_transaction()?;
            let filter = if admin { "" } else { " WHERE actor_id=?2" };
            let total = if admin {
                scalar(&tx, "SELECT count(*) FROM staff_requests", [])?
            } else {
                scalar(
                    &tx,
                    "SELECT count(*) FROM staff_requests WHERE actor_id=?",
                    [uid],
                )?
            };
            let mut items = rows(
                &tx,
                &format!(
                    "SELECT * FROM staff_requests{filter} ORDER BY state='pending' DESC,id DESC LIMIT 30 OFFSET ?1"
                ),
                crate::storage::params_from_iter(
                    std::iter::once(cx.page().1).chain((!admin).then_some(uid)),
                ),
            )?;
            tx.commit()?;
            for item in &mut items {
                portal::preserve_large_ids(item, &["id", "actor_id", "target_id", "reviewer"]);
            }
            let mut page = json!({"items":items,"total":total,"review":admin,"me":uid});
            portal::preserve_large_ids(&mut page, &["me"]);
            Ok(page)
        }
        ("POST", ["requests", id, "decision"]) if admin => {
            write(c, |tx| decide(tx, uid, parse(id)?, b))
        }
        ("GET", ["proxies"]) | ("POST", ["proxies", "export"]) => {
            require(c, u, &["proxies"])?;
            let mut v = proxies::references(c, cx)?;
            if cx.method == "GET" {
                v["can_manage"] = json!(admin);
            }
            Ok(v)
        }
        ("GET", ["finance"]) => {
            require(c, u, &["finance", "amounts"])?;
            finance(c, cx)
        }
        ("GET", ["commerce"]) => {
            require(c, u, &["finance", "amounts"])?;
            statements::commerce(c, cx)
        }
        ("POST", ["funds", "changes"]) => {
            let mut result = funds::submit(c, uid, b)?;
            portal::preserve_large_ids(&mut result, &["id"]);
            Ok(result)
        }
        ("POST", ["funds", "changes", id, "decision"]) if admin => {
            funds::decide(c, uid, parse(id)?, b)
        }
        ("POST", ["funds", "changes", _, "decision"]) => Err(Error::forbidden("仅限管理员")),
        ("GET", ["funds"]) => {
            require(c, u, &["finance", "amounts", "funds"])?;
            statements::queue(c, cx, uid)
        }
        ("GET", ["funds", target]) => {
            require(c, u, &["finance", "amounts", "funds"])?;
            statements::read(c, cx, parse(target)?, Some(uid))
        }
        (
            _,
            ["staff", ..]
            | ["requests", _, "decision"]
            | ["funds", "retry", _]
            | ["funds", "reconcile", _]
            | ["audit"]
            | ["terms"],
        ) if !admin => Err(Error::forbidden("仅限管理员")),
        _ => Err(Error::missing()),
    }
}
