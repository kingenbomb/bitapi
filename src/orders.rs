//! Notifications and queries share settlement. Crediting an order owns a separate transaction.
use crate::payment::wire;
use crate::storage::Connection;
use crate::{db::*, *};
use rusqlite::params;
use rust_decimal::{Decimal, prelude::ToPrimitive};

fn fulfil(c: &Connection, oid: i64) -> Result<Value> {
    write(c, |tx| {
        let o = one(tx, "SELECT * FROM orders WHERE id=?", [oid])?;
        let uid = int(&o["user_id"]);
        let number = required(&o, "out_trade_no")?;
        if o["status"] == "completed" {
            return checkout::details(tx, uid, oid);
        }
        if o["status"] != "paid"
            && !(o["status"] == "recharging" && int(&o["paid_at"]) < now() - 600)
        {
            return Err(Error::conflict("尚未核实收到款项，或正在入账"));
        }
        let q = one(tx, "SELECT * FROM checkout_quotes WHERE order_id=?", [oid])?;
        if q.is_null() || q["kind"] == "recharge" {
            let code = o["recharge_code"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| format!("PAY-{number}"));
            let amount = num(&o["amount"]);
            if amount <= 0. {
                return Err(Error::conflict("订单金额异常"));
            }
            tx.execute("INSERT INTO redeem_codes(code,type,value,status,used_by,used_at,notes,created_at) VALUES(?1,'balance',?2,'used',?3,?4,'recharge',?4) ON CONFLICT(code) DO NOTHING",params![code,amount,uid,now()])?;
            let claim = one(tx, "SELECT * FROM redeem_codes WHERE code=?", [&code])?;
            if claim["type"] != "balance"
                || num(&claim["value"]) != amount
                || !(claim["status"] == "unused"
                    || claim["status"] == "used" && claim["used_by"] == uid)
            {
                return Err(Error::conflict("订单兑换码异常"));
            }
            tx.execute("UPDATE redeem_codes SET status='used',used_by=?,used_at=? WHERE id=? AND status='unused'",params![uid,now(),int(&claim["id"])])?;
            let idem = format!("recharge:{number}");
            let prior = one(
                tx,
                "SELECT user_id,reason,amount FROM credit_ledger WHERE idem_key=?",
                [&idem],
            )?;
            if prior.is_null() {
                wallet::credit(
                    tx,
                    uid,
                    amount,
                    "recharge",
                    &idem,
                    json!({"order_id":oid,"code":code,"out_trade_no":number,"provider":o["provider"]}),
                )?;
            } else if prior["reason"] != "recharge"
                || prior["user_id"] != uid
                || num(&prior["amount"]) != amount
            {
                return Err(Error::conflict("入账流水不符"));
            }
            referrals::recharge(tx, uid, amount, referrals::Recharge::Order(oid))?;
        } else {
            checkout::fulfil(tx, &o, &q)?;
        }
        tx.execute("UPDATE orders SET status='completed',completed_at=?,lease_version=lease_version+1 WHERE id=?",params![now(),oid])?;
        checkout::details(tx, uid, oid)
    })
}
fn settle(
    c: &Connection,
    n: &str,
    receipt: &Value,
    expected: Option<i64>,
    origin: &str,
) -> Result<bool> {
    let number = required(receipt, "number")?;
    let trade = required(receipt, "trade")?;
    let amount = payment::decimal(&receipt["amount"])?;
    let pid = required(receipt, "pid")?;
    let paid = write(c, |tx| {
        let o = one(tx, "SELECT * FROM orders WHERE out_trade_no=?", [number])?;
        let id = int(&o["id"]);
        let mock = n == "mock";
        let why = if o.is_null()
            || expected.is_some_and(|x| id != x)
            || o["provider"] != n
            || o["pay_merchant_id"] != pid
            || amount <= Decimal::ZERO
            || payment::decimal(
                &o[if mock {
                    "amount"
                } else {
                    edition::payment(n).map_or("pay_amount_cny", |p| p.amount_key())
                }],
            )
            .ok()
                != Some(amount)
            || mock
                && (text(&receipt["payer"]) != int(&o["user_id"]).to_string()
                    || trade != format!("MOCK-{number}"))
        {
            "商户、单号或金额不匹配"
        } else if o["status"] == "cancelled" {
            "取消后收到付款"
        } else if (!o["payment_trade_no"].is_null() && o["payment_trade_no"] != trade)
            || scalar(
                tx,
                "SELECT count(*) FROM orders WHERE provider=? AND pay_merchant_id=? AND payment_trade_no=? AND id<>?",
                params![n, pid, trade, id],
            )? > 0
        {
            "渠道交易号与原单冲突"
        } else if matches!(text(&o["status"]), "paid" | "recharging" | "completed") {
            return Ok(Some(id));
        } else if int(&o["expires_at"]) > 0 && int(&o["expires_at"]) <= now() {
            "订单超时后收到付款"
        } else if o["status"] != "pending" {
            "订单状态不允许自动入账"
        } else {
            "matched"
        };
        tx.execute("INSERT INTO payment_checks(provider,trade_no,out_trade_no,unit,amount,reason,origin,created_at) VALUES(?,?,?,?,?,?,?,?)",params![n,trade,number,if mock{"USD"}else{edition::payment(n).map_or("CNY",|p|p.unit())},amount.to_string(),why,origin,now()])?;
        if why != "matched" {
            return Ok(None);
        }
        tx.execute(
            "UPDATE orders SET status='paid',paid_at=?,payment_trade_no=?,pay_amount=? WHERE id=?",
            params![now(), trade, amount.to_f64(), id],
        )?;
        Ok(Some(id))
    })?;
    if let Some(id) = paid {
        fulfil(c, id)?;
        Ok(true)
    } else {
        Ok(false)
    }
}
pub async fn callback(app: &App, cx: &Call, body: &[u8]) -> Result<Response> {
    let n = cx.path.trim_start_matches("/pay/notify/").to_owned();
    if !matches!(cx.method.as_str(), "GET" | "POST")
        || !payment::methods().any(|m| m.0 == n)
        || body.len() > 128 * 1024
        || app.pending()
    {
        return Err(Error::missing());
    }
    let wx = n == "wechat";
    let (h, raw, a) = (cx.headers.clone(), body.to_vec(), app.clone());
    let accepted = app
        .db
        .run(move |c| {
            let d = payment::config(c, Some(&a))?;
            if !payment::ready(&d, &n) || !api_fields::has(&d["payment_providers"], &n) {
                return Ok(false);
            }
            match wire::notification(&d, &n, &h, &raw) {
                Ok(Some(v)) => settle(c, &n, &v, None, "notify"),
                Ok(None) => Ok(true),
                Err(_) => Ok(false),
            }
        })
        .await?;
    Ok(match (wx, accepted) {
        (true, true) => StatusCode::NO_CONTENT.into_response(),
        (true, false) => (
            StatusCode::BAD_REQUEST,
            Json(json!({"code":"FAIL","message":"回执未通过"})),
        )
            .into_response(),
        (_, true) => "success".into_response(),
        _ => (StatusCode::BAD_REQUEST, "fail").into_response(),
    })
}
pub fn cancel(c: &Connection, uid: i64, id: i64) -> Result<Value> {
    write(c, |tx| {
        let limit = int(&payment::rules(tx)?["cancel_limit"]);
        if limit > 0
            && scalar(
                tx,
                "SELECT count(*) FROM payment_cancellations WHERE user_id=? AND at>?",
                params![uid, now() - 3600],
            )? >= limit
        {
            return Err(Error::conflict("已达到每小时取消上限"));
        }
        if tx.execute("UPDATE orders SET status='cancelled' WHERE id=? AND user_id=? AND status='pending' AND (expires_at=0 OR expires_at>?)",params![id,uid,now()])?!=1{return Err(Error::conflict("只可取消本人的待支付订单"))}
        tx.execute(
            "INSERT INTO payment_cancellations VALUES(?,?,?)",
            params![id, uid, now()],
        )?;
        tx.execute(
            "UPDATE checkout_quotes SET cancelled_at=? WHERE order_id=?",
            params![now(), id],
        )?;
        checkout::details(tx, uid, id)
    })
}
pub fn manage(c: &Connection, cx: &Call, uid: i64, tail: &[&str]) -> Result<Value> {
    let b = &cx.body;
    match (cx.method.as_str(), tail) {
        ("PUT", ["rules"]) => payment::save_rules(c, uid, b),
        ("POST", ["orders", id, "retry"]) => fulfil(c, id.parse().map_err(|_| Error::missing())?),
        ("POST", ["checks", id]) => {
            let note = required(b, "note")?;
            if note.chars().count()>360||c.execute("UPDATE payment_checks SET reviewer=?,reviewed_at=?,note=? WHERE id=? AND reason<>'matched' AND reviewer IS NULL",params![uid,now(),note,id])?!=1{return Err(Error::conflict("记录不存在、备注过长或已核对"))}
            Ok(json!({"ok":true}))
        }
        _ => Err(Error::missing()),
    }
}
pub fn read(c: &Connection, uid: i64, number: &str) -> Result<Value> {
    let mut order = one(
        c,
        &format!(
            "SELECT o.*, {} display_status FROM orders o WHERE o.out_trade_no=? AND o.user_id=?",
            checkout::ORDER_STATUS
        ),
        params![number, uid],
    )?;
    let status = order
        .as_object_mut()
        .and_then(|row| row.remove("display_status"))
        .ok_or_else(Error::missing)?;
    order["status"] = status;
    Ok(json!({"order":order}))
}
enum OrderAction {
    Create,
    Resume,
    Query,
}

