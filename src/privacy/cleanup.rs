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
    let token = crate::identifiers::random(24);
    let expires = now() + 600;
    store_approval(
        tx,
        &token,
        &proof(user),
        expires,
        op,
        &scope.to_string(),
        &targets.to_string(),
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
    pending_files(c, |name| media_file(app, name))
}

fn pending_files(c: &Connection, resolve: impl Fn(&str) -> Result<PathBuf>) -> Result<()> {
    use rusqlite::types::ValueRef;

    // Decode each blob separately. A corrupt task must not abort the whole sweep
    // (PostgreSQL can reject invalid UTF-8 before returning any rows).
    let mut jobs = vec![];
    {
        let mut stmt = c.prepare_cached(
            "SELECT id,owner,payload FROM jobs WHERE kind='clean' AND state IN ('cleaning','partial')",
        )?;
        let mut data = stmt.query([])?;
        while let Some(row) = data.next_row()? {
            let targets = match row.get_ref(2)? {
                ValueRef::Blob(raw) | ValueRef::Text(raw) => {
                    serde_json::from_slice::<Vec<String>>(raw).ok()
                }
                _ => None,
            };
            jobs.push((row.get::<String>(0)?, row.get::<String>(1)?, targets));
        }
    }
    for (id, owner, targets) in jobs {
        let Some(targets) = targets else {
            c.execute(
                "UPDATE jobs SET state='partial' WHERE id=? AND state='cleaning'",
                [id],
            )?;
            continue;
        };
        let mut remaining = vec![];
        for name in &targets {
            let registered = scalar(
                c,
                "SELECT count(*) FROM media WHERE name=? AND owner=? AND removed>=0",
                params![name, owner],
            )?;
            if registered != 1 {
                continue;
            }
            if let Ok(path) = resolve(name)
                && match std::fs::remove_file(path) {
                    Ok(()) => true,
                    Err(e) => e.kind() == std::io::ErrorKind::NotFound,
                }
            {
                c.execute(
                    "DELETE FROM media WHERE name=? AND owner=? AND removed>=0",
                    params![name, owner],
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
            params![state, payload, id],
        )?;
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn invalid_cleanup_payload_is_isolated_and_active_media_is_untouched() -> Result<()> {
    let c = Connection::open_in_memory()?;
    c.execute_batch(schema::PRIVACY)?;
    c.execute_batch(
        "INSERT INTO jobs(id,owner,kind,state,created,expires,items,proof,payload) VALUES
            ('a','one','clean','cleaning',0,0,'{}','',X'FF'),
            ('b','one','clean','cleaning',0,0,'{}','',CAST('[\"writing\",\"live\",\"other\",\"gone\"]' AS BLOB));
         INSERT INTO media(name,owner,expires,size,removed) VALUES
            ('writing','one',1,1,-1), ('live','one',1,1,NULL), ('other','two',1,1,1), ('gone','one',1,1,1);"
    )?;
    let dir = tempfile::tempdir().unwrap();
    write(&c, |tx| {
        pending_files(tx, |name| {
            assert_eq!(name, "gone");
            Ok(dir.path().join(name))
        })
    })?;
    assert_eq!(
        scalar(
            &c,
            "SELECT count(*) FROM jobs WHERE id='a' AND state='partial' AND payload=X'FF'",
            []
        )?,
        1
    );
    assert_eq!(
        scalar(
            &c,
            "SELECT count(*) FROM jobs WHERE id='b' AND state='done' AND payload IS NULL",
            []
        )?,
        1
    );
    assert_eq!(scalar(&c, "SELECT count(*) FROM media", [])?, 3);
    Ok(())
}
