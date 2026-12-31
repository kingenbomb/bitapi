//! Reconstruct unused paid principal from settled ledger entries, never by
//! applying current prices to historical requests.
use crate::storage::{Connection, ledger::History};
use crate::{db::*, *};
use rust_decimal::{Decimal as Money, prelude::ToPrimitive};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::str::FromStr;

const ZERO: Money = Money::ZERO;
pub fn dec(v: &Value) -> Result<Money> {
    if v.is_null() {
        return Ok(ZERO);
    }
    Money::from_str(&v.to_string()).map_err(|_| Error::conflict("无法核实历史金额"))
}
pub fn down(v: Money) -> Money {
    v.max(ZERO).trunc_with_scale(8)
}
fn amount(v: Money) -> Value {
    json!(v.to_f64())
}
struct Lot {
    order: Value,
    verified: bool,
    entry: i64,
    unused: Money,
    refunded: Money,
    returned: Money,
}
#[derive(Default)]
struct Book {
    lots: BTreeMap<i64, Lot>,
    active: BTreeSet<(i64, i64)>,
}
impl Book {
    fn change(&mut self, oid: i64, delta: Money) {
        let Some(lot) = self.lots.get_mut(&oid) else {
            return;
        };
        if !lot.verified || lot.entry == 0 {
            return;
        }
        lot.unused = (lot.unused + delta).max(ZERO);
        let order = (lot.entry, oid);
        if lot.unused == ZERO {
            self.active.remove(&order);
        } else {
            self.active.insert(order);
        }
    }
    fn load(c: &Connection, uid: i64) -> Result<Self> {
        let orders=rows(c,"SELECT o.id,o.out_trade_no,o.provider,o.amount,o.pay_amount,o.pay_amount_cny,o.pay_amount_mao,
            o.pay_merchant_id,o.payment_trade_no,o.paid_at,o.completed_at,coalesce(q.kind,'recharge') kind,p.id period,l.id ledger_id,l.amount credited
            FROM orders o LEFT JOIN checkout_quotes q ON q.order_id=o.id
            LEFT JOIN subscription_periods p ON p.business_key=o.out_trade_no AND p.subscription_id IN (SELECT id FROM customer_subscriptions WHERE user_id=o.user_id)
            LEFT JOIN credit_ledger l ON l.idem_key='recharge:'||o.out_trade_no AND l.reason='recharge' AND l.user_id=o.user_id
            WHERE o.user_id=? AND o.status='completed' AND o.provider<>'balance' ORDER BY o.id",[uid])?;
        let mut book = Book::default();
        for r in orders {
            let (unit, quoted) = match text(&r["provider"]) {
                "mock"
                    if r["pay_merchant_id"] == "mock"
                        && r["payment_trade_no"]
                            == format!("MOCK-{}", text(&r["out_trade_no"])) =>
                {
                    ("USD", dec(&r["amount"])?)
                }
                "alipay" | "wechat" | "epay" => ("CNY", dec(&r["pay_amount_cny"])?),
                name => {
                    if let Some(p) = crate::edition::payment(name) {
                        (p.unit(), dec(&r[p.amount_key()])?)
                    } else {
                        ("", ZERO)
                    }
                }
            };
            let paid = dec(&r["amount"])?;
            let verified = paid > ZERO
                && quoted > ZERO
                && quoted == dec(&r["pay_amount"])?
                && !text(&r["pay_merchant_id"]).is_empty()
                && !text(&r["payment_trade_no"]).is_empty()
                && int(&r["paid_at"]) > 0
                && int(&r["completed_at"]) > 0
                && if r["kind"] == "recharge" {
                    dec(&r["credited"])? == paid
                } else {
                    int(&r["period"]) > 0
                };
            let mut order =
                json!({"unit":(!unit.is_empty()).then_some(unit),"verified":verified,"lock":null});
            for k in [
                "id",
                "out_trade_no",
                "provider",
                "amount",
                "pay_amount",
                "kind",
                "completed_at",
                "ledger_id",
            ] {
                order[k] = r[k].clone();
            }
            book.lots.insert(
                int(&r["id"]),
                Lot {
                    order,
                    verified,
                    entry: int(&r["ledger_id"]),
                    unused: ZERO,
                    refunded: ZERO,
                    returned: ZERO,
                },
            );
        }
        Ok(book)
    }
}
#[derive(Clone, Copy)]
pub(crate) struct HistoryStamp {
    pub entries: i64,
    pub revision: i64,
}

// Without a paid order no ledger entry can allocate or restore principal.
// Still check every balance transition in ID order, including after a gap:
// an invalid historical amount must fail the request even on a broken chain.
fn check_history(
    c: &Connection,
    uid: i64,
    balance: Money,
    display: Option<HistoryStamp>,
) -> Result<bool> {
    // Only the read-only statement snapshot may reuse a prefix. A new paid
    // order always selects full allocation. Edits to historical dependencies
    // change the owner's revision in their own transaction.
    let revision = display.map(|stamp| stamp.revision).unwrap_or_default();
    let empty = History {
        uid,
        revision,
        through: None,
        entries: 0,
        previous: ZERO,
        continuous: true,
    };
    let cached = c
        .history
        .get()
        .filter(|h| display.is_some() && h.uid == uid && h.revision == revision);
    let mut history = replay(c, cached.unwrap_or(empty))?;
    if let Some(HistoryStamp { entries, .. }) = display {
        if history.entries != entries {
            // A lower id may commit late on PostgreSQL, or be inserted
            // explicitly during a repair. Never trust a non-prefix.
            if cached.is_some() {
                history = replay(c, empty)?;
            }
            if history.entries != entries {
                return Err(Error::conflict("流水汇总笔数与历史不一致"));
            }
        }
        c.history.set(Some(history));
    }
    Ok(history.continuous && (history.previous - balance).abs() <= Money::new(1, 8))
}

fn replay(c: &Connection, mut h: History) -> Result<History> {
    // Preserve the multiplicity of legacy adjustments just as in the full
    // replay. Only a usage debit can require validation of a linked gift.
    let tail = if h.through.is_some() {
        " AND l.id>?2"
    } else {
        ""
    };
    let mut statement = c.prepare_cached(&format!(
        "SELECT l.amount,l.balance_after,
            CASE WHEN EXISTS(SELECT 1 FROM wallet_holds WHERE user_id=?1 AND gift_used<>0)
              AND l.amount<0 AND l.reason='usage' AND l.meta IS NOT NULL THEN
                (SELECT h.gift_used FROM wallet_holds h WHERE h.user_id=l.user_id
                 AND h.request_id=CASE WHEN json_valid(l.meta) THEN json_extract(l.meta,'$.request_id') END)
            END,l.id
         FROM credit_ledger l LEFT JOIN usage_adjustments a ON a.ledger_id=l.id
         WHERE l.user_id=?1{tail} ORDER BY l.id"
    ))?;
    let mut rows = match h.through {
        None => statement.query([h.uid])?,
        Some(id) => statement.query([h.uid, id])?,
    };
    let tolerance = Money::new(1, 8);
    let decimal = |value: f64| {
        if value == 0.0 {
            Ok(ZERO)
        } else {
            dec(&json!(value))
        }
    };
    while let Some(row) = rows.next_row()? {
        let change = decimal(row.get(0)?)?;
        let after = row.get::<Option<f64>>(1)?.map(decimal).transpose()?;
        if let Some(gift) = row.get::<Option<f64>>(2)? {
            decimal(gift)?;
        }
        let id = row.get::<i64>(3)?;
        if h.through != Some(id) {
            h.entries += 1;
            h.through = Some(id);
        }
        h.continuous &= after.is_some_and(|n| (h.previous + change - n).abs() <= tolerance);
        h.previous = after.unwrap_or(ZERO);
    }
    Ok(h)
}

fn allocate(c: &Connection, uid: i64, book: &mut Book, balance: Money) -> Result<bool> {
    let mut credits = HashMap::new();
    for (&oid, o) in &book.lots {
        if o.verified && o.order["kind"] == "recharge" {
            credits.insert(o.entry, oid);
        }
    }
    let mut changes: HashMap<i64, Vec<(i64, Money)>> = HashMap::new();
    let mut chargebacks = HashMap::new();
    for l in rows(
        c,
        "SELECT * FROM service_locks WHERE user_id=? ORDER BY case_id",
        [uid],
    )? {
        let oid = int(&l["order_id"]);
        let Some(lot) = book.lots.get_mut(&oid) else {
            continue;
        };
        if l["state"] == "locked" {
            lot.order["lock"] = l["kind"].clone();
        }
        if l["kind"] == "invoice" {
            continue;
        }
        let locked = dec(&l["locked"])?;
        changes
            .entry(int(&l["start_ledger"]))
            .or_default()
            .push((oid, -locked));
        if l["state"] == "released" {
            changes
                .entry(int(&l["end_ledger"]))
                .or_default()
                .push((oid, locked));
        }
        if l["state"] == "settled" {
            let n = dec(&l["amount"])?;
            if l["kind"] == "chargeback" {
                chargebacks.insert(int(&l["ledger_id"]), (oid, n - locked));
            }
            lot.refunded += n;
            lot.returned += dec(&l["paid"])?;
        }
    }
    let mut corrections: HashMap<i64, Vec<(i64, Money)>> = HashMap::new();
    let corrected:HashSet<_>=rows(c,"SELECT a.usage_id FROM usage_adjustments a JOIN credit_ledger l ON a.ledger_id=l.id WHERE l.user_id=?",[uid])?
        .iter().map(|a|int(&a["usage_id"])).collect();
    let tolerance = Money::new(1, 8);
    let mut previous = ZERO;
    let mut continuous = true;
    let mut stmt = c.prepare(
        "SELECT l.id,l.amount,l.reason,l.balance_after,h.gift_used,h.usage_id,a.usage_id corrected
        FROM credit_ledger l LEFT JOIN wallet_holds h ON h.user_id=l.user_id AND l.reason='usage'
        AND h.request_id=CASE WHEN json_valid(l.meta) THEN json_extract(l.meta,'$.request_id') END
        LEFT JOIN usage_adjustments a ON l.id=a.ledger_id WHERE l.user_id=? ORDER BY l.id",
    )?;
    let mut cursor = stmt.query([uid])?;
    while let Some(row) = cursor.next_row()? {
        let money = |i: usize| -> Result<Money> { dec(&json!(row.get::<Option<f64>>(i)?)) };
        let ledger: i64 = row.get(0)?;
        let mut n = money(1)?;
        let after = money(3)?;
        continuous &= !matches!(row.get_ref(3)?, rusqlite::types::ValueRef::Null)
            && (previous + n - after).abs() <= tolerance;
        if let Some(oid) = credits.get(&ledger) {
            book.change(*oid, n + previous.min(ZERO));
        } else if let Some((oid, extra)) = chargebacks.get(&ledger) {
            book.change(*oid, -*extra);
        } else if n < ZERO
            && !matches!(
                row.get::<String>(2)?.as_str(),
                "grant_expiry" | "refund" | "chargeback"
            )
        {
            let usage = row.get::<Option<i64>>(5)?.filter(|i| corrected.contains(i));
            let mut spend = -n - money(4)?;
            while spend > ZERO
                && let Some(&(_, oid)) = book.active.first()
            {
                let part = spend.min(book.lots[&oid].unused);
                book.change(oid, -part);
                spend -= part;
                if let Some(id) = usage {
                    corrections.entry(id).or_default().push((oid, part));
                }
            }
        } else if let Some(id) = row.get::<Option<i64>>(6)?
            && let Some(values) = corrections.remove(&id)
        {
            for (oid, part) in values {
                let restored = n.min(part);
                book.change(oid, restored);
                n -= restored;
            }
        }
        previous = after;
        for (oid, delta) in changes.remove(&ledger).unwrap_or_default() {
            book.change(oid, delta);
        }
    }
    Ok(continuous && (previous - balance).abs() <= tolerance)
}

pub fn facts(c: &Connection, uid: i64) -> Result<Value> {
    facts_with_funds(c, uid, &wallet::funds(c, uid)?, None)
}

pub(crate) fn facts_with_funds(
    c: &Connection,
    uid: i64,
    funds: &Value,
    display: Option<HistoryStamp>,
) -> Result<Value> {
    let mut book = Book::load(c, uid)?;
    let balance = dec(&funds["balance"])?;
    let continuous = if book.lots.is_empty() {
        check_history(c, uid, balance, display)?
    } else {
        allocate(c, uid, &mut book, balance)?
    };
    let mut principal = ZERO;
    for o in book.lots.values_mut() {
        o.unused = if continuous && o.verified {
            down(o.unused.min(dec(&o.order["amount"])? - o.refunded))
        } else {
            ZERO
        };
        principal += o.unused;
    }
    let reserved = dec(&funds["reserved"])? - dec(&funds["gift_reserved"])?;
    let room =
        down(dec(&funds["available"])?.min(principal - reserved - dec(&funds["manual_frozen"])?));
    let mut total = ZERO;
    let mut items = vec![];
    for mut lot in book.lots.into_values().rev() {
        let open = lot.verified && lot.order["lock"].is_null();
        let refund = if open {
            down(room.min(lot.unused))
        } else {
            ZERO
        };
        total += refund;
        lot.order["refundable"] = amount(refund);
        lot.order["billable"] = amount(if open {
            (dec(&lot.order["pay_amount"])? - lot.returned).max(ZERO)
        } else {
            ZERO
        });
        lot.order["returned"] = amount(lot.returned);
        lot.order["refunded"] = amount(lot.refunded);
        lot.order["unused"] = amount(lot.unused);
        items.push(lot.order);
    }
    let other = (dec(&funds["cash"])? - principal - dec(&funds["after_sales"])?)
        .max(ZERO)
        .round_dp(8);
    Ok(
        json!({"items":items,"verified_history":continuous,"available":funds["available"],"reserved":amount(reserved),
        "manual_frozen":funds["manual_frozen"],"gift":funds["gifts"],"frozen":funds["after_sales"],"other":amount(other),
        "principal":amount(principal),"refundable":amount(total.min(room))}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_paid_lots_still_checks_each_transition_and_the_final_balance() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("schema.sql"))?;
        c.execute_batch(
            "INSERT INTO users(id,email,password_hash,aff_code) VALUES (1,'a','-','a');
             INSERT INTO orders(user_id,out_trade_no,amount,provider,status)
             VALUES (1,'expired',1,'mock','expired'),(1,'internal',2,'balance','completed');
             INSERT INTO credit_ledger(id,user_id,amount,reason,idem_key,balance_after,created_at)
             VALUES (1,2,99,'admin','foreign',NULL,1);",
        )?;
        assert_eq!(facts(&c, 1)?["verified_history"], true);
        c.execute_batch(
            "UPDATE users SET balance=0.3 WHERE id=1;
             INSERT INTO credit_ledger(id,user_id,amount,reason,idem_key,balance_after,created_at)
             VALUES (2,1,0.1,'admin','a',0.1,5),(3,1,0.2,'admin','b',0.3,1);",
        )?;
        let funds = wallet::funds(&c, 1)?;
        let result = facts_with_funds(&c, 1, &funds, None)?;
        assert_eq!(result, facts(&c, 1)?);
        assert_eq!(result["items"], json!([]));
        assert_eq!(result["verified_history"], true);
        assert_eq!(result["principal"], 0.0);
        assert_eq!(result["refundable"], 0.0);
        assert_eq!(result["other"], 0.3);
        for (after, verified) in [
            (Some(0.10000001), true),
            (Some(0.10000002), false),
            (None, false),
        ] {
            c.execute(
                "UPDATE credit_ledger SET balance_after=? WHERE id=2",
                [after],
            )?;
            assert_eq!(facts(&c, 1)?["verified_history"], verified);
        }
        c.execute_batch(
            "UPDATE credit_ledger SET balance_after=0.1 WHERE id=2;
             UPDATE users SET balance=0.31 WHERE id=1;",
        )?;
        assert_eq!(facts(&c, 1)?["verified_history"], false);
        Ok(())
    }

    #[test]
    fn no_lots_matches_full_replay_for_legacy_adjustments_and_malformed_money() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("schema.sql"))?;
        c.execute_batch(
            r#"INSERT INTO credit_ledger(id,user_id,amount,reason,idem_key,balance_after,meta)
             VALUES (1,1,1,'grant','a',1,NULL),(2,1,-1,'usage','b',0,'{"request_id":"hit"}');
             INSERT INTO wallet_holds(user_id,request_id,model,policy,quote,created_at,units,
                estimate,reserved,gift_reserved,key_reserved,state,gift_used)
             VALUES (1,'hit','m','balance','{}',1,1,0,0,0,0,'settled',0.25),
                    (2,'hit','m','balance','{}',1,1,0,0,0,0,'settled',1e40);"#,
        )?;
        let compare = |expected| {
            let narrow = check_history(&c, 1, ZERO, None).map_err(|e| e.0);
            let full = allocate(&c, 1, &mut Book::default(), ZERO).map_err(|e| e.0);
            assert_eq!(narrow, full);
            assert_eq!(narrow, expected);
        };
        compare(Ok(true));
        c.execute_batch(
            "INSERT INTO usage_adjustments(usage_id,amount,ledger_id)
             VALUES (2,1,1),(3,1,1);",
        )?;
        compare(Ok(false));
        c.execute_batch(
            "UPDATE credit_ledger SET balance_after=NULL WHERE id=1;
             UPDATE wallet_holds SET gift_used=1e40 WHERE user_id=1;",
        )?;
        compare(Err(StatusCode::CONFLICT));
        c.execute_batch(
            "UPDATE wallet_holds SET gift_used=0 WHERE user_id=1;
             UPDATE credit_ledger SET amount=1e40 WHERE id=2;",
        )?;
        compare(Err(StatusCode::CONFLICT));
        Ok(())
    }
}
