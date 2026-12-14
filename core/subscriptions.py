"""销售版本、个人订阅及三窗计量。金额沿用本站 USD 口径。"""

import calendar
from datetime import datetime
import json
import time

from core.clock import SITE_TZ
from core.credit import publish_balance_change
from core.wallet import Conflict, _dump, balances

SCHEMA = """
CREATE TABLE IF NOT EXISTS sales_versions(
 id INTEGER PRIMARY KEY, kind TEXT NOT NULL, code TEXT NOT NULL, name TEXT NOT NULL,
 spec TEXT NOT NULL, author INTEGER NOT NULL, created_at INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS ix_versions_code ON sales_versions(kind,code,id);
CREATE TABLE IF NOT EXISTS sales_listings(
 kind TEXT NOT NULL, code TEXT NOT NULL, version_id INTEGER NOT NULL, revision INTEGER NOT NULL,
 enabled INTEGER NOT NULL, position INTEGER NOT NULL, PRIMARY KEY(kind,code));
CREATE TABLE IF NOT EXISTS customer_subscriptions(
 id INTEGER PRIMARY KEY, user_id INTEGER NOT NULL, family TEXT NOT NULL, current_period INTEGER,
 auto_renew INTEGER NOT NULL DEFAULT 0, overage INTEGER NOT NULL DEFAULT 0);
CREATE INDEX IF NOT EXISTS ix_sub_owner ON customer_subscriptions(user_id,family);
CREATE TABLE IF NOT EXISTS subscription_periods(
 id INTEGER PRIMARY KEY, subscription_id INTEGER NOT NULL, version_id INTEGER NOT NULL,
 anchor INTEGER NOT NULL, starts_at INTEGER NOT NULL, ends_at INTEGER NOT NULL, replaced_at INTEGER,
 origin TEXT NOT NULL, business_key TEXT NOT NULL UNIQUE, paid REAL NOT NULL, ledger_id INTEGER,
 created_at INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS ix_sub_period ON subscription_periods(subscription_id,id);
CREATE TABLE IF NOT EXISTS subscription_preferences(
 id INTEGER PRIMARY KEY,subscription_id INTEGER NOT NULL, period_id INTEGER NOT NULL, changed_at INTEGER NOT NULL,
 auto_renew INTEGER NOT NULL,overage INTEGER NOT NULL, authorized_price REAL);
CREATE TABLE IF NOT EXISTS subscription_renewals(
 period_id INTEGER PRIMARY KEY, attempted_at INTEGER NOT NULL, result TEXT NOT NULL, next_period INTEGER);
CREATE TABLE IF NOT EXISTS subscription_keys(
 key_id INTEGER PRIMARY KEY, user_id INTEGER NOT NULL, subscription_id INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS subscription_gifts(
 change_id INTEGER PRIMARY KEY, version_id INTEGER NOT NULL, starts_at INTEGER);
CREATE TABLE IF NOT EXISTS subscription_usage(
 hold_id INTEGER PRIMARY KEY, subscription_id INTEGER NOT NULL, period_id INTEGER NOT NULL,
 version_id INTEGER NOT NULL, source TEXT NOT NULL, charge REAL);
CREATE INDEX IF NOT EXISTS ix_subscription_usage ON subscription_usage(subscription_id,source,period_id);
"""


def publish(c, kind, spec, actor, revision, position):
    code, name = spec["code"], spec["name"]
    current = c.execute("SELECT * FROM sales_listings WHERE kind=? AND code=?", (kind, code)).fetchone()
    if revision != (current["revision"] if current else 0):
        raise Conflict("目录已变更，请重新载入后再发布")
    now = int(time.time())
    if kind == "product":
        service = version(c, spec["service_id"], "service", sale=True)
        if current and version(c, current["version_id"])["spec"]["family"] != spec["family"]:
            raise Conflict("原商品系列不可变更，请使用新的商品编号")
        spec = dict(spec, service=service["spec"])
    ident = c.execute(
        "INSERT INTO sales_versions(kind,code,name,spec,author,created_at) VALUES(?,?,?,?,?,?)",
        (kind, code, name, _dump(spec), actor, now),
    ).lastrowid
    c.execute(
        """INSERT INTO sales_listings VALUES(?,?,?,?,1,?) ON CONFLICT(kind,code) DO UPDATE SET
        version_id=excluded.version_id,revision=excluded.revision,enabled=1,position=excluded.position""",
        (kind, code, ident, revision + 1, position),
    )
    return ident


