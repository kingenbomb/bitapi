//! A change request records the statement it was based on. Approval checks
//! it again under the write lock before touching funds or subscription rights.
use crate::storage::Connection;
use crate::{db::*, *};
use rusqlite::params;
use sha2::{Digest, Sha256};

fn can_apply(c: &Connection, actor: i64) -> Result<()> {
    let u = one(
        c,
        "SELECT id,status,role FROM users WHERE id=? AND status='active'",
        [actor],
    )?;
    if u.is_null() {
        return Err(Error::forbidden("申请人已停用"));
    }
    staff::require(c, &u, &["finance", "amounts", "funds", "fund_request"])
}
pub fn version(c: &Connection, uid: i64, actor: i64) -> Result<String> {
    Ok(snapshot(c, uid, actor)?.0)
}
fn snapshot(c: &Connection, uid: i64, actor: i64) -> Result<(String, Value)> {
    let u = one(
        c,
        "SELECT u.status,u.role,u.balance,a.status actor_status,a.role actor_role,
        (SELECT max(id) FROM credit_ledger WHERE user_id=u.id) last_credit,
        (SELECT count(*) FROM wallet_changes WHERE user_id=u.id AND state='approved') approvals
        FROM users u,users a WHERE u.id=? AND a.id=?",
        params![uid, actor],
    )?;
    if u.is_null() {
        return Err(Error::missing());
    }
    let identity = json!([
        uid,
        u["status"],
        u["role"],
        u["balance"],
        actor,
        u["actor_status"],
        u["actor_role"],
        u["last_credit"],
        u["approvals"]
    ]);
    let rev = staff::access(c, actor)?["revision"].clone();
    let f = wallet::funds(c, uid)?;
    // The order and the integer zeroes below match the existing compact wallet
    // version encoding so a pending review can be checked across server versions.
    let mut fields = vec![];
    for key in [
        "balance",
        "frozen",
        "manual_frozen",
        "after_sales",
        "gifts",
        "debt",
        "cash",
        "reserved",
        "gift_reserved",
        "available",
        "gift_available",
    ] {
        let v = &f[key];
        let value = if num(v) == 0. && key != "cash" {
            "0".to_string()
        } else {
            v.to_string()
        };
        fields.push(format!("\"{key}\":{value}"));
    }
    let digest = format!(
        "{:x}",
        Sha256::digest(format!("[{identity},{rev},{{{}}}]", fields.join(",")))
    );
    Ok((digest, f))
}
fn check(c: &Connection, uid: i64, actor: i64, row: &Value) -> Result<()> {
    if uid == actor {
        return Err(Error::forbidden("不能为自己申请资金变动"));
    }
    let (version, f) = snapshot(c, uid, actor)?;
    if row["version"] != version {
        return Err(Error::conflict("资金或申请人权限已变化，请刷新后重新申请"));
    }
    let amount = row["amount"]
        .as_f64()
        .ok_or_else(|| Error::bad("金额无效"))?;
    let action = required(row, "action")?;
    let model = text(&row["model"]);
    if !matches!(
        action,
        "freeze" | "unfreeze" | "adjust" | "grant" | "compensate" | "gift_plan"
    ) {
        return Err(Error::bad("无效的申请类型"));
    }
    if action != "grant" && (!row["model"].is_null() || !row["expires_at"].is_null()) {
        return Err(Error::conflict("仅赠款支持模型范围和有效期"));
    }
    if action == "gift_plan" {
        if amount != 0. {
            return Err(Error::conflict("赠送订阅不能设置金额"));
        }
        return Ok(());
    }
    if amount == 0. || amount < 0. && action != "adjust" {
        return Err(Error::conflict("只有调账可提交负数，金额不能为零"));
    }
    if action == "grant" {
        if !(now() + 1..=253402300799).contains(&int(&row["expires_at"])) {
            return Err(Error::conflict("请指定未来的截止时间"));
        }
        if !row["model"].is_null()
            && (model.is_empty()
                || model.chars().count() > 200
                || !channels::load(c)?.iter().any(|r| {
                    r["disabled"] == false
                        && api_fields::has(&r["models"], model)
                        && !api_fields::has(&r["paused_models"], model)
                }))
        {
            return Err(Error::conflict("请填写已启用的模型 ID"));
        }
    }
    if action == "unfreeze" && amount > num(&f["manual_frozen"]) + 1e-12 {
        return Err(Error::conflict("解冻金额超过已冻结金额"));
    }
    if (action == "freeze" || amount < 0.) && amount.abs() > num(&f["available"]) + 1e-12 {
        return Err(Error::conflict("可用余额不足"));
    }
    Ok(())
}
fn note<'a>(b: &'a Value, k: &str) -> Result<&'a str> {
    let s = required(b, k)?;
    if s.chars().count() > 300 {
        return Err(Error::bad("说明过长"));
    }
    Ok(s)
}
fn event(c: &Connection, uid: i64, actor: i64, id: i64, label: &str) -> Result<()> {
    c.execute(
        "INSERT INTO personal_events(user_id,actor_id,action,item,at) VALUES(?,?,?,?,?)",
        params![uid, actor, label, format!("申请 #{id}"), now()],
    )?;
    Ok(())
}
pub fn submit(c: &Connection, actor: i64, b: &Value) -> Result<Value> {
    let uid = crate::api_fields::record_id(&b["target_id"]).unwrap_or(0);
    let reason = note(b, "reason")?;
    if uid <= 0 {
        return Err(Error::bad("账户无效"));
    }
    can_apply(c, actor)?;
    wallet::expire(c, Some(uid))?;
    write(c, |tx| {
        can_apply(tx, actor)?;
        check(tx, uid, actor, b)?;
        let gift = b["action"] == "gift_plan";
        if gift {
            checkout::version(tx, int(&b["version_id"]), "product")?;
            if !b["starts_at"].is_null()
                && !(now() + 1..=253402300799).contains(&int(&b["starts_at"]))
            {
                return Err(Error::conflict("计划生效时间必须在未来"));
            }
        } else if !b["version_id"].is_null() || !b["starts_at"].is_null() {
            return Err(Error::conflict("仅赠送订阅可指定销售版本和生效时间"));
        }
        tx.execute("INSERT INTO wallet_changes(user_id,actor,action,amount,reason,expires_at,model,version,created_at) VALUES(?,?,?,?,?,?,?,?,?)",
            params![uid,actor,text(&b["action"]),num(&b["amount"]),reason,b["expires_at"].as_i64(),b["model"].as_str(),text(&b["version"]),now()])?;
        let id = tx.last_insert_rowid();
        if gift {
            tx.execute(
                "INSERT INTO subscription_gifts(change_id,version_id,starts_at) VALUES(?,?,?)",
                params![id, int(&b["version_id"]), b["starts_at"].as_i64()],
            )?;
        }
        event(tx, uid, actor, id, "提交资金申请")?;
        Ok(json!({"id":id,"state":"pending"}))
    })
}
fn gift_plan(c: &Connection, uid: i64, id: i64) -> Result<()> {
    let gift = one(
        c,
        "SELECT version_id,starts_at FROM subscription_gifts WHERE change_id=?",
        [id],
    )?;
    let vid = int(&gift["version_id"]);
    let p = checkout::version(c, vid, "product")?;
    let spec = &p["spec"];
    let at = now();
    let starts = gift["starts_at"].as_i64().unwrap_or(at);
    if starts < at || starts < int(&spec["service"]["effective_at"]) {
        return Err(Error::conflict("请核对赠送时间和权益生效时间"));
    }
    let end = subscriptions::boundary(starts, int(&spec["months"]))?;
    let family = required(spec, "family")?;
    subscriptions::vacant(c, uid, family, starts, end, None)?;
    c.execute(
        "INSERT INTO customer_subscriptions(user_id,family) VALUES(?,?)",
        params![uid, family],
    )?;
    let sid = c.last_insert_rowid();
    c.execute("INSERT INTO subscription_periods(subscription_id,version_id,anchor,starts_at,ends_at,origin,business_key,paid,created_at)
        VALUES(?1,?2,?3,?3,?4,'gift',?5,0,?6)",params![sid,vid,starts,end,format!("gift:{id}"),at])?;
    c.execute(
        "UPDATE customer_subscriptions SET current_period=? WHERE id=?",
        params![c.last_insert_rowid(), sid],
    )?;
    Ok(())
}
pub fn decide(c: &Connection, reviewer: i64, id: i64, b: &Value) -> Result<Value> {
    let approve = b["approve"]
        .as_bool()
        .ok_or_else(|| Error::bad("请选择复核结果"))?;
    let decision = note(b, "note")?;
    write(c, |tx| {
        let row = one(
            tx,
            "SELECT * FROM wallet_changes WHERE id=? AND state='pending'",
            [id],
        )?;
        if row.is_null() {
            return Err(Error::conflict("申请已处理或不存在"));
        }
        let actor = int(&row["actor"]);
        let uid = int(&row["user_id"]);
        if reviewer == actor || reviewer == uid {
            return Err(Error::forbidden("申请人、账户持有人不能复核自己的申请"));
        }
        let mut entry = None;
        if approve {
            can_apply(tx, actor).map_err(|_| Error::conflict("申请人已失去权限"))?;
            check(tx, uid, actor, &row)?;
            let action = text(&row["action"]);
            match action {
                "freeze" | "unfreeze" => (),
                "gift_plan" => gift_plan(tx, uid, id)?,
                _ => {
                    let amount = num(&row["amount"]);
                    let ledger = wallet::credit(
                        tx,
                        uid,
                        amount,
                        action,
                        &format!("wallet-change:{id}"),
                        json!({"change_id":id,"actor":actor,"reviewer":reviewer,"reason":row["reason"]}),
                    )?;
                    if action == "grant" {
                        tx.execute("INSERT INTO wallet_grants(user_id,amount,remaining,model,expires_at,reason,ledger_id)
                        VALUES(?1,?2,?2,?3,?4,?5,?6)",params![uid,amount,row["model"].as_str(),int(&row["expires_at"]),text(&row["reason"]),ledger])?;
                    }
                    entry = Some(ledger);
                }
            }
        }
        let state = if approve { "approved" } else { "rejected" };
        tx.execute("UPDATE wallet_changes SET state=?,reviewer=?,decision=?,reviewed_at=?,ledger_id=? WHERE id=?",
            params![state,reviewer,decision,now(),entry,id])?;
        event(
            tx,
            uid,
            reviewer,
            id,
            if approve {
                "通过资金申请"
            } else {
                "驳回资金申请"
            },
        )?;
        Ok(json!({"state":state}))
    })
}
