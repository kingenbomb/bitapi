//! Refund intent, the local payment receipt and final accounting each have a
//! separate transaction. A query never manufactures a missing receipt.
use super::*;
use crate::principal::{dec, down};
use rust_decimal::{Decimal, prelude::ToPrimitive};

fn to_f64(n: Decimal) -> Result<f64> {
    n.to_f64().ok_or_else(Error::internal)
}
fn amount(b: &Value) -> Result<Decimal> {
    let n = dec(&b["amount"])?;
    if n <= Decimal::ZERO || n != down(n) || n >= Decimal::from(1_000_000_000_000_i64) {
        return Err(Error::conflict("金额须为正数，最多八位小数"));
    }
    Ok(n)
}
fn use_mock(c: &Connection) -> Result<bool> {
    let list = setting(c, "payment_providers", json!(opt("PAYMENT_PROVIDERS", "")))?;
    Ok(api_fields::has(&list, "mock") || text(&list).split(',').any(|s| s.trim() == "mock"))
}
fn plan(c: &Connection, r: &Value, mut n: Decimal, freeze: bool) -> Result<()> {
    let uid = int(&r["user_id"]);
    let cid = int(&r["id"]);
    let evidence = decode(&r["evidence"], json!({}));
    if evidence["requested"].is_number() && n > dec(&evidence["requested"])? {
        return Err(Error::conflict("超过客户申请金额"));
    }
    let basis = principal::facts(c, uid)?;
    if basis["verified_history"] != true || n > dec(&basis["refundable"])? {
        return Err(Error::conflict("可退本金不足或缺少连续凭据"));
    }
    let mark = scalar(
        c,
        "SELECT coalesce(max(id),0) FROM credit_ledger WHERE user_id=?",
        [uid],
    )?;
    for order in basis["items"].as_array().unwrap().iter().rev() {
        if !r["order_no"].is_null() && order["out_trade_no"] != r["order_no"] {
            continue;
        }
        let part = n.min(dec(&order["refundable"])?);
        if part.is_zero() {
            continue;
        }
        if freeze {
            if order["provider"] != "mock" || !use_mock(c)? {
                return Err(Error::conflict(
                    "仅支持已启用的模拟支付原路退款，其他渠道不会冻结本金",
                ));
            }
            let oid = int(&order["id"]);
            c.execute("INSERT INTO service_locks(case_id,order_id,user_id,kind,amount,unit,paid,locked,start_ledger,state,execution)
                VALUES(?1,?2,?3,'refund',?4,'USD',?4,?4,?5,'locked',?6)",params![cid,oid,uid,to_f64(part)?,mark,format!("AS-{cid}-{oid}")])?;
        }
        n -= part;
        if n.is_zero() {
            return Ok(());
        }
    }
    Err(Error::conflict("原单可退余额不足"))
}
fn dispute(
    c: &Connection,
    a: &Access,
    r: &Value,
    b: &Value,
    action: &str,
    note: &str,
) -> Result<&'static str> {
    let cid = int(&r["id"]);
    let uid = int(&r["user_id"]);
    let mut n = 0.0;
    let mut ledger = None;
    if action == "correct" {
        let rid = required(r, "request_id")?;
        let evidence = request_evidence(c, uid, rid, true)?;
        if evidence != decode(&r["evidence"], json!({})) || !evidence["hold_id"].is_i64() {
            return Err(Error::conflict("原结算凭据缺失或发生变化"));
        }
        let sub = evidence["pricing"]["policy"] == "subscription";
        let ceiling = if sub {
            dec(&evidence["actual_cost"])?
        } else {
            dec(&evidence["debit"])? - dec(&evidence["gift"])?
        };
        let requested = amount(b)?;
        if requested > ceiling {
            return Err(Error::conflict("超过实际扣费的非赠款部分或套餐消耗"));
        }
        n = to_f64(requested)?;
        let id = int(&evidence["id"]);
        if !sub {
            if !evidence["ledger_id"].is_i64() {
                return Err(Error::conflict("原扣费流水缺失"));
            }
            ledger = Some(wallet::credit(
                c,
                uid,
                n,
                "usage_correction",
                &format!("usage-correct:{id}"),
                json!({"case_id":cid,"request_id":rid,"original":evidence["ledger_id"]}),
            )?);
        }
        c.execute("INSERT INTO usage_adjustments(usage_id,case_id,amount,ledger_id,hold_id) VALUES(?,?,?,?,?)",params![id,cid,n,ledger,int(&evidence["hold_id"])])?;
    }
    c.execute("INSERT INTO service_decisions(case_id,maker,policy,amount,reason,reviewer,decision,reviewed_at,ledger_id)
        VALUES(?,?,'usage',?,?,?,?,?,?)",params![cid,int(&r["creator"]),n,note,a.actor,action,now(),ledger])?;
    Ok(if action == "correct" {
        "corrected"
    } else {
        "rejected"
    })
}
pub(super) fn decide(c: &Connection, a: &Access, r: &Value, b: &Value) -> Result<Value> {
    let action = required(b, "action")?;
    let note = field(b, "note", 3000)?;
    let cid = int(&r["id"]);
    if note.is_empty() || !b["file"].is_null() {
        return Err(Error::conflict("请填写处理依据，附件通过回复或备注提交"));
    }
    let mut details = json!({});
    let state = if r["kind"] == "dispute" {
        dispute(c, a, r, b, action, note)?
    } else {
        let d = one(c, "SELECT * FROM service_decisions WHERE case_id=?", [cid])?;
        match action {
            "withdraw" => "working",
            "draft" => {
                let policy = required(b, "policy")?;
                if !matches!(
                    policy,
                    "unused" | "duplicate" | "unauthorized" | "failure" | "platform" | "contract"
                ) {
                    return Err(Error::bad("请选择退款依据"));
                }
                let n = amount(b)?;
                plan(c, r, n, false)?;
                c.execute("INSERT INTO service_decisions(case_id,maker,policy,amount,reason) VALUES(?,?,?,?,?)
                    ON CONFLICT(case_id) DO UPDATE SET maker=excluded.maker,policy=excluded.policy,amount=excluded.amount,reason=excluded.reason",
                    params![cid,a.actor,policy,to_f64(n)?,note])?;
                details = json!({"amount":b["amount"],"policy":policy});
                "draft"
            }
            "submit" => {
                plan(c, r, amount(&d)?, true)?;
                "review"
            }
            "approve" | "reject" => {
                let approved = action == "approve";
                if approved {
                    let maker = actor_row(c, int(&d["maker"]))?;
                    staff::require(c, &maker, &["desk", "prepare_case", "amounts", "care"])?;
                    if num(&wallet::funds(c, int(&r["user_id"]))?["debt"]) > 1e-12 {
                        return Err(Error::conflict("账户出现欠费，请先核对"));
                    }
                } else {
                    c.execute("UPDATE service_locks SET state='released',end_ledger=(SELECT coalesce(max(id),0) FROM credit_ledger WHERE user_id=service_locks.user_id)
                        WHERE case_id=? AND state='locked'",[cid])?;
                }
                c.execute("UPDATE service_decisions SET reviewer=?,decision=?,reviewed_at=? WHERE case_id=?",params![a.actor,action,now(),cid])?;
                if approved { "approved" } else { "rejected" }
            }
            _ => return Err(Error::missing()),
        }
    };
    emit(
        c,
        a,
        r,
        Message {
            action,
            note,
            state,
            private: matches!(action, "draft" | "withdraw"),
            file: &Value::Null,
            details,
        },
    )?;
    Ok(json!({"id":cid}))
}
fn recover(c: &Connection, line: &Value) -> Result<()> {
    let oid = int(&line["order_id"]);
    let cid = int(&line["case_id"]);
    let row=one(c,"SELECT *, (SELECT sum(amount) FROM service_locks WHERE order_id=?1 AND state='settled') backed,
        (SELECT sum(amount) FROM rebate_recoveries WHERE order_id=?1) prior FROM order_rebates WHERE order_id=?1 AND refund_ref IS NULL",[oid])?;
    if row.is_null() {
        return Ok(());
    }
    let backed = dec(&row["backed"])?;
    let original = dec(&line["original"])?;
    if original <= Decimal::ZERO {
        return Err(Error::conflict("原订单金额无效"));
    }
    let full = backed >= original - Decimal::new(1, 8);
    let reward = dec(&row["amount"])?;
    let reversed = if full {
        reward
    } else {
        down(reward * backed / original)
    } - dec(&row["prior"])?;
    let mut ledger = None;
    if reversed > Decimal::ZERO {
        if row["ledger_id"].is_i64() {
            ledger = Some(wallet::credit(
                c,
                int(&row["owner"]),
                -to_f64(reversed)?,
                "rebate_reversal",
                &format!("rebate-return:{cid}:{oid}"),
                json!({"order_id":oid,"original":row["ledger_id"],"case_id":cid}),
            )?);
        }
        c.execute(
            "INSERT INTO rebate_recoveries(order_id,case_id,amount,ledger_id) VALUES(?,?,?,?)",
            params![oid, cid, to_f64(reversed)?, ledger],
        )?;
    }
    if full {
        c.execute("UPDATE order_rebates SET refund_ref=?,reversed_at=?,reversal_ledger=? WHERE order_id=?",params![text(&line["execution"]),now(),ledger,oid])?;
    }
    Ok(())
}
fn locked(c: &Connection, cid: i64) -> Result<Vec<Value>> {
    rows(c,"SELECT l.*,o.out_trade_no,o.provider,o.payment_trade_no,o.pay_merchant_id,o.amount original FROM service_locks l
        JOIN orders o ON l.order_id=o.id AND l.user_id=o.user_id WHERE l.case_id=? AND l.state='locked' ORDER BY l.order_id",[cid])
}
fn expected(line: &Value) -> Value {
    json!({"execution":line["execution"],"order":line["out_trade_no"],"channel_trade":line["payment_trade_no"],
        "merchant":line["pay_merchant_id"],"paid":line["paid"],"unit":line["unit"],"receipt":format!("MOCK-RETURN-{}",text(&line["execution"]))})
}
fn settle(c: &Connection, line: &Value, receipt: &str) -> Result<()> {
    let execution = required(line, "execution")?;
    let id = wallet::credit(
        c,
        int(&line["user_id"]),
        -num(&line["amount"]),
        required(line, "kind")?,
        &format!("return:{execution}"),
        json!({"case_id":line["case_id"],"order_id":line["order_id"],"out_trade_no":line["out_trade_no"],"receipt":receipt,"unit":line["unit"],"paid":line["paid"]}),
    )?;
    if c.execute("UPDATE service_locks SET state='settled',receipt=?,ledger_id=? WHERE execution=? AND state='locked'",params![receipt,id,execution])?!=1{
        return Err(Error::conflict("该退款已结算"));
    }
    recover(c, line)
}
pub(super) fn execute(c: &Connection, uid: i64, cid: i64, b: &Value) -> Result<Value> {
    let action = required(b, "action")?;
    let query = action == "query";
    let lines = checked(c, uid, true, cid, action, |tx, a, r| {
        if r["kind"] != "refund" || !api_fields::has(&a.rights, "execute_case") {
            return Err(denied());
        }
        if r["state"] == "refunded" {
            return Ok(vec![]);
        }
        if !b["file"].is_null()
            || r["revision"] != b["revision"]
            || !a.actions(tx, &r)?.contains(&action)
        {
            return Err(Error::conflict("请核对案件版本、执行人与复核人"));
        }
        let note = field(b, "note", 3000)?;
        if note.is_empty() {
            return Err(Error::bad("请填写执行依据"));
        }
        let lines = locked(tx, cid)?;
        if lines.is_empty()
            || !use_mock(tx)?
            || lines.iter().any(|v| {
                v["provider"] != "mock"
                    || v["pay_merchant_id"] != "mock"
                    || v["payment_trade_no"] != format!("MOCK-{}", text(&v["out_trade_no"]))
                    || v["kind"] != "refund"
                    || v["user_id"] != r["user_id"]
            })
        {
            return Err(Error::conflict("仅支持已启用的本地模拟原路退款"));
        }
        if !query {
            if num(&wallet::funds(tx, int(&r["user_id"]))?["debt"]) > 1e-12 {
                return Err(Error::conflict("请先核对欠费"));
            }
            tx.execute(
                "UPDATE service_decisions SET executor=?,execution_at=? WHERE case_id=?",
                params![uid, now(), cid],
            )?;
            emit(
                tx,
                a,
                &r,
                Message {
                    action,
                    note,
                    state: "processing",
                    private: true,
                    file: &Value::Null,
                    details: json!({}),
                },
            )?;
        }
        Ok(lines)
    })?;
    if lines.is_empty() {
        return Ok(json!({"id":cid,"state":"refunded"}));
    }
    if !query {
        write(c, |tx| {
            for line in &lines {
                let mut result = expected(line);
                result["result"] = json!("success");
                tx.execute("INSERT INTO mock_returns(execution,reply) VALUES(?,?) ON CONFLICT(execution) DO NOTHING",params![text(&line["execution"]),result.to_string()])?;
            }
            Ok(())
        })?;
    }
    checked(c, uid, true, cid, action, |tx, a, r| {
        if !matches!(text(&r["state"]), "processing" | "unknown") {
            return Ok(json!({"id":cid,"state":r["state"]}));
        }
        let mut state = "refunded";
        for line in locked(tx, cid)? {
            let saved = one(
                tx,
                "SELECT reply FROM mock_returns WHERE execution=?",
                [text(&line["execution"])],
            )?;
            let reply = decode(&saved["reply"], Value::Null);
            if !expected(&line)
                .as_object()
                .unwrap()
                .iter()
                .all(|(k, v)| reply[k] == *v)
            {
                state = "unknown";
            } else if reply["result"] == "success" {
                settle(tx, &line, required(&reply, "receipt")?)?;
            } else if reply["result"] == "failed" && state != "unknown" {
                state = "failed";
            } else {
                state = "unknown";
            }
        }
        let note = match state {
            "refunded" => "模拟原路退款已完成",
            "failed" => "模拟渠道明确返回失败，等待按原执行编号重试",
            _ => "渠道结果待查证，未结部分继续冻结",
        };
        emit(
            tx,
            a,
            &r,
            Message {
                action: if query { "query" } else { "result" },
                note,
                state,
                private: false,
                details: json!({}),
                file: &Value::Null,
            },
        )?;
        Ok(json!({"id":cid,"state":state}))
    })
}

/// Register a bank-side case. An unmatched statement is visible to staff only.
pub(super) fn register(c: &Connection, a: &Access, b: &Value) -> Result<i64> {
    if !a.staff || !api_fields::has(&a.rights, "prepare_case") {
        return Err(denied());
    }
    let kind = required(b, "kind")?;
    let external = field(b, "external", 180)?;
    let order = field(b, "order_no", 180)?;
    let title = field(b, "title", 140)?;
    let note = field(b, "note", 3000)?;
    if external.is_empty() || title.is_empty() || note.is_empty() {
        return Err(Error::bad("请填写外部案件编号、主题和登记依据"));
    }
    if scalar(
        c,
        "SELECT count(*) FROM service_cases WHERE kind=? AND external_ref=?",
        [kind, external],
    )? > 0
    {
        return Err(Error::conflict("该外部案件已登记"));
    }
    let row = one(
        c,
        "SELECT id,user_id,provider FROM orders WHERE out_trade_no=?",
        [order],
    )?;
    let uid = int(&row["user_id"]);
    if !(kind == "difference" && row.is_null()) && (uid <= 0 || uid == a.actor) {
        return Err(Error::conflict("请选择其他客户的原订单"));
    }
    let category = if kind == "difference" {
        b["category"].as_str().unwrap_or("other")
    } else {
        "other"
    };
    let (state, evidence) = match kind {
        "difference" => {
            let batch = field(b, "batch", 120)?;
            let unit = b["unit"].as_str().unwrap_or("USD");
            let diff = b
                .get("difference")
                .unwrap_or(&json!(0))
                .as_f64()
                .ok_or_else(|| Error::bad("请核对差异金额"))?;
            if batch.is_empty()
                || !matches!(
                    category,
                    "missing" | "amount" | "duplicate" | "unfulfilled" | "other"
                )
                || !matches!(unit, "USD" | "CNY" | "毛")
            {
                return Err(Error::bad("请核对银行批次、差异类型和币种"));
            }
            ("open", json!({"batch":batch,"difference":diff,"unit":unit}))
        }
        "complaint" => ("open", json!({"provider":row["provider"]})),
        "chargeback" => ("evidence", json!({})),
        _ => return Err(denied()),
    };
    let at = now();
    c.execute("INSERT INTO service_cases(kind,user_id,creator,title,category,statement,expected,order_no,external_ref,evidence,state,created_at,updated_at)
       VALUES(?,?,?,?,?,?,'',nullif(?,''),?,?,?,?,?)",params![kind,row["user_id"].as_i64(),a.actor,title,category,note,order,external,evidence.to_string(),state,at,at])?;
    let id = c.last_insert_rowid();
    if kind == "chargeback" {
        let n = amount(b)?;
        if row["provider"] != "mock" || !use_mock(c)? {
            return Err(Error::conflict("仅支持已启用的模拟支付拒付"));
        }
        let basis = principal::facts(c, uid)?;
        let item = basis["items"]
            .as_array()
            .and_then(|items| {
                items.iter().find(|v| {
                    v["id"] == row["id"]
                        && v["kind"] == "recharge"
                        && v["verified"] == true
                        && v["lock"].is_null()
                })
            })
            .ok_or_else(|| Error::conflict("拒付须有实付充值凭据，且不能重复占用"))?;
        if n > dec(&item["amount"])? - dec(&item["refunded"])? {
            return Err(Error::conflict("拒付金额超过剩余实付金额"));
        }
        let locked = n.min(dec(&item["refundable"])?);
        let oid = int(&row["id"]);
        let mark = scalar(
            c,
            "SELECT coalesce(max(id),0) FROM credit_ledger WHERE user_id=?",
            [uid],
        )?;
        c.execute("INSERT INTO service_locks(case_id,order_id,user_id,kind,amount,unit,paid,locked,start_ledger,state,execution)
            VALUES(?1,?2,?3,'chargeback',?4,'USD',?4,?5,?6,'locked',?7)",params![id,oid,uid,to_f64(n)?,to_f64(locked)?,mark,format!("AS-{id}-{oid}")])?;
    }
    emit(
        c,
        a,
        &json!({"id":id,"state":state}),
        Message {
            action: "create",
            note,
            state,
            private: false,
            details: json!({}),
            file: &b["file"],
        },
    )?;
    Ok(id)
}

pub(super) fn chargeback(c: &Connection, a: &Access, r: &Value, b: &Value) -> Result<Value> {
    let action = required(b, "action")?;
    let cid = int(&r["id"]);
    let note = field(b, "note", 3000)?;
    if note.is_empty() || (action != "evidence" && !b["file"].is_null()) {
        return Err(Error::conflict("请填写处理依据，仅举证时可附文件"));
    }
    let state = match action {
        "evidence" => "review",
        "win" => {
            if c.execute("UPDATE service_locks SET state='released',end_ledger=(SELECT coalesce(max(id),0) FROM credit_ledger WHERE user_id=service_locks.user_id)
                 WHERE case_id=? AND kind='chargeback' AND state='locked'",[cid])?!=1{return Err(Error::conflict("缺少拒付占用记录"));}
            "won"
        }
        "lose" => {
            let lines = locked(c, cid)?;
            let [line] = lines.as_slice() else {
                return Err(Error::conflict("请核对拒付占用记录"));
            };
            if line["kind"] != "chargeback"
                || line["provider"] != "mock"
                || line["user_id"] != r["user_id"]
                || line["out_trade_no"] != r["order_no"]
            {
                return Err(Error::conflict("拒付凭据不匹配"));
            }
            settle(c, line, required(r, "external_ref")?)?;
            "lost"
        }
        _ => return Err(denied()),
    };
    emit(
        c,
        a,
        r,
        Message {
            action,
            note,
            state,
            private: true,
            details: json!({}),
            file: &b["file"],
        },
    )?;
    Ok(json!({"id":cid}))
}
