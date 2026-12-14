"""个人 USD 钱包。预占只影响可用额，所有余额变化经 credit_ledger。"""
import hashlib
import json
import math
import time

from core import metering
from core.credit import publish_balance_change
from core.pricing import Pricing

SCHEMA = """
CREATE TABLE IF NOT EXISTS wallet_holds (
 id INTEGER PRIMARY KEY, user_id INTEGER NOT NULL, request_id TEXT NOT NULL, key_id INTEGER,
 model TEXT NOT NULL, policy TEXT NOT NULL, quote TEXT NOT NULL, created_at INTEGER NOT NULL,
 input_estimate INTEGER, output_limit INTEGER, units INTEGER NOT NULL,
 estimate REAL NOT NULL, reserved REAL NOT NULL, gift_reserved REAL NOT NULL, key_reserved REAL NOT NULL,
 state TEXT NOT NULL, released_at INTEGER, release_reason TEXT, released REAL NOT NULL DEFAULT 0,
 settled_at INTEGER, usage_id INTEGER, paid REAL, gift_used REAL, debt REAL, payload TEXT, recovered_by INTEGER,
 UNIQUE(user_id,request_id));
CREATE INDEX IF NOT EXISTS ix_wallet_open ON wallet_holds(user_id,state,key_id);
CREATE INDEX IF NOT EXISTS ix_wallet_request ON wallet_holds(request_id);
CREATE TABLE IF NOT EXISTS wallet_grants (
 id INTEGER PRIMARY KEY, user_id INTEGER NOT NULL, amount REAL NOT NULL, remaining REAL NOT NULL,
 model TEXT, expires_at INTEGER NOT NULL, reason TEXT NOT NULL, ledger_id INTEGER NOT NULL UNIQUE);
CREATE INDEX IF NOT EXISTS ix_grant_user ON wallet_grants(user_id,expires_at);
CREATE TABLE IF NOT EXISTS wallet_allocations (
 hold_id INTEGER NOT NULL, grant_id INTEGER NOT NULL, reserved REAL NOT NULL, spent REAL NOT NULL DEFAULT 0,
 PRIMARY KEY(hold_id,grant_id));
CREATE INDEX IF NOT EXISTS ix_allocation_grant ON wallet_allocations(grant_id);
CREATE TABLE IF NOT EXISTS wallet_changes (
 id INTEGER PRIMARY KEY, user_id INTEGER NOT NULL, actor INTEGER NOT NULL, action TEXT NOT NULL,
 amount REAL NOT NULL, model TEXT, expires_at INTEGER, reason TEXT NOT NULL, version TEXT NOT NULL,
 created_at INTEGER NOT NULL, state TEXT NOT NULL DEFAULT 'pending', reviewer INTEGER,
 decision TEXT, reviewed_at INTEGER, ledger_id INTEGER);
CREATE INDEX IF NOT EXISTS ix_wallet_changes ON wallet_changes(user_id,state);
CREATE TABLE IF NOT EXISTS wallet_preferences (user_id INTEGER PRIMARY KEY, warning REAL NOT NULL);
"""


class Conflict(ValueError):
    pass


def _dump(obj):
    return json.dumps(obj, ensure_ascii=False, allow_nan=False, separators=(",", ":"))


def _grants(c, uid, omit=None):
    return [dict(r) for r in c.execute("""SELECT g.*,
        COALESCE((SELECT SUM(a.reserved) FROM wallet_allocations a
          JOIN wallet_holds h ON h.id=a.hold_id WHERE a.grant_id=g.id AND h.state IN ('held','pending')
          AND h.released_at IS NULL AND h.id IS NOT ?),0) AS locked FROM wallet_grants g
        WHERE g.user_id=? AND g.remaining>0 ORDER BY g.expires_at,g.id""", (omit, uid))]


