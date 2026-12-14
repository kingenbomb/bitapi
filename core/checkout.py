"""报价确认、原单续付和收款核对。支付适配器在持有 SQLite 写锁前运行。"""

from decimal import Decimal
import hashlib
import json
import math
import secrets
import threading
import time

import config
from core import site_settings as settings, subscriptions
from core.credit import publish_balance_change
from core.payments import get_provider
from core.wallet import Conflict, _dump, balances

_QR_LOCKS = [threading.Lock() for _ in range(32)]
CNY_PROVIDERS = ("epay", "wechat", "alipay")

SCHEMA = """
CREATE TABLE IF NOT EXISTS checkout_rules(
 id INTEGER PRIMARY KEY, spec TEXT NOT NULL, actor INTEGER NOT NULL, created_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS checkout_quotes(
 token TEXT PRIMARY KEY, user_id INTEGER NOT NULL, kind TEXT NOT NULL, version_id INTEGER,
 subscription_id INTEGER, previous INTEGER, terms TEXT NOT NULL, created_at INTEGER NOT NULL,
 expires_at INTEGER NOT NULL, order_id INTEGER UNIQUE, pay_url TEXT, cancelled_at INTEGER);
CREATE INDEX IF NOT EXISTS ix_quotes_owner ON checkout_quotes(user_id,created_at);
CREATE TABLE IF NOT EXISTS payment_checks(
 id INTEGER PRIMARY KEY, provider TEXT NOT NULL, trade_no TEXT, out_trade_no TEXT,
 unit TEXT, amount TEXT, reason TEXT NOT NULL, origin TEXT NOT NULL,
 created_at INTEGER NOT NULL, reviewer INTEGER, note TEXT, reviewed_at INTEGER);
CREATE INDEX IF NOT EXISTS ix_checks_trade ON payment_checks(out_trade_no,id);
CREATE TABLE IF NOT EXISTS payment_cancellations(order_id INTEGER PRIMARY KEY,user_id INTEGER,at INTEGER);
CREATE INDEX IF NOT EXISTS ix_cancellations ON payment_cancellations(user_id,at);
CREATE INDEX IF NOT EXISTS ix_receipt_trade ON orders(provider,payment_trade_no);
"""


def rules(c):
    row = c.execute("SELECT * FROM checkout_rules ORDER BY id DESC LIMIT 1").fetchone()
    if row:
        return dict(json.loads(row["spec"]), revision=row["id"])
    return dict(
        revision=0,
        ttl=config.ORDER_TTL,
        pending_limit=0,
        cancel_limit=0,
        title="bit-api",
        recharge_channels=[],
        subscription_channels=[],
    )


def channels(c, kind):
    from core import site_release
    if not site_release.enabled(c,"recharge" if kind=="recharge" else "purchases"):
        return []
    allowed = rules(c)["recharge_channels" if kind == "recharge" else "subscription_channels"]
    result = []
    for name in settings.payment_providers() if settings.payment_enabled() else ():
        provider = get_provider(name)
        if not provider or (allowed and name not in allowed):
            continue
        # 只有可在本地确定完整报价的渠道进入确认流程。
        if name not in (*CNY_PROVIDERS, "mock"):
            if kind == "recharge":
                result.append(
                    {"value": name, "label": getattr(provider, "display_name", name), "legacy": True}
                )
            continue
        if hasattr(provider, "_ready") and not provider._ready():
            continue
        result.append({"value": name, "label": provider.display_name or name})
    if kind != "recharge":
        result.insert(0, {"value": "balance", "label": "钱包余额 (USD)"})
    return result


def check_pending(c, uid, now, policy):
    limit = policy["pending_limit"]
    if (
        limit
        and c.execute(
            """SELECT COUNT(*) FROM orders WHERE user_id=? AND status='pending'
        AND (expires_at=0 OR expires_at IS NULL OR expires_at>?)""",
            (uid, now),
        ).fetchone()[0]
        >= limit
    ):
        raise Conflict("待支付订单过多，请先完成或取消已有订单")