_VERSION = """SELECT v.id,v.name,v.code,v.kind,v.spec,v.created_at,l.version_id=v.id AS current,
              l.revision,l.enabled,l.position FROM sales_versions v
              JOIN sales_listings l ON l.kind=v.kind AND l.code=v.code"""


def _decoded(row):
    return dict(row, spec=json.loads(row["spec"]))


def version(c, ident, kind="product", sale=False):
    row = c.execute(_VERSION + " WHERE v.id=? AND v.kind=?", (ident, kind)).fetchone()
    if not row or (sale and (not row["current"] or not row["enabled"])):
        raise Conflict("版本已替换或停售，请重新选择")
    return _decoded(row)


def catalog(c, admin=False):
    condition = "" if admin else " WHERE v.kind='product' AND l.enabled AND v.id=l.version_id"
    rows = [_decoded(r) for r in c.execute(_VERSION + condition + " ORDER BY l.position,v.id DESC")]
    if not admin:
        rows = [r for r in rows if r["spec"]["service"]["effective_at"] <= time.time()]
    return rows


def boundary(anchor, months):
    """始终按首次开通日算周年，1 月 31 日经过短月仍能回到 3 月 31 日。"""
    if anchor > 253402300799 - 86400:
        raise Conflict("订阅日期超出有效范围")
    date = datetime.fromtimestamp(anchor, SITE_TZ)
    year, month = divmod(date.year * 12 + date.month - 1 + months, 12)
    day = min(date.day, calendar.monthrange(year, month + 1)[1])
    if year > 9999:
        raise Conflict("订阅结束日期超出有效范围")
    return int(date.replace(year=year, month=month + 1, day=day).timestamp())


def _months(anchor, now):
    a, b = (datetime.fromtimestamp(t, SITE_TZ) for t in (anchor, now))
    months = (b.year - a.year) * 12 + b.month - a.month
    return months - int(boundary(anchor, months) > now)


_CURRENT = """SELECT s.id,s.user_id,s.family,s.auto_renew,s.overage,s.current_period,
              p.starts_at,p.ends_at,p.origin,p.paid,p.anchor,p.version_id,v.spec,v.name,v.code
              FROM customer_subscriptions s JOIN subscription_periods p ON p.id=s.current_period
              JOIN sales_versions v ON v.id=p.version_id"""


def current(c, uid, ident):
    row = c.execute(_CURRENT + " WHERE s.id=? AND s.user_id=?", (ident, uid)).fetchone()
    if not row:
        raise Conflict("未找到本人订阅")
    return _decoded(row)


def state(sub, now):
    if now < sub["starts_at"]:
        return "scheduled"
    return "active" if now < sub["ends_at"] else "expired"


def _vacant(c, uid, family, start, end, exclude=None):
    conflict = c.execute(
        _CURRENT
        + """ WHERE s.user_id=? AND s.family=? AND s.id IS NOT ?
        AND p.starts_at<? AND p.ends_at>?""",
        (uid, family, exclude, end, start),
    ).fetchone()
    if conflict:
        raise Conflict("同系列订阅的有效期重叠，请核对已有或待生效订阅")


def terms(c, uid, ident, target, now):
    product = version(c, ident, sale=True)
    spec = product["spec"]
    if spec["service"]["effective_at"] > now:
        raise Conflict("该服务权益尚未生效")
    prev = None
    if target:
        sub = current(c, uid, target)
        old = sub["spec"]
        if state(sub, now) != "active" or sub["family"] != spec["family"]:
            raise Conflict("仅支持同系列生效中的订阅升级")
        if spec["level"] <= old["level"] and not (
            spec["level"] == old["level"] and spec["months"] != old["months"]
        ):
            raise Conflict("只能升级至更高等级或更换同等级的计费周期")
        prev = sub["current_period"]
    _vacant(c, uid, spec["family"], now, boundary(now, spec["months"]), target)
    return product, prev