def _funds(c, uid):
    account = "organizations" if uid < 0 else "users"
    row = c.execute(f"SELECT balance FROM {account} WHERE id=?", (abs(uid),)).fetchone()
    if row is None:
        raise Conflict("找不到钱包持有人")
    total = row["balance"] or 0.0
    frozen = c.execute("""SELECT COALESCE(SUM(CASE action WHEN 'freeze' THEN amount ELSE -amount END),0)
        FROM wallet_changes WHERE user_id=? AND state='approved' AND action IN ('freeze','unfreeze')""",
        (uid,)).fetchone()[0]
    gifts = c.execute("SELECT COALESCE(SUM(remaining),0) FROM wallet_grants WHERE user_id=?", (uid,)).fetchone()[0]
    cash = total - gifts
    # 未知实耗超过可用资金时，冻结额度仍须完整保留。未结算的预占不产生欠费。
    manual = max(0,frozen)
    after_sales = c.execute("""SELECT COALESCE(SUM(locked),0) FROM service_locks
        WHERE user_id=? AND state='locked'""",(uid,)).fetchone()[0]
    frozen = manual + after_sales
    return {"balance": total, "frozen": frozen, "manual_frozen": manual, "after_sales": after_sales,
            "gifts": gifts, "debt": max(0, frozen - cash), "cash": cash}


def balances(c, uid):
    funds = _funds(c, uid)
    held, gift_held = c.execute("""SELECT COALESCE(SUM(reserved),0),COALESCE(SUM(gift_reserved),0)
        FROM wallet_holds WHERE user_id=? AND state IN ('held','pending') AND released_at IS NULL""", (uid,)).fetchone()
    return dict(funds, reserved=held, gift_reserved=gift_held,
                available=max(0, funds["cash"] - funds["frozen"] - (held - gift_held)),
                gift_available=max(0, funds["gifts"] - gift_held))


def snapshot(db, uid):
    expire(db, uid)
    with db._conn() as c:
        c.execute("BEGIN")
        return balances(c, uid)


def expire(db, uid=None):
    """到期只收回未承诺部分，在途赠款在结算或释放后再清理。"""
    now = int(time.time())
    c = db._conn()
    query = "SELECT DISTINCT user_id FROM wallet_grants WHERE remaining>0 AND expires_at<=?"
    args = (now,)
    if uid is not None:
        query += " AND user_id=?"
        args += (uid,)
    for record in c.execute(query, args).fetchall():
        owner = record["user_id"]
        for ledger in db.gateway_write(_expire_owner, db, owner, now):
            publish_balance_change(ledger)


def _expire_owner(c, db, owner, now):
    changes = []
    for g in _grants(c, owner):
        amount = g["remaining"] - g["locked"]
        if g["expires_at"] > now or amount <= 0:
            continue
        idem = f"grant-expire:{g['id']}:{float(g['remaining']).hex()}"
        ledger, created = db.apply_credit(owner, -amount, "grant_expiry", idem,
            {"grant_id": g["id"]}, transaction=c)
        if not created:
            raise Conflict("赠款到期流水异常")
        c.execute("UPDATE wallet_grants SET remaining=? WHERE id=?", (g["locked"], g["id"]))
        changes.append(ledger)
    return changes


def _estimate(price, body, mult, units, input_tokens=None):
    ino, out = None, None
    if price["billing_mode"] == "token":
        ino = input_tokens if input_tokens is not None else metering.estimate_input(body)
        limits = [body.get(k) for k in ("max_output_tokens", "max_completion_tokens", "max_tokens")]
        try:
            declared = []
            for n in limits:
                if n is None:
                    continue
                if isinstance(n, bool) or (isinstance(n, float) and not n.is_integer()) or not 0 <= int(n) < 2**63:
                    raise ValueError
                declared.append(int(n))
            out = max(declared, default=None)
        except (ValueError, OverflowError, TypeError) as exc:
            raise ValueError("输出上限必须是非负整数") from exc
    _, amount, _ = Pricing.compute(price, in_tok=ino or 0, out_tok=(out or 0)*units,
                                    units=units, rate_multiplier=mult)
    if not math.isfinite(amount) or amount < 0:
        raise ValueError("无法计算有效的预占金额")
    return ino, out, amount