def _stamp(c):
    rows = c.execute("""SELECT key,value FROM settings WHERE key IN
         ('payment_providers','site_url','min_topup','payment_enabled') OR key LIKE 'epay_%'
         OR key LIKE 'alipay_%' OR key LIKE 'wechat_%' ORDER BY key""").fetchall()
    return hashlib.sha256(_dump([tuple(r) for r in rows]).encode()).hexdigest()


def _payment(c, uid, kind, amount, provider, number, policy):
    if provider not in {v["value"] for v in channels(c, kind) if not v.get("legacy")}:
        raise Conflict("所选支付方式不可用，请重新选择")
    if provider == "balance":
        return dict(unit="USD", pay=amount, merchant=None), None
    try:
        info = get_provider(provider).create_payment(
            dict(
                id=number,
                amount=amount,
                out_trade_no=number,
                user_id=uid,
                checkout=True,
                payment_title=policy["title"] + "-" + number,
            )
        )
    except Exception as exc:
        raise Conflict("无法创建支付报价，请核对渠道配置") from exc
    if provider == "mock":
        return dict(unit="USD", pay=amount, merchant="mock"), info["pay_url"]
    unit, pay = "CNY", info.get("amount_cny")
    if (
        not info.get("merchant_id")
        or not isinstance(pay, (int, float))
        or isinstance(pay, bool)
        or not math.isfinite(pay)
        or pay < 0.01
    ):
        raise Conflict("未取得有效收款报价")
    return dict(unit=unit, pay=pay, merchant=str(info["merchant_id"])), info["pay_url"]


def preview(db, uid, req):
    from core.orders import _out_trade_no

    c, now = db._conn(), int(time.time())
    kind, vid, target = req.kind, req.version_id, req.subscription_id
    seat = getattr(req, "seat_member_id", None)
    beneficiary = uid
    if seat:
        from core import teams
        if kind != "purchase" or req.provider != "balance":
            raise Conflict("团队席位只支持负责人使用余额为成员购买新套餐")
        beneficiary = teams.seat_recipient(c, uid, seat, now)
    previous, revision = None, None
    if kind == "recharge":
        if vid or target or not req.amount or req.amount < settings.min_topup():
            raise Conflict("请核对充值金额和最低充值额")
        amount, name = req.amount, "充值余额"
    else:
        if req.amount is not None or not vid or (kind == "upgrade") != bool(target):
            raise Conflict("请选择商品版本和对应的订阅")
        product, previous = subscriptions.terms(c, beneficiary, vid, target, now)
        amount, name, revision = product["spec"]["price"], product["name"], product["revision"]
    if Decimal(str(amount)).as_tuple().exponent < -2:
        raise Conflict("美元金额最多两位小数")
    policy, number = rules(c), _out_trade_no()
    stamp = _stamp(c)
    payment, _ = _payment(c, uid, kind, amount, req.provider, number, policy)
    details = dict(
        name=name,
        amount=amount,
        provider=req.provider,
        number=number,
        revision=revision,
        rules=policy["revision"],
        stamp=stamp,
        seat_member_id=seat,
        seat_user_id=beneficiary if seat else None,
        **payment,
    )
    token = secrets.token_urlsafe(24)
    expires = now + min(policy["ttl"], 1800)
    if target:
        expires = min(expires, subscriptions.current(c, uid, target)["ends_at"])
    with c:
        c.execute(
            """INSERT INTO checkout_quotes(token,user_id,kind,version_id,subscription_id,previous,
            terms,created_at,expires_at) VALUES(?,?,?,?,?,?,?,?,?)""",
            (token, uid, kind, vid, target, previous, _dump(details), now, expires),
        )
    return dict(
        quote_id=token,
        seat_member_id=seat,
        seat_user_id=details["seat_user_id"],
        kind=kind,
        user_id=uid,
        version_id=vid,
        subscription_id=target,
        expires_at=expires,
        amount=amount,
        name=name,
        unit=payment["unit"],
        pay=payment["pay"],
        provider=req.provider,
    )


def _quote(c, uid, token):
    q = c.execute("SELECT * FROM checkout_quotes WHERE user_id=? AND token=?", (uid, token)).fetchone()
    if not q:
        raise Conflict("报价不存在")
    return q