def activate(
    c, uid, vid, business_key, origin, paid, now, *, target=None, previous=None, start=None, ledger_id=None
):
    """支付后只读成交版本。已履约返回同一凭据，冲突不覆盖已有订阅。"""
    done = c.execute(
        "SELECT subscription_id FROM subscription_periods WHERE business_key=?", (business_key,)
    ).fetchone()
    if done:
        return done[0]
    if origin == "contract":
        private = c.execute("SELECT spec FROM sales_versions WHERE id=? AND kind='contract' AND code=?",
                            (vid, business_key)).fetchone()
        if not private or uid >= 0:
            raise Conflict("无法确认企业合同版本")
        spec = json.loads(private[0])
    else:
        spec = version(c, vid)["spec"]
    start = now if start is None else start
    if start < spec["service"]["effective_at"] or start < now:
        raise Conflict("请重新核对赠送时间和权益生效时间")
    end = boundary(start, spec["months"])
    _vacant(c, uid, spec["family"], start, end, target)
    if target:
        sub = current(c, uid, target)
        if sub["current_period"] != previous or sub["family"] != spec["family"]:
            raise Conflict("原订阅已变更，需人工核对已支付订单")
        if now < sub["ends_at"]:
            c.execute("UPDATE subscription_periods SET replaced_at=? WHERE id=?", (now, previous))
    else:
        target = c.execute(
            "INSERT INTO customer_subscriptions(user_id,family) VALUES(?,?)", (uid, spec["family"])
        ).lastrowid
    pid = c.execute(
        """INSERT INTO subscription_periods(subscription_id,version_id,anchor,starts_at,
        ends_at,origin,business_key,paid,ledger_id,created_at) VALUES(?,?,?,?,?,?,?,?,?,?)""",
        (target, vid, start, start, end, origin, business_key, paid, ledger_id, now),
    ).lastrowid
    c.execute(
        "UPDATE customer_subscriptions SET current_period=?,auto_renew=0,overage=0 WHERE id=?", (pid, target)
    )
    return target


def windows(c, sub, now):
    anchor = sub["anchor"]
    now = max(anchor, min(now, sub["ends_at"] - 1))
    month = _months(anchor, now)
    week_start = anchor + (now - anchor) // 604800 * 604800
    ranges = [
        ("five_hour", now - 18000, None),
        ("seven_day", week_start, week_start + 604800),
        ("monthly", boundary(anchor, month), boundary(anchor, month + 1)),
    ]
    # 仅取各窗口汇总值，避免在持有钱包写锁时把整月用量拉进 Python 多次遍历。
    # 所有未释放在途预占共同抵减三窗。滚动五小时不含左端点，锚定周、月包含。
    totals = c.execute(
        """WITH items AS (
            SELECT h.state,h.created_at,h.estimate,h.released_at,
                   MAX(0,u.charge-COALESCE(a.amount,0)) AS charge
            FROM subscription_usage u JOIN wallet_holds h ON h.id=u.hold_id
            LEFT JOIN usage_adjustments a ON a.hold_id=u.hold_id
            JOIN subscription_periods p ON p.id=u.period_id
            WHERE u.subscription_id=? AND u.source='subscription' AND p.anchor=? AND p.version_id=?
              AND (h.state IN ('held','pending') OR (h.state='settled' AND h.created_at>=?)))
        SELECT COALESCE(SUM(CASE WHEN state IN ('held','pending') AND released_at IS NULL
                                THEN estimate END),0) AS held,
               COALESCE(SUM(CASE WHEN state='settled' AND created_at>? THEN charge END),0) AS five_hour,
               COALESCE(SUM(CASE WHEN state='settled' AND created_at>=? THEN charge END),0) AS seven_day,
               COALESCE(SUM(CASE WHEN state='settled' AND created_at>=? THEN charge END),0) AS monthly,
               MIN(CASE WHEN state='settled' AND created_at>? AND charge>0
                        THEN created_at+18000 END) AS next_reset FROM items""",
        (sub["id"], anchor, sub["version_id"], min(start for _, start, _ in ranges),
         ranges[0][1], ranges[1][1], ranges[2][1], ranges[0][1]),
    ).fetchone()
    held = totals["held"]
    result = []
    for key, _, reset in ranges:
        used = totals[key]
        if reset is None:
            reset = totals["next_reset"]
        limit = sub["spec"][key]
        result.append(
            {
                "key": key,
                "limit": limit,
                "used": used,
                "held": held,
                "remaining": max(0, limit - used - held),
                "resets_at": reset,
            }
        )
    return result