def reserve(db, user, group, request_id, body, units=1):
    """写锁覆盖可用余额、密钥剩余额和所有赠款批次的分配。"""
    from core.billing import InsufficientBalanceError, KeyQuotaError
    if not request_id or not request_id.strip() or units < 1:
        raise ValueError("缺少请求编号或计费份数无效")
    request_id = request_id.strip()
    model, gid, base_price = user["_price_quote"]
    uid, kid = user["id"], user.get("_api_key_id")
    multiplier = (group or {}).get("rate_multiplier") or 1.0
    from core import subscriptions
    from core.price_rules import freeze
    quote_time = int(time.time())
    base_price = freeze(base_price, body, quote_time, user.get("_entry_path"), media_kind=user.get("_media_kind"))
    user["_price_quote"] = (model, gid, base_price)
    base_estimate = _estimate(base_price, body, multiplier, units) if base_price else None
    # 同一请求只分词一次。订阅有自己独立的价格，锁内仍重验绑定、版本和可用量。
    token_count = base_estimate[0] if base_estimate else None
    sid = user.get("_selected_subscription")
    if sid and token_count is None:
        rates = subscriptions.current(db._conn(), uid, sid)["spec"]["rates"]
        if rates.get(model, {}).get("billing_mode") == "token":
            token_count = metering.estimate_input(body)
    expire(db, uid)

    def reserve_funds(c):
        policy = (group or {}).get("billing_policy") or "free"
        mult = multiplier
        price, initial = base_price, base_estimate
        now = int(time.time())
        if db.settled_usage_id(c, uid, request_id) is not None or c.execute(
                "SELECT 1 FROM wallet_holds WHERE user_id=? AND request_id=?", (uid,request_id)).fetchone():
            raise Conflict("该请求已处理")
        plan = subscriptions.admit(c, user, model, body, units, now, token_count, quote_time)
        details = None
        if plan:
            details, frozen_price, covered = plan
            if details["source"] == "subscription":
                policy, price, mult, initial = "subscription", frozen_price, 1, covered
                user["_price_quote"] = (model,gid,price)
            else:
                policy = "balance"
        if initial is None:
            raise Conflict("此型号缺少当前按量价格，无法改为余额计费")
        ino, out, estimate = initial
        if uid < 0:
            raise Conflict("旧企业凭据已停用，请创建团队密钥")
        scope = None
        if user.get("_team"):
            from core import teams
            scope = teams.admit(c, user, estimate if policy=="balance" else 0, now)
        quote = _dump({"group_id":gid, "multiplier":mult, "price":price,"subscription":details,"team":scope})
        if kid and uid > 0:
            key = c.execute("SELECT quota,used_quota,status,expires_at FROM api_keys WHERE user_id=? AND id=?",
                            (scope["holder_id"] if scope else uid, kid)).fetchone()
            if not key or key["status"] != "active" or (key["expires_at"] and key["expires_at"] <= now):
                raise Conflict("密钥已失效")
            if key["quota"]:
                held = c.execute("""SELECT COALESCE(SUM(key_reserved),0) FROM wallet_holds
                    WHERE key_id=? AND state IN ('held','pending') AND released_at IS NULL""",
                    (kid,)).fetchone()[0]
                used = key["used_quota"] + held
                if used >= key["quota"] or used + estimate > key["quota"] + 1e-12:
                    raise KeyQuotaError(used=used, quota=key["quota"])
        allocated = {}
        amount = estimate if policy == "balance" else 0.0
        if policy == "balance":
            b = balances(c, uid)
            grants = [g for g in (_grants(c, uid) if b["gifts"] else ()) if g["expires_at"] > now and
                      g["model"] in (None,model) and g["remaining"] > g["locked"]]
            remaining = amount
            for g in grants:
                take = min(remaining, g["remaining"]-g["locked"])
                if take > 0:
                    allocated[g["id"]] = take
                    remaining -= take
            if b["debt"] > 1e-12 or remaining > b["available"] + 1e-12 or (
                    amount == 0 and b["available"] <= 0 and not grants):
                raise InsufficientBalanceError(f"可用余额不足，本次预计需要 {amount:.8f} USD", balance=b["available"])
        ident = c.execute("""INSERT INTO wallet_holds
            (user_id,request_id,key_id,model,policy,quote,created_at,input_estimate,output_limit,units,
             estimate,reserved,gift_reserved,key_reserved,state)
            VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,'held')""",
            (uid,request_id,kid,model,policy,quote,now,ino,out,units,estimate,amount,sum(allocated.values()),
             estimate if kid else 0)).lastrowid
        if scope:
            c.execute("INSERT INTO team_calls(hold_id,member_id,seat_id,at) VALUES(?,?,?,?)",
                      (ident,scope["member_id"],scope["seat_id"],now))
        if details:
            c.execute("""INSERT INTO subscription_usage(hold_id,subscription_id,period_id,version_id,source)
                VALUES(:hold_id,:subscription_id,:period_id,:version_id,:source)""",dict(details,hold_id=ident))
        if allocated:
            c.executemany("INSERT INTO wallet_allocations(hold_id,grant_id,reserved) VALUES(?,?,?)",
                          [(ident, k, v) for k,v in allocated.items()])
        return ident

    return db.gateway_write(reserve_funds)