def confirm(db, uid, token):
    c = db._conn()
    quote = _quote(c, uid, token)
    if quote["order_id"]:
        return quote["order_id"]
    data = json.loads(quote["terms"])
    kind = quote["kind"]
    provider, number, amount = data["provider"], data["number"], data["amount"]
    policy = rules(c)
    payment, url = _payment(c, uid, kind, amount, provider, number, policy)
    debit = None
    with c:
        c.execute("BEGIN IMMEDIATE")
        now = int(time.time())
        q = _quote(c, uid, token)
        if q["order_id"]:
            return q["order_id"]
        if (
            now >= q["expires_at"]
            or rules(c)["revision"] != data["rules"]
            or data["stamp"] != _stamp(c)
            or any(data[k] != value for k, value in payment.items())
        ):
            raise Conflict("报价过期或收款配置已变化，请重新确认")
        from core import site_release
        if not site_release.enabled(c,"recharge" if kind=="recharge" else "purchases"):
            raise Conflict("站点已暂停此类交易")
        seat, beneficiary = data.get("seat_member_id"), uid
        if seat:
            from core import teams
            beneficiary = teams.seat_recipient(c, uid, seat, now)
            if beneficiary != data["seat_user_id"]:
                raise Conflict("席位使用人已变化，请重新报价")
        if kind != "recharge":
            product, previous = subscriptions.terms(c, beneficiary, q["version_id"], q["subscription_id"], now)
            if product["revision"] != data["revision"] or previous != q["previous"]:
                raise Conflict("成交条件已变更，请重新选择")
            pending = c.execute(
                """SELECT v.spec FROM checkout_quotes x JOIN orders o ON o.id=x.order_id
                JOIN sales_versions v ON v.id=x.version_id WHERE x.user_id=? AND
                ((o.status='pending' AND o.expires_at>?) OR o.status IN ('paid','recharging'))""",
                (beneficiary, now),
            )
            if any(json.loads(row[0])["family"] == product["spec"]["family"] for row in pending):
                raise Conflict("同系列已有待付或待履约订单，请先处理原单")
        if provider != "balance":
            check_pending(c, uid, now, policy)
        oid = db.create_order(
            uid,
            number,
            amount,
            provider,
            expires_at=now + policy["ttl"],
            recharge_code="PAY-" + number if kind == "recharge" else None,
            transaction=c,
        )
        c.execute(
            """UPDATE orders SET pay_amount_cny=?,pay_merchant_id=? WHERE id=?""",
            (
                payment["pay"] if provider in CNY_PROVIDERS else None,
                payment["merchant"],
                oid,
            ),
        )
        c.execute("UPDATE checkout_quotes SET order_id=?,pay_url=? WHERE token=?", (oid, url, token))
        if provider == "balance":
            if balances(c, uid)["available"] + 1e-12 < amount:
                raise Conflict("可用余额不足，冻结、预占与赠款不能购买订阅")
            debit, created = db.apply_credit(
                uid,
                -amount,
                "subscription",
                "subscription:" + number,
                {"order_id": oid, "out_trade_no": number, "version_id": q["version_id"],
                 **({"seat_member_id":seat, "seat_user_id":beneficiary} if seat else {})},
                transaction=c,
            )
            if not created:
                raise Conflict("订阅扣款已存在")
            sid = subscriptions.activate(
                c,
                beneficiary,
                q["version_id"],
                number,
                "team_seat" if seat else kind,
                amount,
                now,
                target=q["subscription_id"],
                previous=q["previous"],
                ledger_id=debit["id"],
            )
            if seat:
                c.execute("INSERT INTO team_seats(subscription_id,member_id) VALUES(?,?)",(sid,seat))
            c.execute(
                "UPDATE orders SET status='completed',paid_at=?,completed_at=?,pay_amount=? WHERE id=?",
                (now, now, amount, oid),
            )
    if debit:
        publish_balance_change(debit)
    return oid