async fn process(app: &App, uid: i64, oid: i64, action: OrderAction) -> Result<Value> {
    let query = matches!(action, OrderAction::Query);
    let a = app.clone();
    let (item,d,q)=app.db.run(move|c|{
   let item=checkout::details(c,uid,oid)?;
   let q=one(c,"SELECT q.pay_url,q.terms,o.pay_merchant_id FROM orders o LEFT JOIN checkout_quotes q ON q.order_id=o.id WHERE o.id=?",[oid])?;
   Ok((item,payment::config(c,Some(&a))?,q))
 }).await?;
    if item["status"] != "pending"
        && (!query || !matches!(text(&item["status"]), "expired" | "failed"))
    {
        return Ok(item);
    }
    if matches!(action, OrderAction::Resume) && text(&q["pay_url"]).trim().is_empty() {
        return Err(Error::conflict("订单没有原支付地址，请查单确认付款状态"));
    }
    let n = required(&item, "provider")?.to_owned();
    if !payment::ready(&d, &n)
        || !api_fields::has(&d["payment_providers"], &n)
        || !query && d["payment_enabled"] != true
        || q["pay_merchant_id"] != payment::merchant(&d, &n)
    {
        return Err(Error::conflict("原收银渠道已变更或停用"));
    }
    if query {
        if let Some(receipt) = wire::call(app, &d, &item, "", false).await? {
            return app
                .db
                .run(move |c| {
                    if !settle(c, &n, &receipt, Some(oid), "query")? {
                        return Err(Error::conflict("回执与订单不符"));
                    }
                    checkout::details(c, uid, oid)
                })
                .await;
        }
        // A notification, cancellation or timeout can land during the query.
        return app.db.run(move |c| checkout::details(c, uid, oid)).await;
    }
    let spec = decode(&q["terms"], json!({}));
    let title = format!(
        "{}-{}",
        spec["title"].as_str().unwrap_or("bit-api"),
        text(&item["out_trade_no"])
    );
    let native = matches!(n.as_str(), "alipay" | "wechat");
    let link = if q["pay_url"].is_string() {
        q["pay_url"].clone()
    } else if native {
        wire::call(app, &d, &item, &title, true)
            .await?
            .ok_or_else(Error::internal)?
    } else {
        json!(wire::link(&d, &n, &item, &title)?)
    };
    app.db
        .run(move |c| {
            write(c, |tx| {
                let mut item = checkout::details(tx, uid, oid)?;
                if item["status"] == "pending" {
                    tx.execute(
                        "UPDATE checkout_quotes SET pay_url=coalesce(pay_url,?) WHERE order_id=?",
                        params![text(&link), oid],
                    )?;
                    item[if native { "qr_code" } else { "pay_url" }] = one(
                        tx,
                        "SELECT pay_url FROM checkout_quotes WHERE order_id=?",
                        [oid],
                    )?["pay_url"]
                        .clone();
                    item["resumable"] = json!(!text(&link).trim().is_empty());
                }
                Ok(item)
            })
        })
        .await
}
pub async fn order(app: &App, cx: &Call, uid: i64) -> Result<Value> {
    let path = cx.path.split('/').skip(2).collect::<Vec<_>>();
    match path.as_slice() {
        ["orders"] => {
            let b = json!({"kind":"recharge","provider":cx.body["provider"],"amount":cx.body["amount"]});
            let id = app
                .db
                .run(move |c| {
                    write(c, |tx| {
                        let quote = checkout::preview(tx, uid, &b)?;
                        Ok(int(&checkout::confirm(
                            tx,
                            uid,
                            required(&quote, "quote_id")?,
                        )?["id"]))
                    })
                })
                .await?;
            let item = process(app, uid, id, OrderAction::Create).await?;
            let mut payment = json!({"pay_url":item["pay_url"],"qr_code":item["qr_code"],"amount_cny":item["pay_amount_cny"]});
            for p in edition::current().payments {
                payment[p.response_key()] = item[p.amount_key()].clone();
            }
            Ok(json!({"ok":true,"order":item,"payment":payment}))
        }
        ["checkout", "quotes", token, "confirm"] => {
            let token = token.to_string();
            let item = app
                .db
                .run(move |c| write(c, |tx| checkout::confirm(tx, uid, &token)))
                .await?;
            if item["status"] == "pending" {
                process(app, uid, int(&item["id"]), OrderAction::Create).await
            } else {
                Ok(item)
            }
        }
        ["checkout", "orders", id, action @ ("query" | "resume")] => {
            process(
                app,
                uid,
                id.parse().map_err(|_| Error::missing())?,
                if *action == "query" {
                    OrderAction::Query
                } else {
                    OrderAction::Resume
                },
            )
            .await
        }
        ["admin", "orders", number, "requery"] => {
            let number = number.to_string();
            let o = app
                .db
                .run(move |c| {
                    one(
                        c,
                        "SELECT id,user_id FROM orders WHERE out_trade_no=?",
                        [number],
                    )
                })
                .await?;
            if o.is_null() {
                return Err(Error::missing());
            }
            let item = process(app, int(&o["user_id"]), int(&o["id"]), OrderAction::Query).await?;
            Ok(json!({"ok":item["status"]=="completed","order":item}))
        }
        _ => Err(Error::missing()),
    }
}
// Inclusive next ID and end of the current pass. Continuous new arrivals must
// not indefinitely postpone a second attempt for an earlier payment.
pub(crate) type ReconcileRange = Option<(i64, i64)>;