def release(db, ident, reason="no_usage"):
    row = db._conn().execute("SELECT user_id,state FROM wallet_holds WHERE id=?", (ident,)).fetchone()
    if not row or row["state"] != "held":
        return

    def release_held(c):
        c.execute("""UPDATE wallet_holds SET state='released',released=reserved,released_at=?,release_reason=?
                     WHERE id=? AND state='held'""", (int(time.time()), reason, ident))

    db.gateway_write(release_held)
    expire(db, row["user_id"])


def startup(db):
    # 单 worker 重启时旧进程已无在途请求。已保存计量的 pending 留给原事件重试。
    with db._conn() as c:
        c.execute("""UPDATE wallet_holds SET state='released',released=reserved,released_at=?,
                     release_reason='restart' WHERE state='held'""", (int(time.time()),))
    expire(db)


def lookup(db, uid, request_id):
    if not request_id:
        return None
    return db._conn().execute("""SELECT id,model,key_id,policy,quote,usage_id FROM wallet_holds
        WHERE user_id=? AND request_id=?""", (uid,request_id)).fetchone()


def stage(db, ident, usage):
    """只存结算必需的计量字段。首次投递为准，失败重试不依赖当前价格或对话内容。"""
    payload = _dump(usage)

    def save_metering(c):
        c.execute("""UPDATE wallet_holds SET state='pending',payload=?
                     WHERE id=? AND state IN ('held','released')""", (payload, ident))

    db.gateway_write(save_metering)


def spend_grants(c, hold, amount):
    grants = _grants(c, hold["user_id"], hold["id"])
    if not grants:
        return 0.0
    own = {r["grant_id"]:r["reserved"] for r in c.execute(
        "SELECT * FROM wallet_allocations WHERE hold_id=?", (hold["id"],))}
    remaining = amount
    now = int(time.time())
    for g in grants:
        if remaining <= 0:
            break
        if g["model"] not in (None, hold["model"]):
            continue
        available = g["remaining"]-g["locked"]
        if g["expires_at"] <= now:
            available = min(available, 0 if hold["released_at"] else own.get(g["id"], 0))
        take = min(remaining, available)
        if take <= 0:
            continue
        c.execute("UPDATE wallet_grants SET remaining=remaining-? WHERE id=?", (take,g["id"]))
        c.execute("""INSERT INTO wallet_allocations(hold_id,grant_id,reserved,spent) VALUES(?,?,0,?)
                     ON CONFLICT(hold_id,grant_id) DO UPDATE SET spent=excluded.spent""",
                  (hold["id"],g["id"],take))
        remaining -= take
    return amount-remaining


def finish(c, hold, usage_id, amount, gift, actor):
    now = int(time.time())
    late = hold["released_at"] is not None
    refund = hold["reserved"] if late else max(hold["reserved"] - amount, 0)
    debt = _funds(c, hold["user_id"])["debt"]
    c.execute("""UPDATE wallet_holds SET state='settled', usage_id=?,paid=?,gift_used=?,debt=?,
        settled_at=?,released=?,released_at=COALESCE(released_at,?),release_reason=COALESCE(release_reason,?),
        recovered_by=?,payload=NULL WHERE id=?""", (usage_id,amount,gift,debt,now,refund,now,
        "settlement" if amount else "no_charge",actor,hold["id"]))