def record(c, provider, payment, reason, origin, number=None):
    # 只保留核对所需的字段，不保存签名、支付链接和原始通知。
    val = payment.get("amount_cny") if provider in CNY_PROVIDERS else payment.get("amount")
    unit = "CNY" if provider in CNY_PROVIDERS else "USD" if provider == "mock" else None
    fields = (
        provider,
        str(payment.get("trade_no") or "")[:140],
        str(payment.get("out_trade_no") or number or "")[:140],
        unit,
        None if val is None else str(val)[:48],
        reason,
        origin,
    )
    # 同一回执被多次查询或通知时，保留首次核对及人工结论。
    c.execute(
        """INSERT INTO payment_checks(provider,trade_no,out_trade_no,unit,amount,reason,origin,created_at)
        SELECT ?,?,?,?,?,?,?,? WHERE NOT EXISTS(SELECT 1 FROM payment_checks WHERE provider=? AND trade_no=?
        AND out_trade_no=? AND unit IS ? AND amount IS ? AND reason=? AND origin=?)""",
        (*fields, int(time.time()), *fields),
    )


def note(db, provider, receipt, reason, origin="notify"):
    with db._conn() as c:
        record(c, provider, receipt, reason, origin)


def accept(db, order, receipt, origin):
    from core.orders import _payment_matches

    name = order["provider"]
    with db._conn() as c:
        c.execute("BEGIN IMMEDIATE")
        row = c.execute("SELECT * FROM orders WHERE id=?", (order["id"],)).fetchone()
        order = dict(row)
        if not _payment_matches(order, receipt):
            reason = "商户、单号或金额不匹配"
            if not receipt.get("pid"):
                reason = "缺少商户身份"
            elif name == "mock" and not receipt.get("payer"):
                reason = "缺少付款人身份"
            record(c, name, receipt, reason, origin)
            return False
        trade = receipt.get("trade_no")
        if order["status"] == "cancelled":
            record(c, name, receipt, "取消后收到付款", origin)
            return False
        quoted = c.execute(
            "SELECT 1 FROM checkout_quotes WHERE order_id=? AND terms<>'{}'", (order["id"],)
        ).fetchone()
        if (
            quoted
            and name in CNY_PROVIDERS
            and Decimal(str(receipt["amount_cny"])) != Decimal(str(order["pay_amount_cny"]))
        ):
            record(c, name, receipt, "实收与确认报价不符", origin)
            return False
        if name in CNY_PROVIDERS or (name == "mock" and order["pay_merchant_id"]):
            other = c.execute(
                """SELECT id FROM orders WHERE provider=? AND payment_trade_no=?
                AND pay_merchant_id IS ? AND id<>?""",
                (name, trade, order["pay_merchant_id"], order["id"]),
            ).fetchone()
            if other or (order["payment_trade_no"] and trade != order["payment_trade_no"]):
                record(c, name, receipt, "渠道交易号与原单冲突", origin)
                return False
        if order["status"] in ("paid", "recharging", "completed"):
            return True
        if quoted and order["expires_at"] and order["expires_at"] <= time.time():
            record(c, name, receipt, "订单超时后收到付款", origin)
            return False
        paid = receipt.get("amount_cny") if order["pay_amount_cny"] is not None else receipt.get("amount")
        if not db.mark_order_paid(order["out_trade_no"], trade, paid, transaction=c):
            record(c, name, receipt, "订单状态不允许自动入账", origin)
            return False
        record(c, name, receipt, "matched", origin)
    return True


def cancel(db, uid, oid):
    with db._conn() as c:
        c.execute("BEGIN IMMEDIATE")
        now, limit = int(time.time()), rules(c)["cancel_limit"]
        if (
            limit
            and c.execute(
                "SELECT COUNT(*) FROM payment_cancellations WHERE user_id=? AND at>?", (uid, now - 3600)
            ).fetchone()[0]
            >= limit
        ):
            raise Conflict("已达到每小时取消上限")
        if not c.execute(
            """UPDATE orders SET status='cancelled' WHERE id=? AND user_id=? AND status='pending'
                         AND (expires_at=0 OR expires_at>?)""",
            (oid, uid, now),
        ).rowcount:
            raise Conflict("只可取消本人的待支付订单")
        c.execute("INSERT INTO payment_cancellations VALUES(?,?,?)", (oid, uid, now))
        c.execute("UPDATE checkout_quotes SET cancelled_at=? WHERE order_id=?", (now, oid))