fn reconciliation_batch(
    c: &Connection,
    range: ReconcileRange,
) -> Result<(Vec<Value>, ReconcileRange)> {
    let (start, end) = match range {
        Some(bounds) => bounds,
        None => (
            i64::MIN,
            scalar(c, "SELECT coalesce(max(id),0) FROM orders", [])?,
        ),
    };
    let providers = edition::current()
        .payments
        .iter()
        .map(|p| p.name())
        .collect::<Vec<_>>();
    let mut list = rows(
        c,
        "SELECT id,user_id,status FROM orders WHERE id BETWEEN ? AND ? AND (
            status='paid' OR (status='recharging' AND paid_at<unixepoch()-600)
            OR (status='pending' AND (provider IN ('alipay','wechat','epay')
                 OR provider IN (SELECT value FROM json_each(?))) AND expires_at>unixepoch()))
            ORDER BY id LIMIT 101",
        params![start, end, json!(providers).to_string()],
    )?;
    let next = if list.len() > 100 {
        list.pop().map(|row| (int(&row["id"]), end))
    } else {
        None
    };
    c.execute("UPDATE orders SET status='expired' WHERE status='pending' AND expires_at>0 AND expires_at<=unixepoch()",[])?;
    Ok((list, next))
}

pub async fn reconcile(app: &App) -> Result<()> {
    let mut cursor = app.order_cursor.lock().await;
    let range = *cursor;
    let (list, next) = app.db.run(move |c| reconciliation_batch(c, range)).await?;
    use futures_util::StreamExt;
    futures_util::stream::iter(list)
        .for_each_concurrent(4, |o| async move {
            let id = int(&o["id"]);
            if o["status"] == "pending" {
                let _ = process(app, int(&o["user_id"]), id, OrderAction::Query).await;
            } else {
                let _ = app.db.run(move |c| fulfil(c, id)).await;
            }
        })
        .await;
    *cursor = next;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconciliation_visits_later_paid_orders_before_retrying_a_stalled_page() -> Result<()> {
        let c = Connection::open_in_memory()?;
        crate::storage::schema::create_sqlite_core(&c)?;
        c.execute_batch(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<100)
             INSERT INTO orders(user_id,out_trade_no,amount,provider,status,expires_at)
             SELECT 1,'pending-'||i,1,'epay','pending',unixepoch()+3600 FROM n;
             INSERT INTO orders(user_id,out_trade_no,amount,provider,status) VALUES(1,'last',1,'mock','paid');",
        )?;
        let (first, next) = reconciliation_batch(&c, None)?;
        assert_eq!(first.len(), 100);
        assert_eq!(next, Some((101, 101)));
        c.execute("INSERT INTO orders(user_id,out_trade_no,amount,provider,status) VALUES(1,'new',1,'mock','paid')", [])?;
        let (last, reset) = reconciliation_batch(&c, next)?;
        assert_eq!(last.len(), 1);
        assert_eq!(last[0]["id"], 101);
        assert_eq!(reset, None);
        let (again, next) = reconciliation_batch(&c, reset)?;
        assert_eq!(again, first);
        assert_eq!(next, Some((101, 102)));
        Ok(())
    }

    #[test]
    fn order_poll_and_lists_share_expiry_before_reconciliation() -> Result<()> {
        let c = Connection::open_in_memory()?;
        crate::storage::schema::create_sqlite_core(&c)?;
        write(&c, crate::storage::ledger::install)?;
        c.execute_batch(
            "INSERT INTO orders(user_id,out_trade_no,amount,provider,status,expires_at)
             VALUES(1,'due',1,'mock','pending',unixepoch()),(1,'paid',1,'mock','paid',1),
                   (1,'open',1,'mock','pending',0),(2,'other',1,'mock','pending',unixepoch()+3600);",
        )?;
        let mut call = Call {
            method: "GET".into(),
            path: "/api/orders".into(),
            q: Default::default(),
            headers: Default::default(),
            ip: [127, 0, 0, 1].into(),
            body: Value::Null,
            models: vec![],
            session_uid: None,
            audio: None,
            image_edit: None,
            upstream_ws: None,
        };
        let list = statements::orders(&c, &call, Some(1))?;
        let orders = list["orders"].as_array().unwrap();
        assert_eq!(orders.len(), 3);
        for (item, expected) in orders.iter().zip(["pending", "paid", "expired"]) {
            assert_eq!(item["status"], expected);
            let poll = read(&c, 1, text(&item["out_trade_no"]))?;
            assert_eq!(poll["order"]["status"], expected);
            assert!(poll["order"].get("display_status").is_none());
            assert_eq!(
                checkout::details(&c, 1, int(&item["id"]))?["status"],
                expected
            );
        }
        call.path = "/api/admin/orders".into();
        call.q.insert("status".into(), "expired".into());
        let filtered = statements::orders(&c, &call, None)?;
        assert_eq!(filtered["orders"].as_array().unwrap(), &orders[2..]);
        call.path = "/api/ops/commerce".into();
        call.q.clear();
        call.q.insert("number".into(), "due".into());
        let commerce = statements::commerce(&c, &call)?;
        assert_eq!(commerce["total"], 1);
        assert_eq!(commerce["items"][0]["out_trade_no"], "due");
        assert_eq!(commerce["items"][0]["display_status"], "expired");
        assert_eq!(
            scalar(&c, "SELECT count(*) FROM orders WHERE status='pending'", [])?,
            3
        );
        assert_eq!(checkout::details(&c, 1, 3)?["resumable"], false);
        c.execute_batch(
            "INSERT INTO users(id,email,password_hash,aff_code) VALUES(1,'test@example.org','mock','billing');
             INSERT INTO checkout_quotes(token,user_id,kind,terms,created_at,expires_at,order_id,pay_url)
             SELECT out_trade_no,user_id,'recharge','{}',1,2,id,'https://pay.invalid/mock'
             FROM orders WHERE user_id=1;",
        )?;
        call.path = "/api/wallet".into();
        call.q.clear();
        call.q.insert("view".into(), "orders".into());
        let wallet = statements::read(&c, &call, 1, None)?;
        assert_eq!(wallet["total"], 3);
        for item in wallet["items"].as_array().unwrap() {
            let expected = item["out_trade_no"] == "open";
            assert_eq!(item["resumable"], expected);
            assert_eq!(
                checkout::details(&c, 1, int(&item["id"]))?["resumable"],
                expected
            );
            assert!(item.get("pay_url").is_none());
        }
        Ok(())
    }
}
