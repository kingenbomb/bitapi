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
        let items=rows(v,&format!("SELECT id,at,expires,uid,gid,key_id,endpoint,model,rid,digest,decision,risk,meta,owner FROM guard_events{sql} ORDER BY id DESC LIMIT 20 OFFSET ?"),params_from_iter(args.iter()))?;
        Ok((items,count))
    })?;
    annotate(c, &mut items)?;
    Ok(json!({"items":items,"total":total}))
}

fn annotate(c: &Connection, items: &mut [Value]) -> Result<()> {
    if items.is_empty() {
        return Ok(());
    }
    // Only send distinct ID pairs to the business database. The owner proof
    // stays local and must match each event, even for a repeated pair.
    let pair = |item: &Value| (int(&item["uid"]), item["key_id"].as_i64());
    let mut accounts: HashMap<_, _> = items.iter().map(|item| (pair(item), None)).collect();
    let values = vec!["(CAST(? AS BIGINT),CAST(? AS BIGINT))"; accounts.len()].join(",");
    for account in rows(
        c,
        &format!(
            "WITH page(uid,key_id) AS (VALUES {values})
             SELECT p.key_id,u.id,u.created_at,u.aff_code,u.display_name,u.email,k.name key_name
             FROM page p JOIN users u ON u.id=p.uid
             LEFT JOIN api_keys k ON k.user_id=u.id AND k.id=p.key_id"
        ),
        params_from_iter(accounts.keys().flat_map(|&(uid, key)| [Some(uid), key])),
    )? {
        let id = (int(&account["id"]), account["key_id"].as_i64());
        accounts.insert(id, Some((identity(&account), account)));
    }
    for item in items {
        item["meta"] = decode(&item["meta"], json!({}));
        if let Some((owner, account)) = &accounts[&pair(item)]
            && item["owner"] == owner.as_str()
        {
            item["name"] = account["display_name"].clone();
            item["email"] = account["email"].clone();
            item["key_name"] = account["key_name"].clone();
        }
        item.as_object_mut().unwrap().remove("owner");
    }
    Ok(())
}
fn detail(v: &Connection, owner: &str, id: i64) -> Result<Value> {
    let row = one(
        v,
        "SELECT meta,expires FROM guard_events WHERE id=? AND expires>?",
        params![id, now()],
    )?;
    if row.is_null() {
        return Err(Error::missing());
    }
    privacy::log(v, owner, "guard_detail", &id.to_string())?;
    Ok(json!({"expires":row["expires"],"meta":decode(&row["meta"],json!({}))}))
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
        let token = crate::identifiers::random(24);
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
    if cx.method == "GET" && path == ["events"] {
        return list(app, c, cx);
    }
    let owner = identity(&one(
        c,
        "SELECT id,created_at,aff_code FROM users WHERE id=?",
        [uid],
    )?);
    match (cx.method.as_str(), path) {
        ("GET", ["events", id]) => app.vault.run(|v| {
            write(v, |tx| {
                detail(tx, &owner, id.parse().map_err(|_| Error::missing())?)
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

#[test]
fn event_labels_match_each_owner_and_key_without_dropping_history() -> Result<()> {
    let c = Connection::open_in_memory()?;
    c.execute_batch(include_str!("../schema.sql"))?;
    c.execute_batch(
        "INSERT INTO users(id,email,password_hash,aff_code,created_at) VALUES
           (1,'a@example.org','mock','one',7),(2,'b@example.org','mock','two',8);
         INSERT INTO api_keys(id,user_id,key,name) VALUES
           (9007199254740992,1,'mock-a','first'),(9007199254740993,1,'mock-b','second'),
           (3,2,'mock-c','other');",
    )?;
    let owner = identity(&json!({"id":1,"created_at":7,"aff_code":"one"}));
    let mut events = [
        json!({"uid":1,"key_id":9007199254740993_i64,"owner":owner}),
        json!({"uid":1,"key_id":9007199254740993_i64,"owner":"previous"}),
        json!({"uid":1,"key_id":3,"owner":owner}),
        json!({"uid":1,"key_id":null,"owner":owner}),
        json!({"uid":4,"owner":owner}),
    ];
    annotate(&c, &mut events)?;
    assert_eq!(events[0]["key_name"], "second");
    for i in [1, 4] {
        assert!(events[i].get("email").is_none());
        assert!(events[i].get("key_name").is_none());
    }
    for i in [2, 3] {
        assert_eq!(events[i]["email"], "a@example.org");
        assert_eq!(events[i].get("key_name"), Some(&Value::Null));
    }
    assert!(events.iter().all(|e| e.get("owner").is_none()));
    Ok(())
}