def _payment_qr(db, uid, oid):
    # 只在用户确认报价后请求支付二维码。等待渠道期间不占用 SQLite 写锁。
    with _QR_LOCKS[oid % len(_QR_LOCKS)]:
        c = db._conn()
        row = c.execute("""SELECT o.*,q.pay_url FROM orders o JOIN checkout_quotes q ON q.order_id=o.id
                         WHERE o.id=? AND o.user_id=? AND o.status='pending' AND o.expires_at>?""",
                        (oid, uid, int(time.time()))).fetchone()
        if not row or not settings.payment_enabled() or row["provider"] not in settings.payment_providers():
            raise Conflict("当前订单已不可支付，请刷新后核对")
        if row["pay_url"]:
            return row["pay_url"]
        provider = get_provider(row["provider"])
        cfg = provider._settings()
        if row["pay_merchant_id"] != provider.merchant(cfg):
            raise Conflict("商户信息已变更，请核对原单")
        try:
            code = provider.qr(cfg, dict(row, title=rules(c)["title"] + "-" + row["out_trade_no"]))
        except Exception as exc:
            raise Conflict("订单已创建，暂未获取付款码。请在订单中查单或继续支付，避免重复下单") from exc
        with c:
            if not c.execute("""UPDATE checkout_quotes SET pay_url=? WHERE order_id=? AND EXISTS(
                SELECT 1 FROM orders WHERE id=? AND status='pending' AND expires_at>?)""",
                (code, oid, oid, int(time.time()))).rowcount:
                raise Conflict("订单状态已变化，请刷新核对")
        return code


def order_details(db, uid, oid, *, resume=False):
    row = (
        db._conn()
        .execute(
            """SELECT o.id,o.user_id,o.out_trade_no,o.amount,o.pay_amount,o.pay_amount_cny,
        o.pay_amount_mao,o.provider,o.created_at,o.expires_at,o.status,o.paid_at,o.completed_at,
        COALESCE(q.kind,'recharge') AS kind,q.version_id,q.pay_url,v.name,p.subscription_id,
        json_extract(q.terms,'$.seat_user_id') AS seat_user_id
        FROM orders o LEFT JOIN checkout_quotes q ON q.order_id=o.id
        LEFT JOIN sales_versions v ON v.id=q.version_id
        LEFT JOIN subscription_periods p ON p.business_key=o.out_trade_no
        WHERE o.id=? AND o.user_id=?""",
            (oid, uid),
        )
        .fetchone()
    )
    if not row:
        raise Conflict("订单不存在")
    item = dict(row)
    url = item.pop("pay_url")
    if item["status"] == "pending" and item["expires_at"] and item["expires_at"] <= time.time():
        item["status"] = "expired"
    if resume and item["status"] == "pending":
        if item["provider"] in ("alipay", "wechat"):
            item["qr_code"] = _payment_qr(db, uid, oid)
            return item
        if not settings.payment_enabled() or not url or item["provider"] not in settings.payment_providers():
            raise Conflict("原收银链接不可用，请先查单")
        item["pay_url"] = url
    return item


def requery(db, order):
    from core.orders import settle_query

    if order["provider"] not in settings.payment_providers():
        raise Conflict("渠道已停用")
    provider = get_provider(order["provider"])
    if not provider:
        raise Conflict("渠道不可用")
    try:
        result = provider.query_order(order["out_trade_no"])
    except Exception as exc:
        raise Conflict("渠道查询暂不可用，请稍后再次查单") from exc
    if result and result.get("status") == "paid":
        settle_query(db, order, result)
    return order_details(db, order["user_id"], order["id"])


