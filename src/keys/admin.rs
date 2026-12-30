use super::*;

const DELETED: &str = "管理员删除密钥";
const HISTORY_FIELDS: [&str; 7] = [
    "id",
    "name",
    "created_at",
    "expires_at",
    "last_used_at",
    "used_quota",
    "quota",
];

// The /api/admin guard authenticates the operator. Resolve the owner separately
// inside the same transaction as the operation, including accounts with no keys.
fn owner(c: &Connection, uid: i64) -> Result<Value> {
    let user = one(
        c,
        "SELECT id,email,status,group_id FROM users WHERE id=?",
        [uid],
    )?;
    if user.is_null() {
        return Err(Error::missing());
    }
    if user["status"] == "deleted" {
        return Err(Error::conflict("账户已删除"));
    }
    Ok(user)
}

pub(crate) fn handle(
    c: &Connection,
    cx: &Call,
    actor: i64,
    user: &str,
    path: &[&str],
) -> Result<Value> {
    let uid = user.parse::<i64>().map_err(|_| Error::missing())?;
    match (cx.method.as_str(), path) {
        ("GET", [] | ["limits"]) => read_snapshot(c, |tx| {
            let user = owner(tx, uid)?;
            if path.is_empty() {
                list_keys(tx, &user)
            } else {
                Ok(json!({"ok":true, "limits":user_limits(tx, uid)?}))
            }
        }),
        ("POST", [] | [_, "rotate"]) | ("PATCH" | "DELETE", [_]) | ("PUT", ["limits"]) => {
            change(c, cx, uid, path, Some(actor))
        }
        _ => Err(Error::missing()),
    }
}

pub(super) fn check_owner(c: &Connection, cx: &Call, uid: i64) -> Result<()> {
    let user = owner(c, uid)?;
    let b = &cx.body;
    if user["status"] != "active"
        && !matches!(cx.method.as_str(), "PUT" | "DELETE")
        && !(cx.method == "PATCH"
            && b["status"] == "disabled"
            && b.as_object().is_some_and(|obj| obj.len() == 1))
    {
        return Err(Error::conflict("账户已停用"));
    }
    if b.get("count").is_some_and(|n| n.as_i64() != Some(1))
        || b.get("team_id").is_some()
        || b.get("member_id").is_some()
    {
        return Err(Error::bad("仅支持单个个人密钥"));
    }
    Ok(())
}

fn list_keys(c: &Connection, user: &Value) -> Result<Value> {
    let uid = int(&user["id"]);
    let mut data = list(c, user, None)?;
    data["user_status"] = user["status"].clone();
    data["limits"] = user_limits(c, uid)?;
    let mut activity = json!({});
    // Pending holds await settlement and no longer represent a live request.
    for row in rows(
        c,
        "SELECT k.id,x.key_id team_key,count(h.key_id) inflight
        FROM api_keys k LEFT JOIN team_keys x ON x.key_id=k.id
        LEFT JOIN wallet_holds h ON h.key_id=k.id AND h.state IN ('held','pending')
          AND h.released_at IS NULL AND h.state='held'
        WHERE k.user_id=? GROUP BY k.id,x.key_id",
        [uid],
    )? {
        let id = row["id"].to_string();
        activity[id] = row;
    }
    let keys = data["keys"].as_array_mut().unwrap();
    for key in keys.iter_mut() {
        let row = &activity[key["id"].to_string()];
        key["inflight"] = row["inflight"].clone();
        key["is_team"] =
            json!(!row["team_key"].is_null() || text(&key["key_masked"]).starts_with("sk-team-"));
    }
    // Owner deletions have historically recorded the ID only. Do not infer
    // names, balances, or dates for old rows from unrelated usage or accounts.
    for event in rows(
        c,
        "SELECT action,item,at FROM personal_events
        WHERE user_id=? AND action IN ('删除密钥',?) ORDER BY at DESC,id DESC",
        params![uid, DELETED],
    )? {
        let item = decode(&event["item"], Value::Null);
        let mut row = if event["action"] == DELETED {
            let mut row = json!({"key_masked":item["key_masked"], "route_group_id":item["route_group_id"], "is_team":false});
            for field in HISTORY_FIELDS {
                row[field] = item[field].clone();
            }
            row
        } else {
            json!({"id":item})
        };
        if row["id"].is_i64() {
            row["status"] = json!("deleted");
            row["deleted_at"] = event["at"].clone();
            api_fields::preserve_large_ids(&mut row, &["id", "route_group_id"]);
            keys.push(row);
        }
    }
    let total = keys.len();
    data["stats"]["total"] = json!(total);
    Ok(data)
}

pub(super) fn record(c: &Connection, uid: i64, actor: i64, action: &str, item: &str) -> Result<()> {
    c.execute(
        "INSERT INTO personal_events(user_id,actor_id,action,item,at) VALUES(?,?,?,?,?)",
        params![uid, actor, action, item, now()],
    )?;
    Ok(())
}

pub(super) fn record_deletion(c: &Connection, uid: i64, actor: i64, rec: &Value) -> Result<()> {
    let mut row = json!({
        "key_masked":masked(text(&rec["key"]), rec["status"] == "revoked"),
        "route_group_id":rec["route_group_id"],
    });
    for field in HISTORY_FIELDS {
        row[field] = rec[field].clone();
    }
    record(c, uid, actor, DELETED, &row.to_string())
}

pub(super) fn rotate(c: &Connection, uid: i64, actor: i64, rec: &Value) -> Result<Value> {
    if !matches!(text(&rec["status"]), "active" | "disabled") {
        return Err(Error::conflict("密钥状态不允许更换"));
    }
    binding(c, uid, &rec["route_group_id"])?;
    let id = int(&rec["id"]);
    let key = format!("sk-{}", crate::identifiers::random_hex::<32>());
    // Keep the ID and all billing, usage, status and subscription fields intact.
    if c.execute(
        "UPDATE api_keys SET key=? WHERE id=? AND user_id=?",
        params![key, id, uid],
    )? != 1
    {
        return Err(Error::conflict("密钥已发生变更"));
    }
    record(c, uid, actor, "管理员更换密钥", &id.to_string())?;
    let mut result = json!({"ok":true, "id":id, "key":key});
    api_fields::preserve_large_ids(&mut result, &["id"]);
    Ok(result)
}

pub(super) fn update_limits(c: &Connection, uid: i64, actor: i64, b: &Value) -> Result<Value> {
    let read = |v: &Value| {
        v.as_i64()
            .filter(|n| *n >= 0)
            .ok_or_else(|| Error::bad("并发和每分钟请求数须为非负整数"))
    };
    let concurrent = read(&b["concurrent"])?;
    let rpm = read(&b["rpm"])?;
    let expected = json!({"concurrent":read(&b["expected"]["concurrent"])?, "rpm":read(&b["expected"]["rpm"])?});
    if user_limits(c, uid)? != expected {
        return Err(Error::conflict("调用限制已变更，请刷新后重试"));
    }
    c.execute(
        "INSERT INTO signup_limits(user_id,concurrent,rpm) VALUES(?,?,?)
        ON CONFLICT(user_id) DO UPDATE SET concurrent=excluded.concurrent,rpm=excluded.rpm",
        params![uid, concurrent, rpm],
    )?;
    let updated = json!({"concurrent":concurrent, "rpm":rpm});
    record(
        c,
        uid,
        actor,
        "管理员修改调用限制",
        &json!({"before":expected, "after":updated}).to_string(),
    )?;
    Ok(json!({"ok":true, "limits":updated}))
}