def selection(c, user):
    if user.get("_team"):
        return user["_team"]["seat_id"]
    if user.get("_api_key_id"):
        r = c.execute(
            "SELECT subscription_id FROM subscription_keys WHERE key_id=? AND user_id=?",
            (user["_api_key_id"], user["id"]),
        ).fetchone()
        return r[0] if r else None
    return user.get("_subscription_id")


def admit(c, user, model, body, units, now, input_tokens=None, quote_time=None):
    from core.billing import InsufficientBalanceError
    from core.wallet import _estimate

    sid = selection(c, user)
    if sid != user.get("_selected_subscription"):
        raise Conflict("密钥计费绑定已变化，请重新发起请求")
    if not sid:
        return None
    sub = current(c, user["id"], sid)
    if state(sub, now) != "active":
        raise InsufficientBalanceError("订阅尚未生效或已到期，请选择其他订阅或解除绑定")
    price = sub["spec"]["rates"].get(model)
    if not price:
        raise Conflict("当前订阅不包含此模型，请切换计费方式")
    from core.price_rules import freeze
    price = freeze(price, body, quote_time or now, user.get("_entry_path"), media_kind=user.get("_media_kind"))
    estimate = _estimate(price, body, 1, units, input_tokens)
    enough = price["billing_mode"] == "free" or all(
        w["remaining"] > 0 and w["remaining"] + 1e-12 >= estimate[2] for w in windows(c, sub, now)
    )
    if not enough and (user.get("_team") or not sub["overage"]):
        raise InsufficientBalanceError("套餐额度不足，未授权超额按量计费")
    source = "subscription" if enough else "overage"
    details = {
        "subscription_id": sid,
        "period_id": sub["current_period"],
        "version_id": sub["version_id"],
        "source": source,
    }
    return details, price, estimate


def preferences(c, uid, sid, req):
    from core import site_release
    now = int(time.time())
    sub = current(c, uid, sid)
    if req.auto_renew and not sub["auto_renew"] and not site_release.enabled(c, "purchases"):
        raise Conflict("站点暂停续费授权")
    if (
        state(sub, now) == "expired"
        or sub["current_period"] != req.period_id
        or (req.auto_renew and req.authorized_price != sub["spec"]["price"])
    ):
        raise Conflict("订阅或授权金额已变化，请刷新后确认")
    c.execute(
        "UPDATE customer_subscriptions SET auto_renew=?,overage=? WHERE id=?",
        (req.auto_renew, req.overage, sid),
    )
    c.execute(
        """INSERT INTO subscription_preferences(subscription_id,period_id,changed_at,auto_renew,
            overage,authorized_price) VALUES(?,?,?,?,?,?)""",
        (
            sid,
            req.period_id,
            now,
            req.auto_renew,
            req.overage,
            req.authorized_price if req.auto_renew else None,
        ),
    )


