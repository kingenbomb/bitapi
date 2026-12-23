use super::*;
use std::collections::HashSet;

fn ids(raw: &Value, max: usize) -> Result<Vec<i64>> {
    let entries = raw
        .as_array()
        .filter(|ids| ids.len() <= max)
        .ok_or_else(|| Error::bad("账号数量超出范围"))?;
    if entries.iter().any(|v| int(v) < 1) {
        return Err(Error::bad("账号 ID 无效"));
    }
    let mut seen = HashSet::new();
    Ok(entries
        .iter()
        .map(int)
        .filter(|id| seen.insert(*id))
        .collect())
}
fn version(row: &Value) -> String {
    let mut obj = row.clone();
    for k in [
        "last_used_at",
        "last_check",
        "updated_at",
        "balance",
        "token",
        "token_exp",
        "last_error",
        "kind",
        "pool_kind",
        "paused",
        "expired",
        "native_auth",
        "ready",
    ] {
        obj.as_object_mut().unwrap().remove(k);
    }
    let mut meta = decode(&row["meta"], json!({}));
    if let Some(m) = meta.as_object_mut() {
        for k in [
            "pool_upstream_usage",
            "pool_gpt_profile",
            "pool_gpt_sync",
            "pool_gpt_reset_credits",
            "pool_test_models",
            "gpt_rate_limits",
            "gpt_sessions",
            "gpt_auto_reset_state",
            "pool_gpt_referrals",
            "pool_gpt_manifest",
        ] {
            m.remove(k);
        }
    }
    obj["meta"] = meta;
    privacy::digest(&obj.to_string())
}
fn kind(row: &Value) -> &'static str {
    if row["kind"] == "apikey" {
        "key"
    } else {
        "account"
    }
}
fn check_kind(row: &Value, expected: &str) -> Result<()> {
    if !matches!(expected, "" | "all") && expected != kind(row) {
        return Err(Error::conflict("选择包含其他资源类型，请重新预览"));
    }
    Ok(())
}
pub(super) fn targets(
    tx: &Connection,
    cx: &Call,
    paginated: bool,
) -> Result<(i64, i64, Vec<Value>)> {
    let input = &cx.body;
    let offset = input["offset"].as_i64().unwrap_or(0);
    if !(0..=i32::MAX as i64).contains(&offset) {
        return Err(Error::bad("分页参数无效"));
    }
    let (offset, limit) = if paginated {
        (offset, 500)
    } else {
        (0, i64::MAX)
    };
    let (total, extent, items) = if !input["ids"].is_null() {
        let selected = ids(&input["ids"], 100000)?;
        let list = json!(selected).to_string();
        let kind = text(&input["filters"]["pool_kind"]);
        let stmt = "FROM json_each(?1) j JOIN accounts a ON a.id=j.value";
        let total = scalar(tx, &format!("SELECT count(*) {stmt}"), [&list])?;
        if !matches!(kind, "" | "all")
            && scalar(
                tx,
                &format!(
                    "SELECT count(*) {stmt} WHERE (CASE WHEN {TYPE}='apikey' THEN 'key' ELSE 'account' END)<>?2"
                ),
                params![list, kind],
            )? > 0
        {
            return Err(Error::conflict("选择包含其他资源类型，请重新预览"));
        }
        let rows = rows(
            tx,
            &format!("SELECT a.*,{TYPE} kind {stmt} ORDER BY j.key LIMIT ?2 OFFSET ?3"),
            params![list, limit, offset],
        )?;
        (total, selected.len() as i64, rows)
    } else {
        let mut request = cx.clone();
        request.q.clear();
        if let Some(filters) = input["filters"].as_object() {
            for (k, v) in filters {
                if v.is_null() {
                    continue;
                }
                if !matches!(
                    k.as_str(),
                    "channel"
                        | "pool_kind"
                        | "account_type"
                        | "status"
                        | "group_id"
                        | "schedulable"
                        | "privacy_mode"
                        | "proxy_id"
                        | "q"
                ) {
                    return Err(Error::bad("筛选项无效，请刷新"));
                }
                request.q.insert(
                    k.clone(),
                    v.as_str().map_or_else(|| v.to_string(), str::to_owned),
                );
            }
        }
        let (sql, mut args) = query(tx, &request, None)?;
        let total = scalar(
            tx,
            &format!("SELECT count(*) FROM ({sql})"),
            params_from_iter(args.iter().map(bind)),
        )?;
        args.push(json!(limit));
        args.push(json!(offset));
        let rows = rows(
            tx,
            &format!("{sql} ORDER BY id DESC LIMIT ? OFFSET ?"),
            params_from_iter(args.iter().map(bind)),
        )?;
        (total, total, rows)
    };
    Ok((total, extent, items))
}
pub(super) fn preview(c: &Connection, cx: &Call) -> Result<Value> {
    let offset = cx.body["offset"].as_i64().unwrap_or(0);
    let tx = c.unchecked_transaction()?;
    let (total, extent, items) = targets(&tx, cx, true)?;
    tx.commit()?;
    let targets=items.iter().map(|r|{
        let name=if text(&r["name"]).is_empty(){&r["identity"]}else{&r["name"]};
        json!({"id":r["id"],"name":name,"channel":r["channel"],"pool_kind":kind(r),"version":version(r)})
    }).collect::<Vec<_>>();
    let next = (offset + 500 < extent).then_some(offset + 500);
    Ok(json!({"targets":targets,"count":total,"truncated":next.is_some(),"next_offset":next}))
}
fn account(c: &Connection, aid: i64) -> Result<Value> {
    let current = one(
        c,
        &format!("SELECT accounts.*,{TYPE} kind FROM accounts WHERE id=?"),
        [aid],
    )?;
    if current.is_null() {
        return Err(Error::missing());
    }
    Ok(current)
}
pub(super) fn duplicate(app: &App, c: &Connection, cx: &Call, aid: i64) -> Result<Value> {
    let row = account(c, aid)?;
    check_kind(&row, text(&cx.body["pool_kind"]))?;
    let meta = decode(&row["meta"], json!({}));
    if kind(&row) != "key" || !meta["shared_by"].is_null() {
        return Err(Error::conflict("只复制站点管理的静态 API Key"));
    }
    let mut payload = json!({"credentials":decode(&row["secret"],json!({})),"note":text(&meta["note"]),"paused":meta["admin_paused"]==true});
    for k in FIELDS {
        payload[k] = row[k].clone()
    }
    payload["group_ids"] = decode(&row["group_ids"], json!([]));
    if meta["model_routes"].is_object() {
        payload["model_routes"] = meta["model_routes"].clone();
    }
    payload["account_type"] = json!("apikey");
    let source = if text(&row["name"]).is_empty() {
        text(&row["identity"])
    } else {
        text(&row["name"])
    };
    payload["name"] = json!(format!(
        "{}（副本）",
        source.chars().take(94).collect::<String>()
    ));
    payload.as_object_mut().unwrap().extend(
        cx.body
            .as_object()
            .ok_or_else(|| Error::bad("无效的账号配置"))?
            .clone(),
    );
    payload["channel"] = row["channel"].clone();
    let new_id = save(c, &payload, None)?;
    let mut data = list(app, c, cx, Some(new_id))?;
    data["ok"] = json!(true);
    Ok(data)
}
pub(super) fn change(c: &Connection, aid: i64, action: &str, b: &Value) -> Result<()> {
    let row = checked(c, aid, b)?;
    match action {
        "pause" | "resume" => {
            save(c, &json!({"paused":action=="pause"}), Some(aid))?;
        }
        "edit" => {
            let changes = &b["changes"];
            if changes.as_object().is_none_or(|m| {
                m.is_empty()
                    || m.keys().any(|k| {
                        !FIELDS.contains(&k.as_str()) && !matches!(k.as_str(), "paused" | "note")
                    })
            }) {
                return Err(Error::bad("请选择可批量修改的字段"));
            }
            save(c, changes, Some(aid))?;
        }
        "reset" | "recover" => {
            if row["channel"] == "gpt" {
                c.execute("UPDATE accounts SET meta=json_set(coalesce(meta,'{}'),'$.gpt_rate_limits',json('{}')) WHERE id=?",[aid])?;
            }
            c.execute("UPDATE accounts SET status='unchecked',temp_until=0,temp_reason='',last_error='',upstream_until=0,upstream_reason='',updated_at=? WHERE id=?",params![now(),aid])?;
        }
        "reset_quota" => {
            c.execute("UPDATE accounts SET quota_reset_at=?1,quota_reset_log_id=coalesce((SELECT max(id) FROM usage_logs WHERE upstream_account_id=?2),0),updated_at=?1 WHERE id=?2",params![now(),aid])?;
        }
        "delete" => {
            if row["channel"] == "gpt"
                && scalar(
                    c,
                    "SELECT count(*) FROM gpt_actions WHERE account_id=? AND state IN ('unknown','running')",
                    [aid],
                )? > 0
            {
                return Err(Error::conflict("此账号仍有待核对的上游操作"));
            }
            let native = row["channel"] == "gpt"
                && (decode(&row["secret"], json!({}))["native"].is_string()
                    || decode(&row["meta"], json!({}))["parent_account_id"].is_i64());
            if native
                && scalar(
                    c,
                    "SELECT count(*) FROM accounts WHERE channel='gpt' AND json_extract(meta,'$.parent_account_id')=?",
                    [aid],
                )? > 0
            {
                return Err(Error::conflict("请先删除关联的 Spark 影子账号"));
            }
            if !decode(&row["meta"], json!({}))["shared_by"].is_null() {
                return Err(Error::bad("不能从号池删除用户贡献的共享账号"));
            }
            // A legacy purge has no per-account preview. Only the reviewed
            // admin batch can retire a managed login without a static Key.
            if !native && kind(&row) != "key" {
                if row["channel"] == "gpt" {
                    return Err(Error::bad("请通过 GPT 授权入口管理此账号"));
                }
                if !b["versions"][aid.to_string()].is_string() {
                    return Err(Error::conflict("删除登录账号前请先预览"));
                }
            }
            c.execute("DELETE FROM pool_test_plans WHERE account_id=?", [aid])?;
            c.execute("DELETE FROM accounts WHERE id=?", [aid])?;
            if native {
                native::rebuild(c)?;
            }
        }
        _ => return Err(Error::bad("该渠道不支持此项上游操作")),
    }
    Ok(())
}
pub(super) fn single(
    app: &App,
    c: &Connection,
    cx: &Call,
    aid: i64,
    action: &str,
) -> Result<Value> {
    if !matches!(action, "recover" | "reset_quota") {
        return Err(Error::bad("该渠道不支持此项上游操作"));
    }
    write(c, |tx| {
        change(tx, aid, action, &cx.body)?;
        let mut data = list(app, tx, cx, Some(aid))?;
        data["ok"] = json!(true);
        Ok(data)
    })
}
pub(crate) async fn bulk(app: &App, call: Arc<Call>) -> Result<Value> {
    let selected = ids(&call.body["ids"], 500)?;
    if selected.is_empty() {
        return Err(Error::bad("没有选中账号"));
    }
    let action = required(&call.body, "action")?;
    let mut results = vec![];
    let mut ok = 0;
    for aid in selected {
        let result = if action == "test" {
            gateway::diagnostics::manual(app, None, Some(aid), &call.body)
                .await
                .and_then(|v| {
                    if v["ok"] == true {
                        Ok(())
                    } else {
                        Err(Error::bad(v["error"].as_str().unwrap_or("测试未通过")))
                    }
                })
        } else {
            let cx = call.clone();
            app.db
                .run(move |c| write(c, |tx| change(tx, aid, text(&cx.body["action"]), &cx.body)))
                .await
        };
        let passed = result.is_ok();
        ok += usize::from(passed);
        let msg = result.err().map_or_else(|| "完成".to_owned(), |e| e.1);
        results.push(json!({"id":aid,"ok":passed,"message":msg}));
    }
    Ok(json!({"ok":true,"action":action,"success":ok,"failed":results.len()-ok,"results":results}))
}
pub(crate) fn checked(c: &Connection, aid: i64, b: &Value) -> Result<Value> {
    let row = account(c, aid)?;
    check_kind(&row, text(&b["pool_kind"]))?;
    if let Some(hash) = b["versions"].get(aid.to_string())
        && hash != &version(&row)
    {
        return Err(Error::conflict("账号在预览后发生变化，请重新预览"));
    }
    Ok(row)
}
