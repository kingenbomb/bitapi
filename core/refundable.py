"""按原充值单找可退本金。读取账本与已结算的赠款分配，不重算历史费率。"""

from bisect import insort
from collections import defaultdict
from decimal import Decimal, ROUND_DOWN
import json
import time

from core import wallet
from core.cases import check

SCHEMA = """
CREATE TABLE IF NOT EXISTS mock_returns(execution TEXT PRIMARY KEY, reply TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS service_locks(
 case_id INTEGER NOT NULL, order_id INTEGER NOT NULL, user_id INTEGER NOT NULL,
 kind TEXT NOT NULL, amount REAL NOT NULL, unit TEXT NOT NULL, paid REAL NOT NULL,
 locked REAL NOT NULL, start_ledger INTEGER NOT NULL, end_ledger INTEGER,
 state TEXT NOT NULL, execution TEXT UNIQUE, receipt TEXT, ledger_id INTEGER,
 PRIMARY KEY(case_id,order_id));
CREATE UNIQUE INDEX IF NOT EXISTS ux_service_locked ON service_locks(order_id) WHERE state='locked';
CREATE INDEX IF NOT EXISTS ix_service_locked_user ON service_locks(user_id,state);
CREATE TABLE IF NOT EXISTS service_decisions(
 case_id INTEGER PRIMARY KEY, maker INTEGER NOT NULL, policy TEXT NOT NULL, amount REAL NOT NULL,
 reason TEXT NOT NULL, reviewer INTEGER, decision TEXT, reviewed_at INTEGER, executor INTEGER,
 execution_at INTEGER, ledger_id INTEGER);
CREATE TABLE IF NOT EXISTS service_invoices(
 case_id INTEGER PRIMARY KEY, buyer TEXT NOT NULL,seller TEXT NOT NULL,unit TEXT NOT NULL,
 total REAL NOT NULL, document TEXT, red_document TEXT);
CREATE UNIQUE INDEX IF NOT EXISTS ix_invoice_doc ON service_invoices(document);
CREATE TABLE IF NOT EXISTS usage_adjustments(
 usage_id INTEGER PRIMARY KEY,case_id INTEGER UNIQUE, amount REAL NOT NULL, ledger_id INTEGER,
 hold_id INTEGER UNIQUE);
CREATE TABLE IF NOT EXISTS rebate_recoveries(
 order_id INTEGER NOT NULL,case_id INTEGER NOT NULL,amount REAL NOT NULL,ledger_id INTEGER,
 PRIMARY KEY(order_id,case_id));
"""


def dec(value):
    return Decimal(str(value or 0))


def down(amount, precision="0.00000001"):
    return max(Decimal(0), amount.quantize(Decimal(precision), rounding=ROUND_DOWN))


def bank_receipt(c, uid, order_id, reference, amount):
    return uid < 0 and c.execute(
        """SELECT 1 FROM org_receipts b JOIN org_orders x ON x.order_id=b.order_id
          JOIN checkout_quotes q ON q.order_id=x.order_id JOIN orders o ON o.id=x.order_id
          WHERE b.state='matched' AND b.order_id=? AND b.reference=? AND b.amount=?
          AND b.payer=x.payer AND b.registration=x.registration AND x.org_id=?
          AND b.kind=q.kind AND o.user_id=q.user_id AND o.user_id=-x.org_id
          AND o.status='completed' AND o.amount=b.amount AND o.pay_amount=b.amount""",
        (order_id, reference, amount, -uid),
    ).fetchone() is not None


