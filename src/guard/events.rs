use super::*;
use crate::storage::params_from_iter;
use rusqlite::types::Value as Sql;

fn filter(input: &Value, ids: &[Value]) -> Result<(String, Vec<Sql>)> {
    let mut sql = String::from(" WHERE expires>?");
    let mut args = vec![Sql::Integer(now())];
    for (name, clause) in [
        ("uid", "uid=?"),
        ("gid", "gid=?"),
        ("key_id", "key_id=?"),
        ("start", "at>=?"),
        ("end", "at<=?"),
    ] {
        let v = &input[name];
        if v.is_null() {
            continue;
        }
        let n = v
            .as_i64()
            .or_else(|| text(v).parse().ok())
            .filter(|v| *v >= 0)
            .ok_or_else(|| Error::bad("审计筛选条件无效"))?;
        sql.push_str(" AND ");
        sql.push_str(clause);
        args.push(Sql::Integer(n));
    }
    for k in ["decision", "risk", "endpoint", "q"] {
        if input[k].is_null() {
            continue;
        }
        let value = input[k]
            .as_str()
            .filter(|v| !v.is_empty() && v.chars().count() <= 256)
            .ok_or_else(|| Error::bad("筛选条件无效"))?;
        if k == "q" {
            sql.push_str(
                " AND (instr(rid,?)>0 OR instr(digest,?)>0 OR instr(model,?)>0 OR instr(meta,?)>0)",
            );
            args.extend(vec![Sql::Text(value.into()); 4]);
        } else {
            sql.push_str(&format!(" AND {k}=?"));
            args.push(Sql::Text(value.into()));
        }
    }
    if !ids.is_empty() {
        if ids.len() > 20 || ids.iter().any(|v| int(v) < 1) {
            return Err(Error::bad("事件 ID 无效"));
        }
        sql.push_str(&format!(" AND id IN ({})", vec!["?"; ids.len()].join(",")));
        args.extend(ids.iter().map(bind));
    }
    Ok((sql, args))
}
fn list(app: &App, c: &Connection, cx: &Call) -> Result<Value> {
    let (sql, mut args) = filter(&json!(cx.q), &[])?;
    let (mut items,total)=app.vault.run(|v|{
        let count=scalar(v,&format!("SELECT count(*) FROM guard_events{sql}"),params_from_iter(args.iter()))?;
        args.push(Sql::Integer(cx.n("offset",0).max(0)));
        let items=rows(v,&format!("SELECT id,at,uid,gid,key_id,endpoint,model,rid,digest,decision,risk,meta,owner FROM guard_events{sql} ORDER BY id DESC LIMIT 20 OFFSET ?"),params_from_iter(args.iter()))?;
        Ok((items,count))
    })?;
    for item in &mut items {
        item["meta"] = decode(&item["meta"], json!({}));
        let account=one(c,"SELECT u.id,u.created_at,u.aff_code,u.display_name,u.email,k.name key_name FROM users u
        LEFT JOIN api_keys k ON k.user_id=u.id AND k.id=? WHERE u.id=?",params![item["key_id"].as_i64(),int(&item["uid"])])?;
        if !account.is_null() && identity(&account) == item["owner"] {
            item["name"] = account["display_name"].clone();
            item["email"] = account["email"].clone();
            item["key_name"] = account["key_name"].clone();
        }
        item.as_object_mut().unwrap().remove("owner");
    }
    Ok(json!({"items":items,"total":total}))
}
fn detail(app: &App, v: &Connection, owner: &str, id: i64) -> Result<Value> {
    let row = one(
        v,
        "SELECT CAST(prompt AS TEXT) prompt,meta FROM guard_events WHERE id=? AND expires>?",
        params![id, now()],
    )?;
    if row.is_null() {
        return Err(Error::missing());
    }
    let prompt = verification::cipher(app, CIPHER)
        .decrypt(text(&row["prompt"]))
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .ok_or_else(|| Error::conflict("事件无法解密，请核对站点密钥"))?;
    privacy::log(v, owner, "guard_detail", &id.to_string())?;
    Ok(json!({"prompt":prompt,"meta":decode(&row["meta"],json!({}))}))
}
fn delete(tx: &Connection, owner: &str, input: &Value) -> Result<Value> {
    let filters = &input["filters"];
    if filters.as_object().is_none_or(|m| {
        m.keys().any(|k| {
            !matches!(
                k.as_str(),
                "uid" | "gid" | "key_id" | "start" | "end" | "decision" | "risk" | "endpoint" | "q"
            )
        })
    }) {
        return Err(Error::bad("筛选条件无效"));
    }
    let ids = input["ids"]
        .as_array()
        .ok_or_else(|| Error::bad("缺少事件 ID 列表"))?;
    let (sql, mut args) = filter(filters, ids)?;
    let scope = json!([filters, ids]).to_string();
    if input["preview_id"].is_null() {
        let count = one(
            tx,
            &format!("SELECT count(*) n,coalesce(max(id),0) high FROM guard_events{sql}"),
            params_from_iter(args.iter()),
        )?;
        let token = auth::random(24);
        let expires = now() + 300;
        privacy::store_approval(
            tx,
            &token,
            owner,
            expires,
            "guard",
            &scope,
            &count["high"].to_string(),
        )?;
        return Ok(
            json!({"count":count["n"],"high":count["high"],"preview_id":token,"expires":expires}),
        );
    }
    let token = required(input, "preview_id")?;
    let approval = one(
        tx,
        "SELECT targets FROM approvals WHERE token=? AND owner=? AND operation='guard' AND scope=? AND expires>?",
        params![token, owner, scope, now()],
    )?;
    let high = text(&approval["targets"])
        .parse::<i64>()
        .map_err(|_| Error::conflict("筛选条件已变化或确认已过期，请重新预览"))?;
    args.push(Sql::Integer(high));
    let deleted = tx.execute(
        &format!("DELETE FROM guard_events{sql} AND id<=?"),
        params_from_iter(args.iter()),
    )?;
    tx.execute("DELETE FROM approvals WHERE token=?", [token])?;
    privacy::log(tx, owner, "guard_delete", &deleted.to_string())?;
    Ok(json!({"deleted":deleted}))
}
pub(super) fn handle(
    app: &App,
    c: &Connection,
    cx: &Call,
    uid: i64,
    path: &[&str],
) -> Result<Value> {
    let owner = identity(&one(
        c,
        "SELECT id,created_at,aff_code FROM users WHERE id=?",
        [uid],
    )?);
    match (cx.method.as_str(), path) {
        ("GET", ["events"]) => list(app, c, cx),
        ("GET", ["events", id]) => app.vault.run(|v| {
            write(v, |tx| {
                detail(app, tx, &owner, id.parse().map_err(|_| Error::missing())?)
            })
        }),
        ("POST", ["delete"]) => app.vault.accounted(|v, usage| {
            let result = write(v, |tx| delete(tx, &owner, &cx.body))?;
            if int(&result["deleted"]) > 0 {
                usage.invalidate(privacy::Bucket::GuardEvent);
            }
            Ok(result)
        }),
        _ => Err(Error::missing()),
    }
}