def renew(db, sid, now=None):
    now = int(time.time()) if now is None else now
    with db._conn() as c:
        c.execute("BEGIN IMMEDIATE")
        row = c.execute(_CURRENT + " WHERE s.id=? AND s.auto_renew=1 AND p.ends_at<=?", (sid, now)).fetchone()
        if not row:
            return False
        sub = _decoded(row)
        uid, pid = row["user_id"], row["current_period"]
        price, start = sub["spec"]["price"], sub["ends_at"]
        end = boundary(sub["anchor"], _months(sub["anchor"], start) + sub["spec"]["months"])
        if c.execute("SELECT 1 FROM subscription_renewals WHERE period_id=?", (pid,)).fetchone():
            return False
        from core import site_release
        reason = None
        if not site_release.enabled(c,"purchases"):
            reason = "站点暂停购买和续费"
        elif not c.execute("SELECT 1 FROM users WHERE id=? AND status='active'", (uid,)).fetchone():
            reason = "账户不可用"
        elif now >= end:
            reason = "已错过整个续费周期"
        elif balances(c, uid)["available"] + 1e-12 < price:
            reason = "可用余额不足"
        else:
            try:
                _vacant(c, uid, sub["family"], start, end, sid)
            except Conflict as exc:
                reason = str(exc)
        if reason:
            c.execute("INSERT INTO subscription_renewals VALUES(?,?,?,NULL)", (pid, now, reason))
            c.execute("UPDATE customer_subscriptions SET auto_renew=0 WHERE id=?", (sid,))
            return False
        key = f"subscription-renew:{sid}:{pid}"
        ledger, created = db.apply_credit(
            uid,
            -price,
            "subscription",
            key,
            {"period_id": pid, "subscription_id": sid, "version_id": sub["version_id"]},
            transaction=c,
            now=now,
        )
        if not created:
            raise Conflict("已存在续费流水，需核对")
        next_id = c.execute(
            """INSERT INTO subscription_periods(subscription_id,version_id,anchor,starts_at,
            ends_at,origin,business_key,paid,ledger_id,created_at) VALUES(?,?,?,?,?,'renew',?,?,?,?)""",
            (sid, sub["version_id"], sub["anchor"], start, end, key, price, ledger["id"], now),
        ).lastrowid
        c.execute("UPDATE customer_subscriptions SET current_period=? WHERE id=?", (next_id, sid))
        c.execute("INSERT INTO subscription_renewals VALUES(?,?,'completed',?)", (pid, now, next_id))
    publish_balance_change(ledger)
    return True


def renew_due(db, uid=None):
    now = int(time.time())
    sql = _CURRENT + " WHERE s.auto_renew=1 AND p.ends_at<=?"
    args = [now]
    if uid is not None:
        sql += " AND s.user_id=?"
        args.append(uid)
    for row in db._conn().execute(sql, args).fetchall():
        renew(db, row["id"], now)


def describe(c, sub, now):
    sid = sub["id"]
    periods = [
        dict(r)
        for r in c.execute(
            """SELECT p.*,r.result AS renewal_result,r.attempted_at,
        v.name FROM subscription_periods p JOIN sales_versions v ON v.id=p.version_id
        LEFT JOIN subscription_renewals r ON r.period_id=p.id WHERE p.subscription_id=?
        ORDER BY p.id DESC""",
            (sid,),
        )
    ]
    records = [
        dict(r)
        for r in c.execute(
            """SELECT u.period_id,u.source,u.charge,a.amount AS correction,h.request_id,h.model,h.state,
        h.estimate,h.created_at,h.paid,h.released FROM subscription_usage u JOIN wallet_holds h ON h.id=u.hold_id
        LEFT JOIN usage_adjustments a ON a.hold_id=u.hold_id
        WHERE u.subscription_id=? ORDER BY h.id DESC LIMIT 50""",
            (sid,),
        )
    ]
    return dict(sub, state=state(sub, now), windows=windows(c, sub, now), periods=periods, records=records)


def customer(c, uid):
    now = int(time.time())
    rows = c.execute(_CURRENT + " WHERE s.user_id=? ORDER BY s.id DESC", (uid,)).fetchall()
    return [describe(c, _decoded(r), now) for r in rows]