def _basis(c, uid):
    rows = c.execute(
        """SELECT o.id,o.out_trade_no,o.provider,o.amount,o.pay_amount,o.pay_amount_cny,
      o.pay_amount_mao,o.pay_merchant_id,o.payment_trade_no,o.paid_at,o.completed_at,
      COALESCE(q.kind,'recharge') kind, p.id period, l.id ledger_id, l.amount credited
      FROM orders o LEFT JOIN checkout_quotes q ON q.order_id=o.id
      LEFT JOIN subscription_periods p ON p.business_key=o.out_trade_no AND p.subscription_id IN (SELECT id FROM customer_subscriptions WHERE user_id=o.user_id)
      LEFT JOIN credit_ledger l ON l.idem_key='recharge:'||o.out_trade_no AND l.reason='recharge'
        AND l.user_id=o.user_id
      WHERE o.user_id=? AND o.status='completed' AND o.provider<>'balance' ORDER BY o.id""",
        (uid,),
    )
    result = {}
    for row in rows:
        r = dict(row)
        provider = r["provider"]
        quoted = {"sandbox_bank": r["amount"], "mock": r["amount"], "epay": r["pay_amount_cny"], "alipay": r["pay_amount_cny"], "wechat": r["pay_amount_cny"], "baipiao": r["pay_amount_mao"]}.get(
            provider
        )
        unit = {"sandbox_bank": "USD", "mock": "USD", "epay": "CNY", "alipay": "CNY", "wechat": "CNY", "baipiao": "毛"}.get(provider)
        valid = bool(
            unit
            and (provider != "sandbox_bank" or (
                r["pay_merchant_id"] == "sandbox_bank"
                and bank_receipt(c, uid, r["id"], r["payment_trade_no"], r["pay_amount"])
            ))
            and r["payment_trade_no"]
            and r["paid_at"]
            and r["completed_at"]
            and (
                provider != "mock"
                or (r["payment_trade_no"] == "MOCK-" + r["out_trade_no"] and r["pay_merchant_id"] == "mock")
            )
            and r["pay_merchant_id"]
            and quoted
            and quoted == r["pay_amount"]
            and quoted > 0
            and r["amount"] > 0
            and (r["credited"] == r["amount"] if r["kind"] == "recharge" else r["period"])
        )
        result[r["id"]] = {
            k: r[k]
            for k in (
                "id",
                "out_trade_no",
                "provider",
                "amount",
                "pay_amount",
                "kind",
                "completed_at",
                "ledger_id",
            )
        }
        result[r["id"]].update(unit=unit, verified=valid, refunded=Decimal(0), returned=Decimal(0), lock=None)
    return result