def version(c, uid, actor):
    """绑定发起人的岗位版本、目标状态和依据的资金快照，申请本身不改变版本。"""
    from core.workforce import access
    row = c.execute("""SELECT u.id,u.status,u.role,u.balance,a.id,a.status,a.role,
        (SELECT MAX(id) FROM credit_ledger WHERE user_id=u.id),
        (SELECT COUNT(*) FROM wallet_changes WHERE user_id=u.id AND state='approved')
        FROM users u, users a WHERE u.id=? AND a.id=?""", (uid,actor)).fetchone()
    if not row:
        raise Conflict("账户不存在")
    data = [tuple(row), access(c, actor)["revision"], balances(c, uid)]
    return hashlib.sha256(_dump(data).encode()).hexdigest()


def check_change(c, row):
    uid, actor, action = row["user_id"], row["actor"], row["action"]
    if row["version"] != version(c, uid, actor):
        raise Conflict("资金或申请人权限已变化，请刷新后重新申请")
    amount = row["amount"]
    if action == "gift_plan":
        if amount != 0 or row["model"] or row["expires_at"]:
            raise Conflict("订阅赠送不支持现金或模型参数")
        return
    if not amount or (action != "adjust" and amount < 0):
        raise Conflict("只有调账可提交负数，金额不能为零")
    if action == "grant":
        if not row["expires_at"] or row["expires_at"] <= time.time():
            raise Conflict("请为赠款指定未来的截止时间")
    elif row["model"] or row["expires_at"]:
        raise Conflict("仅赠款支持模型范围和有效期")
    b = balances(c, uid)
    if action == "unfreeze" and amount > b["manual_frozen"] + 1e-12:
        raise Conflict("解冻金额超过已冻结金额")
    if (action == "freeze" or amount < 0) and abs(amount) > b["available"] + 1e-12:
        raise Conflict("可用余额不足")


def apply_change(db, c, row, reviewer):
    check_change(c, row)
    if row["action"] == "gift_plan":
        from core import subscriptions
        gift = c.execute("SELECT * FROM subscription_gifts WHERE change_id=?",(row["id"],)).fetchone()
        subscriptions.version(c,gift["version_id"],sale=True)
        subscriptions.activate(c,row["user_id"],gift["version_id"],f"gift:{row['id']}","gift",0,
                               int(time.time()),start=gift["starts_at"])
        return None
    if row["action"] in ("freeze", "unfreeze"):
        return None
    uid, amount = row["user_id"], row["amount"]
    ledger, created = db.apply_credit(uid, amount, row["action"], f"wallet-change:{row['id']}",
        {"change_id": row["id"], "actor": row["actor"], "reviewer": reviewer,
         "reason": row["reason"]}, transaction=c)
    if not created:
        raise Conflict("申请已入账")
    if row["action"] == "grant":
        c.execute("""INSERT INTO wallet_grants(user_id,amount,remaining,model,expires_at,reason,ledger_id)
            VALUES(?,?,?,?,?,?,?)""", (uid,amount,amount,row["model"],row["expires_at"],row["reason"],ledger["id"]))
    return ledger