def workspace(c, uid, number, status, offset, view, *, provider="", kind="", trade_no="",
              since=0, until=0, subscription_id=None):
    now = int(time.time())
    if view == "subscriptions":
        sql = subscriptions._CURRENT + " WHERE 1=1"
        args = []
        if uid:
            sql += " AND s.user_id=?"
            args.append(uid)
        if subscription_id:
            sql += " AND s.id=?"
            args.append(subscription_id)
        if since:
            sql += " AND p.starts_at>=?"
            args.append(since)
        if until:
            sql += " AND p.starts_at<?"
            args.append(until)
        if status:
            sql += """ AND CASE WHEN p.starts_at>? THEN 'scheduled' WHEN p.ends_at<=? THEN 'expired'
                       ELSE 'active' END=?"""
            args.extend((now, now, status))
        stats = dict(
            c.execute(
                """SELECT COUNT(*) AS total,COUNT(DISTINCT user_id) AS customers,
            COALESCE(SUM(auto_renew),0) AS renewals FROM ("""
                + sql
                + ")",
                args,
            ).fetchone()
        )
        rows = c.execute(sql + " ORDER BY s.id DESC LIMIT 20 OFFSET ?", (*args, offset)).fetchall()
        return dict(
            stats, items=[subscriptions.describe(c, dict(r, spec=json.loads(r["spec"])), now) for r in rows]
        )
    if view == "unmatched":
        cols = "p.*,o.user_id"
        sql = """ FROM payment_checks p LEFT JOIN orders o ON o.out_trade_no=p.out_trade_no
                WHERE p.reason<>'matched'"""
        if status in ("open", "closed"):
            sql += " AND p.reviewer IS " + ("NULL" if status == "open" else "NOT NULL")
    else:
        cols = """o.id,o.user_id,o.amount,o.out_trade_no,o.provider,o.payment_trade_no,o.paid_at,o.completed_at,
               o.pay_amount,o.pay_amount_cny,o.pay_amount_mao,o.created_at,o.expires_at,
               COALESCE(q.kind,'recharge') AS kind,q.version_id,v.name,p.subscription_id,
               json_extract(q.terms,'$.seat_user_id') AS seat_user_id,
               COALESCE(l.id,p.ledger_id) AS ledger_id,
               (SELECT id FROM redeem_codes WHERE code=o.recharge_code) AS code_id,
               CASE WHEN o.status='pending' AND o.expires_at>0 AND o.expires_at<=? THEN 'expired'
                    ELSE o.status END AS display_status"""
        sql = """ FROM orders o LEFT JOIN checkout_quotes q ON q.order_id=o.id
             LEFT JOIN sales_versions v ON v.id=q.version_id
             LEFT JOIN subscription_periods p ON p.business_key=o.out_trade_no
             LEFT JOIN credit_ledger l ON l.idem_key='recharge:'||o.out_trade_no
                AND l.reason='recharge' AND l.user_id=o.user_id WHERE 1=1"""
    args = [] if view == "unmatched" else [now]
    if uid:
        sql += " AND o.user_id=?"
        args.append(uid)
    if number:
        sql += " AND " + ("p" if view == "unmatched" else "o") + ".out_trade_no=?"
        args.append(number)
    prefix = "p." if view == "unmatched" else "o."
    if provider:
        sql += " AND " + prefix + "provider=?"
        args.append(provider)
    if trade_no:
        sql += " AND " + ("p.trade_no=?" if view == "unmatched" else "o.payment_trade_no=?")
        args.append(trade_no)
    if view == "orders" and kind:
        sql += " AND COALESCE(q.kind,'recharge')=?"
        args.append(kind)
    if since:
        sql += " AND " + prefix + "created_at>=?"
        args.append(since)
    if until:
        sql += " AND " + prefix + "created_at<?"
        args.append(until)
    query = "SELECT " + cols + sql
    if view == "orders" and status:
        if status == "unfulfilled":
            query = "SELECT * FROM (" + query + ") WHERE display_status IN ('paid','recharging')"
        else:
            query = "SELECT * FROM (" + query + ") WHERE display_status=?"
            args.append(status)
    fields = "count(*) total"
    if view == "orders":
        fields += """, COALESCE(sum(amount),0) order_amount,
            count(CASE WHEN display_status IN ('paid','recharging') THEN 1 END) unfulfilled,
            count(CASE WHEN display_status='completed' THEN 1 END) completed"""
    else:
        fields += ",count(CASE WHEN reviewer IS NULL THEN 1 END) unresolved"
    stats = dict(c.execute("SELECT " + fields + " FROM (" + query + ")", args).fetchone())
    items = [dict(r) for r in c.execute(query + " ORDER BY 1 DESC LIMIT 20 OFFSET ?", (*args, offset))]
    return dict(stats, items=items)
