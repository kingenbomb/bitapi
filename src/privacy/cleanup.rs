use super::*;

fn targets(c: &Connection, owner: &str, scope: &Value) -> Result<Value> {
    if scope["through"].is_i64() {
        let ids = rows(
            c,
            "SELECT id FROM inspection WHERE at<=?1 AND expires>?2 AND (?3 IS NULL OR group_id=?3) ORDER BY id",
            params![int(&scope["through"]), now(), scope["group_id"].as_i64()],
        )?;
        return Ok(json!({"inspection":ids.iter().map(|r|&r["id"]).collect::<Vec<_>>() }));
    }
    let mut out = json!({});
    if scope["media"] == true {
        out["media"] = json!(
            media_list(c, owner)?
                .iter()
                .map(|m| &m["name"])
                .collect::<Vec<_>>()
        );
    }
    if scope["packages"] == true || scope["media"] == true {
        let active = rows(
            c,
            "SELECT id FROM jobs WHERE owner=? AND kind='personal' AND state IN ('queued','building','ready') AND expires>? ORDER BY id",
            params![owner, now()],
        )?;
        out["packages"] = json!(active.iter().map(|r| &r["id"]).collect::<Vec<_>>());
    }
    Ok(out)
}
fn counts(targets: &Value) -> Result<Value> {
    let mut counts = json!({});
    let mut total = 0;
    for (k, v) in targets.as_object().ok_or_else(Error::internal)? {
        let n = v.as_array().ok_or_else(Error::internal)?.len();
        total += n;
        counts[k] = json!(n);
    }
    if total == 0 {
        return Err(Error::conflict("选定范围内没有可清理的数据"));
    }
    Ok(counts)
}
pub(super) fn preview(tx: &Connection, user: &Value, input: &Value, op: &str) -> Result<Value> {
    let scope = if op == "purge" {
        let reason = required(input, "reason")?;
        if reason.chars().count() > 240
            || int(&input["through"]) <= 0
            || (!input["group_id"].is_null() && int(&input["group_id"]) <= 0)
        {
            return Err(Error::bad("请检查清理范围和原因"));
        }
        json!({"reason":reason,"through":input["through"],"group_id":input["group_id"]})
    } else {
        json!({"media":input["media"]==true,"packages":input["packages"]==true})
    };
    let owner = identity(user);
    let targets = targets(tx, &owner, &scope)?;
    let counts = counts(&targets)?;
    let token = auth::random(24);
    let expires = now() + 600;
    tx.execute(
        "INSERT INTO approvals VALUES(?,?,?,?,?,?)",
        params![
            token,
            proof(user),
            expires,
            op,
            scope.to_string(),
            targets.to_string()
        ],
    )?;
    log(tx, &owner, &format!("{op}-preview"), &counts.to_string())?;
    Ok(json!({"preview_id":token,"counts":counts,"expires":expires,"scope":scope}))
}
pub(super) fn confirm(tx: &Connection, user: &Value, input: &Value, op: &str) -> Result<Value> {
    if input["phrase"] != "确认清理" {
        return Err(Error::conflict("请完整输入确认清理"));
    }
    let token = required(input, "preview_id")?;
    let row = one(
        tx,
        "SELECT scope,targets FROM approvals WHERE token=? AND owner=? AND operation=? AND expires>?",
        params![token, proof(user), op, now()],
    )?;
    if row.is_null() {
        return Err(Error::conflict("预览已失效，请重新核对范围"));
    }
    let scope = decode(&row["scope"], json!({}));
    let owner = identity(user);
    let selected = targets(tx, &owner, &scope)?;
    if selected != decode(&row["targets"], Value::Null) {
        return Err(Error::conflict("范围已变化，请重新预览并确认"));
    }
    let counts = counts(&selected)?;
    tx.execute("DELETE FROM approvals WHERE token=?", [token])?;
    if op == "purge" {
        tx.execute(
            "DELETE FROM inspection WHERE id IN (SELECT value FROM json_each(?))",
            [selected["inspection"].to_string()],
        )?;
    }
    for item in selected["packages"].as_array().into_iter().flatten() {
        tx.execute(
            "UPDATE jobs SET state='revoked',payload=NULL WHERE id=? AND owner=?",
            params![text(item), owner],
        )?;
    }
    let names = selected["media"].as_array().cloned().unwrap_or_default();
    for name in &names {
        tx.execute(
            "UPDATE media SET removed=? WHERE owner=? AND name=?",
            params![now(), owner, text(name)],
        )?;
    }
    let id = hex::encode(rand::random::<[u8; 12]>());
    let state = if names.is_empty() { "done" } else { "cleaning" };
    let payload = (!names.is_empty()).then(|| json!(names).to_string().into_bytes());
    tx.execute("INSERT INTO jobs(id,owner,kind,state,created,expires,items,proof,payload) VALUES(?,?,?,?,?,0,?,?,?)",
        params![id,owner,op,state,now(),counts.to_string(),proof(user),payload])?;
    log(tx, &owner, op, &format!("{id} {scope}"))?;
    Ok(json!({"id":id,"state":state}))
}
pub(super) fn pending(app: &App, c: &Connection) -> Result<()> {
    for item in rows(
        c,
        "SELECT id,owner,CAST(payload AS TEXT) targets FROM jobs WHERE kind='clean' AND state IN ('cleaning','partial')",
        [],
    )? {
        let targets = decode(&item["targets"], Value::Null);
        let mut remaining = vec![];
        for name in targets.as_array().ok_or_else(Error::internal)? {
            let registered = scalar(
                c,
                "SELECT count(*) FROM media WHERE name=? AND owner=? AND removed IS NOT NULL",
                params![text(name), text(&item["owner"])],
            )?;
            if registered != 1 {
                continue;
            }
            if let Ok(path) = media_file(app, text(name))
                && (matches!(std::fs::remove_file(&path), Ok(()))
                    || !path.try_exists().unwrap_or(true))
            {
                c.execute(
                    "DELETE FROM media WHERE name=? AND owner=? AND removed IS NOT NULL",
                    params![text(name), text(&item["owner"])],
                )?;
            } else {
                remaining.push(name)
            }
        }
        let state = if remaining.is_empty() {
            "done"
        } else {
            "partial"
        };
        let payload = (!remaining.is_empty()).then(|| json!(remaining).to_string().into_bytes());
        c.execute(
            "UPDATE jobs SET state=?,payload=? WHERE id=?",
            params![state, payload, text(&item["id"])],
        )?;
    }
    Ok(())
}