def overview(c, uid):
    from core.clock import day_start
    b = balances(c, uid)
    warning = c.execute("SELECT warning FROM wallet_preferences WHERE user_id=?", (uid,)).fetchone()
    b["warning"] = warning[0] if warning else 0
    b["currency"] = "USD"
    b["user_id"] = uid
    b["total_spent"] = c.execute("SELECT total_spent FROM users WHERE id=?", (uid,)).fetchone()[0]
    b.update(dict(c.execute("""SELECT COALESCE(SUM(amount),0) AS ledger_balance,
        COALESCE(SUM(CASE WHEN reason='recharge' THEN amount END),0) AS recharged,
        COALESCE(SUM(CASE WHEN reason='compensate' THEN amount END),0) AS compensated,
        COALESCE(SUM(CASE WHEN reason='grant' THEN amount END),0) AS granted
        FROM credit_ledger WHERE user_id=?""", (uid,)).fetchone()))
    b["difference"] = b["balance"] - b["ledger_balance"]
    # 支付凭据独立于 USD 账本。未知的历史支付单位不推断。
    b["receipts"] = dict(c.execute("""SELECT
        SUM(CASE WHEN pay_amount_cny IS NOT NULL THEN pay_amount END) AS cny,
        SUM(CASE WHEN pay_amount_mao IS NOT NULL THEN pay_amount END) AS mao
        FROM orders WHERE user_id=? AND status='completed'""", (uid,)).fetchone())
    start = day_start() - 6*86400
    trend = [{"day": start + i*86400, "reserved": 0, "paid": 0, "released": 0, "net": 0} for i in range(7)]
    for table, stamp, field, name in (
            ("wallet_holds","created_at","reserved","reserved"),
            ("wallet_holds","settled_at","paid","paid"),
            ("wallet_holds","released_at","released","released"),
            ("credit_ledger","created_at","amount","net")):
        for day, value in c.execute(f"""SELECT ({stamp}-?)/86400,SUM({field}) FROM {table}
                WHERE user_id=? AND {stamp}>=? AND {stamp}<? GROUP BY 1""", (start,uid,start,start+7*86400)):
            trend[day][name] = value
    b["trend"] = trend
    b["pending"] = c.execute("SELECT COUNT(*) FROM wallet_holds WHERE user_id=? AND state='pending'",
                             (uid,)).fetchone()[0]
    return b


