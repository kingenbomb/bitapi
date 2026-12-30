//! Test documents, grouped by settlement currency. The order lock excludes concurrent refunds.
use super::*;
use crate::principal::dec;
use rust_decimal::{Decimal, prelude::ToPrimitive};
use std::collections::BTreeMap;

fn lines(c: &Connection, id: i64) -> Result<Vec<Value>> {
    rows(
        c,
        "SELECT o.out_trade_no,l.order_id,l.paid,l.unit FROM service_locks l JOIN orders o ON o.id=l.order_id WHERE l.case_id=? ORDER BY l.order_id",
        [id],
    )
}
fn make(c: &Connection, a: &Access, uid: i64, b: &Value, parent: Option<i64>) -> Result<Vec<i64>> {
    if uid <= 0 || !b["file"].is_null() || site::published(c)?["features"]["invoices"] != true {
        return Err(Error::conflict("开票暂不可用或提交了附件"));
    }
    let buyer = required(b, "buyer")?;
    if buyer.chars().count() > 160 || buyer.chars().any(char::is_control) {
        return Err(Error::bad("请核对开票抬头"));
    }
    let orders = if let Some(cid) = parent {
        if scalar(
            c,
            "SELECT count(*) FROM service_cases WHERE parent_id=? AND kind='invoice' AND state<>'rejected'",
            [cid],
        )? > 0
        {
            return Err(Error::conflict("原票已申请重开"));
        }
        lines(c, cid)?
            .into_iter()
            .map(|r| r["out_trade_no"].clone())
            .collect()
    } else {
        b["orders"].as_array().cloned().unwrap_or_default()
    };
    if orders.is_empty() || orders.len() > 100 {
        return Err(Error::bad("请选择付款订单"));
    }
    let facts = principal::facts(c, uid)?;
    let mut groups = BTreeMap::<&str, Vec<&Value>>::new();
    for (i, n) in orders.iter().enumerate() {
        let o = facts["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|o| {
                o["out_trade_no"] == *n && num(&o["billable"]) > 0. && !orders[..i].contains(n)
            })
            .ok_or_else(|| Error::conflict("订单不可开票或已占用"))?;
        groups.entry(required(o, "unit")?).or_default().push(o)
    }
    let mut ids = Vec::new();
    let mark = scalar(
        c,
        "SELECT coalesce(max(id),0) FROM credit_ledger WHERE user_id=?",
        [uid],
    )?;
    for (unit, items) in groups {
        let total = items
            .iter()
            .try_fold(Decimal::ZERO, |acc, o| -> Result<_> {
                Ok(acc + dec(&o["billable"])?)
            })?;
        let title = if parent.is_some() {
            "重开申请"
        } else if items.len() > 1 {
            "合并开票"
        } else {
            "个人开票"
        };
        let note = field(b, "note", 3000)?;
        let note = if note.is_empty() {
            "申请测试票据"
        } else {
            note
        };
        c.execute("INSERT INTO service_cases(kind,user_id,creator,title,category,statement,expected,order_no,parent_id,evidence,state,created_at,updated_at) VALUES('invoice',?1,?2,?3,'personal',?4,'',?5,?6,'{}','review',?7,?7)",params![uid,a.actor,title,note,(items.len()==1).then(||text(&items[0]["out_trade_no"])),parent,now()])?;
        let cid = c.last_insert_rowid();
        c.execute("INSERT INTO service_invoices(case_id,buyer,seller,unit,total) VALUES(?,?,'bit-api · 测试收款方',?,?)",params![cid,buyer,unit,total.to_f64()])?;
        for o in items {
            c.execute("INSERT INTO service_locks(case_id,order_id,user_id,kind,amount,unit,paid,locked,start_ledger,state) VALUES(?,?,?,'invoice',?,?,?,0,?,'locked')",params![cid,int(&o["id"]),uid,(dec(&o["amount"])?-dec(&o["refunded"])?).to_f64(),unit,num(&o["billable"]),mark])?;
        }
        emit(
            c,
            a,
            &json!({"id":cid,"state":"review"}),
            Message {
                action: "create",
                state: "review",
                note,
                private: false,
                details: json!({}),
                file: &Value::Null,
            },
        )?;
        ids.push(cid);
    }
    if let Some(cid) = parent
        && (ids.len() != 1 || lines(c, cid)? != lines(c, ids[0])?)
    {
        return Err(Error::conflict("原付款已变更，请重新申请"));
    }
    Ok(ids)
}
pub(super) fn submit(c: &Connection, a: &Access, b: &Value) -> Result<Vec<i64>> {
    let uid = if a.staff {
        staff::require(
            c,
            &actor_row(c, a.actor)?,
            &["desk", "care", "amounts", "prepare_case"],
        )?;
        b["uid"]
            .as_i64()
            .filter(|n| *n > 0 && *n != a.actor)
            .ok_or_else(denied)?
    } else {
        a.actor
    };
    make(c, a, uid, b, None)
}
pub(super) fn actions(c: &Connection, a: &Access, r: &Value) -> Result<Vec<&'static str>> {
    let id = int(&r["id"]);
    let reviewer = api_fields::has(&a.rights, "review_case");
    Ok(match text(&r["state"]) {
        "review" if reviewer && r["creator"] != a.actor => vec!["approve", "reject"],
        "approved"
            if api_fields::has(&a.rights, "execute_case")
                && scalar(
                    c,
                    "SELECT count(*) FROM service_decisions WHERE case_id=? AND reviewer<>? AND decision='approve'",
                    params![id, a.actor],
                )? == 1 =>
        {
            vec!["issue"]
        }
        "issued" if reviewer => vec!["red"],
        "red"
            if (!a.staff || api_fields::has(&a.rights, "prepare_case"))
                && site::published(c)?["features"]["invoices"] == true
                && scalar(
                    c,
                    "SELECT count(*) FROM service_cases WHERE parent_id=? AND kind='invoice' AND state<>'rejected'",
                    [id],
                )? == 0 =>
        {
            vec!["reissue"]
        }
        _ => vec![],
    })
}
pub(super) fn act(c: &Connection, a: &Access, r: &Value, b: &Value) -> Result<Value> {
    if !b["file"].is_null() {
        return Err(Error::conflict("票据处理不支持附件"));
    }
    let id = int(&r["id"]);
    let mut result = id;
    let action = required(b, "action")?;
    let note = field(b, "note", 3000)?;
    let state = match action {
        "reissue" => {
            result = make(c, a, int(&r["user_id"]), b, Some(id))?[0];
            "red"
        }
        "approve" | "reject" => {
            c.execute("INSERT INTO service_decisions(case_id,maker,policy,amount,reason,reviewer,decision,reviewed_at) SELECT case_id,?,'invoice',total,?,?,?,? FROM service_invoices WHERE case_id=?",params![int(&r["creator"]),note,a.actor,action,now(),id])?;
            if action == "approve" {
                "approved"
            } else {
                "rejected"
            }
        }
        "issue" => {
            c.execute(
                "UPDATE service_invoices SET document=? WHERE case_id=?",
                params![format!("TEST-{id:08}"), id],
            )?;
            c.execute(
                "UPDATE service_decisions SET executor=?,execution_at=? WHERE case_id=?",
                params![a.actor, now(), id],
            )?;
            "issued"
        }
        "red" => {
            c.execute(
                "UPDATE service_invoices SET red_document=? WHERE case_id=?",
                params![format!("RED-{id:08}"), id],
            )?;
            "red"
        }
        _ => return Err(denied()),
    };
    if matches!(action, "red" | "reject") {
        c.execute("UPDATE service_locks SET state='released',end_ledger=(SELECT coalesce(max(id),0) FROM credit_ledger WHERE user_id=service_locks.user_id) WHERE case_id=? AND state='locked'",[id])?;
    }
    emit(
        c,
        a,
        r,
        Message {
            action,
            state,
            note,
            private: false,
            details: json!({"id":result}),
            file: &Value::Null,
        },
    )?;
    Ok(json!({"id":result}))
}
pub(crate) fn download(c: &Connection, cx: &Call, uid: i64, id: i64) -> Result<Response> {
    let red = yes(cx.query("red"));
    checked(c, uid, yes(cx.query("staff")), id, "invoice", |tx, a, r| {
        if r["kind"] != "invoice" {
            return Err(denied());
        }
        let inv = one(tx, "SELECT * FROM service_invoices WHERE case_id=?", [id])?;
        let code = inv[if red { "red_document" } else { "document" }]
            .as_str()
            .ok_or_else(|| Error::conflict("票据尚未生成"))?;
        let mut s = format!(
            "\u{feff}测试票据 · 非税务凭证 · 不可报销\n{}\n编号  {code}\n购买方  {}\n销售方  {}\n",
            if red {
                "红冲记录"
            } else {
                "个人测试票据"
            },
            text(&inv["buyer"]),
            text(&inv["seller"])
        );
        if red {
            s.push_str(&format!("原票  {}\n", text(&inv["document"])))
        }
        for item in lines(tx, id)? {
            s.push_str(&format!(
                "{}   {} {}\n",
                text(&item["out_trade_no"]),
                item["paid"],
                text(&item["unit"])
            ))
        }
        s.push_str(&format!(
            "合计  {}{} {}",
            if red { "-" } else { "" },
            inv["total"],
            text(&inv["unit"])
        ));
        audit(tx, uid, a.staff, id, "invoice", "ok")?;
        Ok((
            [
                (
                    header::CONTENT_DISPOSITION,
                    format!("attachment; filename=\"{code}.txt\""),
                ),
                (header::CACHE_CONTROL, "no-store".into()),
            ],
            s,
        )
            .into_response())
    })
}