def facts(c, uid):
    """以锁定当时的账本位置隔离本金，期间其他消费不能挪用该笔冻结。"""
    orders = _basis(c, uid)
    funds = wallet.balances(c, uid)
    by_entry = {o["ledger_id"]: o["id"] for o in orders.values() if o["verified"] and o["kind"] == "recharge"}
    changes = defaultdict(list)
    chargebacks = {}
    for item in c.execute("SELECT * FROM service_locks WHERE user_id=? ORDER BY case_id", (uid,)):
        oid = item["order_id"]
        if oid not in orders:
            continue
        source = orders[oid]
        if item["state"] == "locked":
            source["lock"] = item["kind"]
        if item["kind"] == "invoice":
            continue
        changes[item["start_ledger"]].append((oid, -dec(item["locked"])))
        if item["state"] == "released":
            changes[item["end_ledger"]].append((oid, dec(item["locked"])))
        if item["state"] == "settled":
            if item["kind"] == "chargeback":
                chargebacks[item["ledger_id"]] = (oid, dec(item["amount"]) - dec(item["locked"]))
            source["refunded"] += dec(item["amount"])
            source["returned"] += dec(item["paid"])

    # 按实际入账顺序只遍历仍有余额的原单。冲正或解冻后恢复到原位置。
    lots = {}
    active = []

    def change_lot(oid, delta):
        if not orders[oid]["verified"] or not orders[oid]["ledger_id"]:
            return
        key = (orders[oid]["ledger_id"], oid)
        before = lots.get(oid, Decimal(0))
        after = max(Decimal(0), before + delta)
        if after and not before:
            insort(active, key)
        elif before and not after:
            active.remove(key)
        lots[oid] = after

    consumed = {}
    corrected_ids = {
        r[0]
        for r in c.execute(
            """SELECT a.usage_id FROM usage_adjustments a
        JOIN credit_ledger l ON a.ledger_id=l.id WHERE l.user_id=?""",
            (uid,),
        )
    }
    previous = Decimal(0)
    continuous = True
    rows = c.execute(
        """SELECT l.id,l.amount,l.reason,l.balance_after,h.gift_used, h.usage_id,
         a.usage_id AS corrected FROM credit_ledger l
         LEFT JOIN wallet_holds h ON h.user_id=l.user_id AND l.reason='usage'
           AND h.request_id=CASE WHEN json_valid(l.meta) THEN json_extract(l.meta,'$.request_id') END
         LEFT JOIN usage_adjustments a ON l.id=a.ledger_id
         WHERE l.user_id=? ORDER BY l.id""",
        (uid,),
    )
    for row in rows:
        amount = dec(row["amount"])
        reason = row["reason"]
        if row["balance_after"] is None or abs(previous + amount - dec(row["balance_after"])) > Decimal(
            "0.00000001"
        ):
            continuous = False
        if row["id"] in by_entry:
            change_lot(by_entry[row["id"]], amount + min(Decimal(0), previous))
        elif row["id"] in chargebacks:
            oid, extra = chargebacks[row["id"]]
            change_lot(oid, -extra)
        elif amount < 0 and reason not in ("grant_expiry", "refund", "chargeback"):
            spend = -amount - dec(row["gift_used"])
            while active and spend > 0:
                oid = active[0][1]
                part = min(spend, lots[oid])
                change_lot(oid, -part)
                spend -= part
                if row["usage_id"] in corrected_ids and part:
                    consumed.setdefault(row["usage_id"], []).append((oid, part))
        elif row["corrected"]:
            for oid, part in consumed.get(row["corrected"], []):
                value = min(amount, part)
                change_lot(oid, value)
                amount -= value
        previous = dec(row["balance_after"])
        for oid, delta in changes.get(row["id"], []):
            change_lot(oid, delta)
    continuous = continuous and abs(previous - dec(funds["balance"])) <= Decimal("0.00000001")
    # 先保留在途调用的非赠款部分和手工冻结。不可追溯的赠送/补偿不能抵销预占。
    held = dec(funds["reserved"]) - dec(funds["gift_reserved"]) + dec(funds["manual_frozen"])
    for oid, o in orders.items():
        available = max(Decimal(0), dec(o["amount"]) - o["refunded"])
        usable = max(Decimal(0), lots.get(oid, Decimal(0))) if continuous and o["verified"] else Decimal(0)
        o["unused"] = float(down(min(available, usable)))
    principal = sum((dec(o["unused"]) for o in orders.values()), Decimal(0))
    room = down(min(dec(funds["available"]), principal - held))
    for o in orders.values():
        unused = dec(o["unused"])
        o["refundable"] = float(down(min(room, unused))) if not o["lock"] else 0
        o["billable"] = (
            float(max(Decimal(0), dec(o["pay_amount"]) - o["returned"]))
            if o["verified"] and not o["lock"]
            else 0
        )
        o["returned"] = float(o["returned"])
        o["refunded"] = float(o["refunded"])
    total = min(room, sum((dec(o["refundable"]) for o in orders.values()), Decimal(0)))
    return {
        "items": list(orders.values())[::-1],
        "verified_history": continuous,
        "available": funds["available"],
        "reserved": funds["reserved"] - funds["gift_reserved"],
        "manual_frozen": funds["manual_frozen"],
        "gift": funds["gifts"],
        "frozen": funds["after_sales"],
        "other": round(max(0.0, funds["cash"] - float(principal) - funds["after_sales"]), 8),
        "refundable": float(total),
        "principal": float(principal),
    }


def receipt_share(o, amount):
    """按原实付比例累计取整，末笔补齐尾差。"""
    total = dec(o["pay_amount"])
    if o["provider"] in ("mock","sandbox_bank"):
        return float(amount)
    paid = down(
        (dec(o["refunded"]) + amount) * total / dec(o["amount"]), "1" if o["unit"] == "毛" else "0.01"
    )
    result = paid - dec(o["returned"])
    check(result > 0, "折算原渠道金额不足最小支付单位，请核对金额")
    return float(result)