def history(c, uid, view, offset, query, staff):
    """每一页使用同一个快照。显式列出可见字段，不返回支付密钥、原始计量或兑换码。"""
    args = [uid]
    if view in ("holds", "pending"):
        cols = """h.id,h.request_id,h.model,h.policy,h.created_at,h.input_estimate,h.output_limit,h.units,
            h.estimate,h.reserved,h.gift_reserved,h.state,h.released,h.release_reason,h.released_at,
            h.settled_at,h.usage_id,h.paid,h.gift_used,h.debt,
            json_extract(h.quote,'$.multiplier') AS multiplier,
            json_extract(h.quote,'$.subscription.subscription_id') AS subscription_id,
            json_extract(h.quote,'$.subscription.source') AS subscription_source,
            json_extract(h.quote,'$.price.billing_mode') AS mode,
            json_extract(h.quote,'$.price.per_request_price') AS unit_price,
            json_extract(h.quote,'$.price.input_price') AS input_price,
            json_extract(h.quote,'$.price.output_price') AS output_price,
            COALESCE(u.cost,json_extract(h.payload,'$.cost')) AS original,
            COALESCE(u.actual_cost,json_extract(h.payload,'$.actual_cost')) AS rated,
            COALESCE(u.token_source,json_extract(h.payload,'$.token_source')) AS token_source,
            COALESCE(u.input_tokens,json_extract(h.payload,'$.input_tokens')) AS input_tokens,
            COALESCE(u.output_tokens,json_extract(h.payload,'$.output_tokens')) AS output_tokens,
            COALESCE(json_extract(u.pricing_snapshot,'$.units'),
                     json_extract(h.payload,'$.pricing_snapshot.units')) AS actual_units"""
        if staff:
            cols += ",h.recovered_by"
        sql = """ FROM wallet_holds h LEFT JOIN usage_logs u ON u.id=h.usage_id AND u.user_id=h.user_id
                  WHERE h.user_id=?"""
        if view == "pending":
            sql += " AND h.state='pending'"
        if query:
            sql += " AND h.request_id=?"
            args.append(query)
    elif view == "changes":
        cols = "id,action,amount,model,expires_at,reason,state,created_at,reviewed_at,ledger_id"
        sql = " FROM wallet_changes WHERE user_id=?"
        if staff:
            cols += ",actor,reviewer,decision"
        else:
            sql += " AND state='approved'"
    elif view == "grants":
        cols = """g.id,g.amount,g.remaining,g.expires_at,g.model,g.reason,g.ledger_id,
              COALESCE((SELECT SUM(spent) FROM wallet_allocations WHERE grant_id=g.id),0) AS spent"""
        sql = " FROM wallet_grants g WHERE g.user_id=?"
    elif view == "orders":
        cols = """o.id,o.out_trade_no,o.provider,o.status,o.amount,o.created_at,o.expires_at,o.paid_at,
            o.completed_at,o.pay_amount,o.pay_amount_cny,o.pay_amount_mao,q.kind,q.version_id,v.name,
            (q.pay_url IS NOT NULL OR o.provider IN ('wechat','alipay')) AS resumable,
            json_extract(q.terms,'$.seat_user_id') AS seat_user_id"""
        if staff:
            cols += ",o.payment_trade_no"
        sql = """ FROM orders o LEFT JOIN checkout_quotes q ON q.order_id=o.id
            LEFT JOIN sales_versions v ON v.id=q.version_id WHERE o.user_id=?"""
        if query:
            sql += " AND o.out_trade_no=?"
            args.append(query)
    else:
        cols = "id,created_at,amount,balance_after,reason,meta" + ("" if staff else ",idem_key")
        sql = " FROM credit_ledger WHERE user_id=?"
    if view in ("changes","grants") and query:
        sql += " AND id=?"
        args.append(query)
    total = c.execute("SELECT COUNT(*)" + sql, args).fetchone()[0]
    if not total and view == "holds" and query:
        # 旧请求可能没有预占记录，历史重复行按原样返回，不反推曾经的预占或扣款。
        from core.user_db import USAGE_REQUEST_SQL
        sql = f" FROM usage_logs u WHERE u.user_id=? AND ({USAGE_REQUEST_SQL})=?"
        total = c.execute("SELECT COUNT(*)" + sql, args).fetchone()[0]
        rows = c.execute("""SELECT u.id,u.id AS usage_id,u.model,u.input_tokens,u.output_tokens,
                  u.created_at,u.cost AS original,u.actual_cost AS rated,u.token_source,
                  u.billing_mode AS mode,? AS request_id,'legacy' AS state""" + sql +
                  " ORDER BY u.id DESC LIMIT 20 OFFSET ?", (query,*args,offset))
        return {"items":[dict(r) for r in rows], "total":total}
    items = [dict(r) for r in c.execute("SELECT " + cols + sql + " ORDER BY 1 DESC LIMIT 20 OFFSET ?",
                                       (*args,offset))]
    if view == "changes":
        for row in items:
            if row["action"] == "gift_plan":
                row["gift"] = dict(c.execute("""SELECT g.version_id,g.starts_at,v.name FROM subscription_gifts g
                    JOIN sales_versions v ON v.id=g.version_id WHERE g.change_id=?""",(row["id"],)).fetchone())
    if view == "orders":
        from core import site_settings
        active = site_settings.payment_providers() if site_settings.payment_enabled() else ()
        for row in items:
            if row["status"] == "pending" and row["expires_at"] and row["expires_at"] <= time.time():
                row["status"] = "expired"
            row["resumable"] = bool(row["resumable"] and row["status"] == "pending" and row["provider"] in active)
    if view == "ledger":
        for row in items:
            try:
                meta = json.loads(row.pop("meta") or "{}")
            except ValueError:
                meta = {}
            if isinstance(meta, dict):
                for key in ("request_id","out_trade_no","change_id","grant_id","case_id","seat_user_id"):
                    if key=="case_id" and not staff and row["reason"] not in ("refund","usage_correction"):
                        continue
                    if meta.get(key) is not None:
                        row[key] = meta[key]
    if view in ("holds","pending") and items:
        by_id = {i["id"]:i for i in items}
        for ident, grant, spent in c.execute(f"""SELECT hold_id,grant_id,spent FROM wallet_allocations
                WHERE spent>0 AND hold_id IN ({','.join('?' for _ in items)})""", tuple(by_id)):
            by_id[ident].setdefault("batches", []).append({"id": grant, "spent": spent})
    return {"items":items, "total":total}