def lock(c, cid, uid, kind, o, amount, paid, frozen):
    check(not o["lock"], "该笔付款已被开票、退款或拒付占用")
    mark = c.execute("SELECT COALESCE(MAX(id),0) FROM credit_ledger WHERE user_id=?", (uid,)).fetchone()[0]
    key = f"AS-{cid}-{o['id']}" if kind != "invoice" else None
    c.execute(
        """INSERT INTO service_locks(case_id,order_id,user_id,kind,amount,unit,paid,
      locked,start_ledger,state,execution) VALUES(?,?,?,?,?,?,?,?,?,'locked',?)""",
        (cid, o["id"], uid, kind, float(amount), o["unit"], paid, float(frozen), mark, key),
    )


def release(c, cid):
    c.execute(
        """UPDATE service_locks SET state='released',end_ledger=(
         SELECT COALESCE(MAX(id),0) FROM credit_ledger WHERE user_id=service_locks.user_id)
         WHERE case_id=? AND state='locked'""",
        (cid,),
    )


def lines(c, cid):
    return [
        dict(r)
        for r in c.execute(
            """SELECT s.*,o.out_trade_no,o.provider,o.payment_trade_no,o.pay_merchant_id,
         o.amount original FROM service_locks s JOIN orders o ON s.order_id=o.id
         WHERE case_id=? ORDER BY order_id""",
            (cid,),
        )
    ]


def plan(c, r, amount):
    check(amount and amount > 0, "请填写拟退金额")
    amount = dec(amount)
    user_limit = json.loads(r["evidence"]).get("requested")
    check(not user_limit or amount <= dec(user_limit), "超过客户申请金额")
    basis = facts(c, r["user_id"])
    check(basis["verified_history"], "历史流水缺少连续凭据，请先人工核对")
    check(amount <= dec(basis["refundable"]), "可退实付余额不足，请核对消费、预占、开票和冻结")
    parts = []
    for o in reversed(basis["items"]):
        if r["order_no"] and r["order_no"] != o["out_trade_no"]:
            continue
        take = min(amount, dec(o["refundable"]))
        if not take:
            continue
        parts.append((o, take, receipt_share(o, take)))
        amount -= take
        if not amount:
            break
    check(not amount, "原订单无足够的可退实付余额")
    return parts


def recover_rebate(db, c, line):
    oid, cid = line["order_id"], line["case_id"]
    row = c.execute("SELECT * FROM order_rebates WHERE order_id=?", (oid,)).fetchone()
    if not row or row["refund_ref"]:
        return None
    backed = dec(
        c.execute(
            "SELECT SUM(amount) FROM service_locks WHERE order_id=? AND state='settled'", (oid,)
        ).fetchone()[0]
    )
    prior = dec(c.execute("SELECT SUM(amount) FROM rebate_recoveries WHERE order_id=?", (oid,)).fetchone()[0])
    full = backed >= dec(line["original"]) - Decimal("0.00000001")
    amount = (
        dec(row["amount"]) if full else down(dec(row["amount"]) * backed / dec(line["original"]))
    ) - prior
    ledger = None
    if amount > 0:
        if row["ledger_id"]:
            ledger, created = db.apply_credit(
                row["owner"],
                -float(amount),
                "rebate_reversal",
                f"rebate-return:{cid}:{oid}",
                {"order_id": oid, "original": row["ledger_id"], "case_id": cid},
                transaction=c,
            )
            check(created, "返利已冲正，请核对原记录")
        c.execute(
            "INSERT INTO rebate_recoveries VALUES(?,?,?,?)",
            (oid, cid, float(amount), ledger and ledger["id"]),
        )
    if full:
        c.execute(
            "UPDATE order_rebates SET refund_ref=?,reversed_at=?,reversal_ledger=? WHERE id=?",
            (line["execution"], int(time.time()), ledger and ledger["id"], row["id"]),
        )
    return ledger
