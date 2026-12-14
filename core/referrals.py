"""固定邀请任务与已完成充值的返利。仅对明确启用的新规则建立可结转批次。"""

import json
import math
import re
import time
from decimal import Decimal

import config
from core import hooks

from core.credit import REASON_AFFILIATE, credit, publish_balance_change
from core.wallet import Conflict, _dump


SCHEMA = """
CREATE TABLE IF NOT EXISTS referral_rules(
 id INTEGER PRIMARY KEY, owner INTEGER NOT NULL, trigger TEXT NOT NULL, rate REAL,
 actor INTEGER NOT NULL, created_at INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS ix_referral_rules ON referral_rules(owner,id);
CREATE TABLE IF NOT EXISTS referral_terms(revision INTEGER PRIMARY KEY, spec TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS referral_codes(code TEXT PRIMARY KEY, owner INTEGER NOT NULL, active INTEGER NOT NULL);
CREATE UNIQUE INDEX IF NOT EXISTS ix_referral_code_owner ON referral_codes(owner) WHERE active=1;
CREATE TRIGGER IF NOT EXISTS reserved_referral_user BEFORE INSERT ON users
WHEN EXISTS(SELECT 1 FROM referral_codes WHERE code=upper(NEW.aff_code))
BEGIN SELECT RAISE(ABORT,'users.aff_code already reserved'); END;
CREATE TRIGGER IF NOT EXISTS reserved_referral_redeem BEFORE INSERT ON redeem_codes
WHEN EXISTS(SELECT 1 FROM referral_codes WHERE code=upper(NEW.code))
BEGIN SELECT RAISE(ABORT,'redeem_codes.code already reserved'); END;
CREATE TABLE IF NOT EXISTS referral_tasks(
 invitee INTEGER PRIMARY KEY, owner INTEGER NOT NULL, revision INTEGER NOT NULL,
 spec TEXT NOT NULL, trigger TEXT NOT NULL, created_at INTEGER NOT NULL,
 result TEXT NOT NULL DEFAULT 'waiting', usage_id INTEGER, ledger_id INTEGER);
CREATE INDEX IF NOT EXISTS ix_referral_tasks ON referral_tasks(owner,invitee);
CREATE TABLE IF NOT EXISTS order_rebates(
 id INTEGER PRIMARY KEY, order_id INTEGER NOT NULL UNIQUE, owner INTEGER NOT NULL, revision INTEGER NOT NULL,
 amount REAL NOT NULL, rate REAL NOT NULL, created_at INTEGER NOT NULL,
 ledger_id INTEGER, transferred_at INTEGER, refund_ref TEXT UNIQUE, reversed_at INTEGER, reversal_ledger INTEGER);
CREATE INDEX IF NOT EXISTS ix_rebate_owner ON order_rebates(owner,id);
"""


def custom(c, owner):
    row = c.execute("""SELECT r.id, r.trigger, r.rate, t.spec
        FROM referral_rules r LEFT JOIN referral_terms t ON t.revision=r.id
        WHERE r.owner=? ORDER BY r.id DESC LIMIT 1""", (owner,)).fetchone()
    if not row:
        return {"revision": 0}
    if row["spec"] is None:
        return dict(revision=row["id"], trigger=row["trigger"], rate=row["rate"], legacy=True)
    return dict(revision=row["id"], **json.loads(row["spec"]))


def rule(c, owner):
    default = c.execute("SELECT id,owner,trigger,rate FROM referral_rules WHERE owner=0 ORDER BY id DESC LIMIT 1").fetchone()
    base = dict(default) if default else dict(id=0, owner=0, trigger="registration", rate=None)
    if not owner:
        return base
    terms = custom(c, owner)
    if not terms.get("revision") or len(terms) == 1:
        return base
    # 管理台未设置充值比例时才沿用部署开关。旧版单人规则也受全站开关约束。
    enabled = "recharge" in enabled_rewards() if base["rate"] is None else base["rate"] > 0
    if enabled and terms.get("rate") is not None:
        base["rate"] = terms["rate"]
    return dict(base, id=terms["revision"], owner=owner, trigger=terms.get("trigger") or base["trigger"])


def fixed_policy(c, owner=0):
    from core import site_release, site_settings
    policy = site_settings.invite_rewards(stored=site_release.setting(
        c, "invite_rewards", site_settings.invite_reward_defaults()))
    if owner:
        terms = custom(c, owner)
        for key in ("amount", "max_invitees"):
            if key in terms:
                policy[key] = terms[key]
        policy["enabled"] = policy["enabled"] and policy["amount"] > 0
    return policy


def preferred_code(c, user):
    row = c.execute("SELECT code FROM referral_codes WHERE owner=? AND active=1", (user["id"],)).fetchone()
    return row["code"] if row else user["aff_code"]


def find_inviter(c, code):
    return c.execute("""SELECT id FROM users WHERE status='active' AND
        (aff_code=? OR id=(SELECT owner FROM referral_codes WHERE code=? AND active=1))""",
        (code, code)).fetchone()


def publish(c, actor, owner, spec, revision=None):
    """在调用方写事务内冻结版本，旧专属码停用后仍保留归属，不能转给别人。"""
    if owner and not c.execute("SELECT 1 FROM users WHERE id=?", (owner,)).fetchone():
        raise LookupError("邀请人不存在")
    previous = custom(c, owner)
    if revision is not None and previous["revision"] != revision:
        raise Conflict("规则已变更，请刷新后重新核对")
    if owner and revision is None and previous.get("revision") and not previous.get("legacy"):
        spec = {**previous, **spec}
        spec.pop("revision")
        revision = previous["revision"]
    code = spec.get("code", "")
    if code:
        if not re.fullmatch(r"[A-Za-z0-9_-]{3,32}", code):
            raise ValueError("专属码需为 3 到 32 位英文字母、数字、下划线或短横线")
        code = spec["code"] = code.upper()
        if c.execute("""SELECT 1 FROM users WHERE aff_code=?
            UNION ALL SELECT 1 FROM redeem_codes WHERE code=?
            UNION ALL SELECT 1 FROM referral_codes WHERE code=? AND owner<>?""",
            (code, code, code, owner)).fetchone():
            raise Conflict("此码已被使用或保留，请换一个专属码")
    if owner and revision is not None:
        c.execute("UPDATE referral_codes SET active=0 WHERE owner=? AND active=1", (owner,))
        if code:
            c.execute("""INSERT INTO referral_codes(code,owner,active) VALUES(?,?,1)
                ON CONFLICT(code) DO UPDATE SET active=1""", (code, owner))
    ident = c.execute("""INSERT INTO referral_rules(owner,trigger,rate,actor,created_at)
        VALUES(?,?,?,?,?)""", (owner, spec.get("trigger") or "registration", spec.get("rate"),
                               actor, int(time.time()))).lastrowid
    if revision is not None:
        c.execute("INSERT INTO referral_terms(revision,spec) VALUES(?,?)",
                  (ident, _dump({k: v for k, v in spec.items() if v is not None and v != ""})))
    return ident


def registered(db, c, inviter, user_id, policy, now):
    selected = rule(c, inviter)
    c.execute(
        """INSERT INTO referral_tasks(invitee,owner,revision,spec,trigger,created_at)
               VALUES(?,?,?,?,?,?)""",
        (user_id, inviter, selected["id"], _dump(policy), selected["trigger"], now),
    )
    if selected["trigger"] == "registration":
        award(db, c, user_id, None, now)


def award(db, c, invitee, log_id, now):
    task = c.execute(
        "SELECT * FROM referral_tasks WHERE invitee=? AND result='waiting'", (invitee,)
    ).fetchone()
    if not task or (task["trigger"] == "first_call") != bool(log_id):
        return None
    owner, policy = task["owner"], json.loads(task["spec"])
    count = c.execute(
        """SELECT COUNT(*) FROM credit_ledger WHERE user_id=? AND reason='affiliate'
        AND json_extract(meta,'$.kind')='fixed_invite'""",
        (owner,),
    ).fetchone()[0]
    if not c.execute("SELECT id FROM users WHERE id=? AND status='active'", (owner,)).fetchone():
        return None
    if policy["max_invitees"] and count >= policy["max_invitees"]:
        c.execute("UPDATE referral_tasks SET result='capped',usage_id=? WHERE invitee=?", (log_id, invitee))
        return None
    entry, created = db.apply_credit(
        owner,
        policy["amount"],
        "affiliate",
        f"aff:invite:{invitee}",
        {"kind": "fixed_invite", "source_user_id": invitee},
        transaction=c,
        now=now,
    )
    c.execute(
        "UPDATE referral_tasks SET result='credited',ledger_id=?,usage_id=? WHERE invitee=?",
        (entry["id"], log_id, invitee),
    )
    return entry if created else None


def recharge(c, order, user):
    owner = user.get("inviter_id")
    if not owner:
        return False
    selected = rule(c, owner)
    if selected["rate"] is None:
        return False
    amount = round(order["amount"] * selected["rate"] / 100, 8)
    if amount:
        c.execute(
            """INSERT INTO order_rebates(order_id,owner,revision,amount,rate,created_at)
            VALUES(?,?,?,?,?,?) ON CONFLICT(order_id) DO NOTHING""",
            (order["id"], owner, selected["id"], amount, selected["rate"], int(time.time())),
        )
    return True


def transfer(db, uid, ident):
    with db._conn() as c:
        c.execute("BEGIN IMMEDIATE")
        row = c.execute("SELECT * FROM order_rebates WHERE owner=? AND id=?", (uid, ident)).fetchone()
        if not row or row["refund_ref"]:
            raise Conflict("返利不存在或已冲正")
        if row["ledger_id"]:
            return row["ledger_id"]
        recovered = c.execute("SELECT COALESCE(SUM(amount),0) FROM rebate_recoveries WHERE order_id=?",
                              (row["order_id"],)).fetchone()[0]
        remaining = round(row["amount"] - recovered, 8)
        if remaining <= 0:
            raise Conflict("可结转返利已全部冲回")
        entry, created = db.apply_credit(
            uid,
            remaining,
            "affiliate",
            f"aff:transfer:{row['order_id']}",
            {"kind": "transfer", "order_id": row["order_id"], "rebate_id": ident, "rule": row["revision"]},
            transaction=c,
        )
        c.execute(
            "UPDATE order_rebates SET ledger_id=?,transferred_at=? WHERE id=?",
            (entry["id"], int(time.time()), ident),
        )
    if created:
        publish_balance_change(entry)
    return entry["id"]


def reverse_rebate(db, c, order_id, refund_ref):
    """供整单退款事务调用。返回需在退款提交后通知的流水，不触发渠道退款。"""
    row = c.execute("SELECT * FROM order_rebates WHERE order_id=?", (order_id,)).fetchone()
    if not row or row["refund_ref"] == refund_ref:
        return None
    if not refund_ref or row["refund_ref"]:
        raise Conflict("请核对原订单与退款凭据")
    ledger = None
    prior = c.execute("SELECT COALESCE(SUM(amount),0) FROM rebate_recoveries WHERE order_id=?",
                      (order_id,)).fetchone()[0]
    remaining = round(row["amount"] - prior, 8)
    if row["ledger_id"] and remaining > 0:
        ledger, created = db.apply_credit(
            row["owner"],
            -remaining,
            "rebate_reversal",
            f"aff:refund:{order_id}",
            {"original": row["ledger_id"], "refund": refund_ref, "order_id": order_id},
            transaction=c,
        )
        if not created:
            raise Conflict("请核对已存在的返利冲正")
    c.execute(
        "UPDATE order_rebates SET refund_ref=?,reversed_at=?,reversal_ledger=? WHERE id=?",
        (refund_ref, int(time.time()), ledger["id"] if ledger else None, row["id"]),
    )
    return ledger


def rewards(c, uid):
    tasks = [
        dict(r)
        for r in c.execute(
            """SELECT revision,trigger,result,created_at,ledger_id,
        json_extract(spec,'$.amount') amount FROM referral_tasks WHERE owner=? ORDER BY invitee DESC""",
            (uid,),
        )
    ]
    rebates = [
        dict(r)
        for r in c.execute(
            """SELECT id,revision,ROUND(amount-COALESCE((SELECT SUM(x.amount)
        FROM rebate_recoveries x WHERE x.order_id=order_rebates.order_id),0),8) amount,rate,created_at,ledger_id,
        transferred_at,reversed_at FROM order_rebates WHERE owner=? ORDER BY id DESC""",
            (uid,),
        )
    ]
    return {
        "tasks": tasks,
        "rebates": rebates,
        "rule": rule(c, uid),
        "recharge_default": RECHARGE if "recharge" in enabled_rewards() else None,
        "consumption": consumption_terms(consumption_rule(c, uid)),
        "available": sum(r["amount"] for r in rebates if not r["ledger_id"] and not r["reversed_at"]),
    }


# 旧部署的开关只作为兼容输入。未配置的站点不会因此新增支出。
LEGACY_REWARDS = {"affiliate_fixed": "registration", "affiliate_percent": "recharge",
                  "affiliate_revshare": "consumption"}


def enabled_rewards():
    return set(config.REFERRAL_REWARDS).union(LEGACY_REWARDS[k] for k in config.PLUGINS if k in LEGACY_REWARDS)


def external_plugins():
    return [name for name in config.PLUGINS if name not in LEGACY_REWARDS]


REGISTRATION = {
    "inviter_bonus": 1.0,       # 邀请人每邀一人得(美元)
    "invitee_bonus": 0.0,       # 被邀请人见面礼,0=不送
    "require_verified_email": False,  # True=仅在邮箱已验证时发放
    "max_invitees": 0,          # 每人最多计几次返佣,0=不限
}


def on_registered(user, inviter, **_):
    from core import site_settings
    if inviter:
        from core import portal_state
        c = portal_state.USER_DB._conn()
        if custom(c, inviter["id"]).get("amount") is not None or c.execute(
                "SELECT 1 FROM referral_tasks WHERE invitee=? AND trigger='first_call'", (user["id"],)).fetchone():
            return
    if site_settings.is_from_db("invite_rewards"):
        return  # 管理台规则已在注册事务中结算，不再叠加默认奖励。
    for key in ("inviter_bonus", "invitee_bonus"):
        if not math.isfinite(REGISTRATION[key]) or not 0 <= REGISTRATION[key] <= 100:
            raise ValueError(key + " must be finite and between 0 and 100")
    if not isinstance(REGISTRATION["max_invitees"], int) or REGISTRATION["max_invitees"] < 0:
        raise ValueError("max_invitees must be a nonnegative integer")
    if not inviter:
        return
    if REGISTRATION["require_verified_email"] and not user.get("email_verified_at"):
        return
    if REGISTRATION["max_invitees"]:
        from core.portal_state import USER_DB
        if USER_DB.count_invitees(inviter["id"]) > REGISTRATION["max_invitees"]:
            return
    if REGISTRATION["inviter_bonus"] > 0:
        credit(inviter["id"], REGISTRATION["inviter_bonus"], REASON_AFFILIATE,
               f"aff:invite:{user['id']}",
               meta={"kind": "fixed_invite", "source_user_id": user["id"]})
    if REGISTRATION["invitee_bonus"] > 0:
        credit(user["id"], REGISTRATION["invitee_bonus"], REASON_AFFILIATE,
               f"aff:welcome:{user['id']}",
               meta={"kind": "welcome", "inviter_id": inviter["id"]})


RECHARGE = {
    "rate": 0.20,          # 返佣比例
    "min_amount": 0.0,     # 低于此金额不返
    "max_per_event": 0.0,  # 单笔返佣上限,0=不限
    "on_redeem": True,     # 兑换码入账是否也返佣(防止绕过支付逃返佣)
    "first_only": False,   # 只返首充
}


def _payout(inviter, source_user, base_amount, idem_key, meta):
    if not math.isfinite(RECHARGE["rate"]) or not 0 <= RECHARGE["rate"] <= 1:
        raise ValueError("affiliate rate must be between 0 and 1")
    for key in ("min_amount", "max_per_event"):
        if not math.isfinite(RECHARGE[key]) or RECHARGE[key] < 0:
            raise ValueError(key + " must be finite and nonnegative")
    if base_amount is not None and not math.isfinite(base_amount):
        raise ValueError("base_amount must be finite")
    if not inviter or base_amount is None:
        return
    if base_amount < RECHARGE["min_amount"]:
        return
    from core import portal_state
    selected = rule(portal_state.USER_DB._conn(), inviter["id"])["rate"]
    rate = RECHARGE["rate"] if selected is None else selected / 100
    amount = base_amount * rate
    cap = RECHARGE["max_per_event"]
    if cap and amount > cap:
        amount = cap
    if amount <= 0:
        return
    credit(inviter["id"], amount, REASON_AFFILIATE, idem_key,
           meta=dict(meta, rate=rate,
                     source_user_id=(source_user or {}).get("id")))


def _is_first_recharge(db, user_id, exclude_key):
    """该用户此前是否已有过入账(充值/兑码)。用于 first_only。"""
    rows = db.list_ledger(user_id, limit=1000)
    prior = [r for r in rows
             if r["reason"] in ("recharge", "redeem") and r["idem_key"] != exclude_key]
    return not prior


def on_order_paid(order, user, inviter, **_):
    if order.get("managed_rebate"):
        return
    if RECHARGE["first_only"]:
        from core.portal_state import USER_DB
        if not _is_first_recharge(USER_DB, user["id"],
                                  f"recharge:{order['out_trade_no']}"):
            return
    _payout(inviter, user, order.get("amount"),
            idem_key=f"aff:order:{order['id']}",
            meta={"order_id": order["id"], "kind": "recharge"})


def on_code_redeemed(code, user, inviter, **_):
    if not RECHARGE["on_redeem"]:
        return
    value = code.get("value") or 0
    if value <= 0:          # 负值码是扣款/纠错,不返佣
        return
    _payout(inviter, user, value,
            idem_key=f"aff:code:{code['id']}",
            meta={"code_id": code["id"], "kind": "redeem"})


CONSUMPTION = {
    "rate": 0.05,          # 按被邀请人实扣金额的比例分成
    "min_payout": 0.000001,  # 低于此金额不记账(避免大量 0 值流水)
}


def consumption_rule(c, owner=None):
    from core.site_release import setting
    current = setting(c, "referral_consumption") or {
        "enabled": "consumption" in enabled_rewards(),
        "percent": float(Decimal(str(CONSUMPTION["rate"])) * 100),
        "revision": 0, "actor": None, "updated_at": None}
    if owner and current["enabled"]:
        terms = custom(c, owner)
        if "percent" in terms:
            current.update(percent=terms["percent"], enabled=terms["percent"] > 0, personal_revision=terms["revision"])
    return current


def save_consumption(db, actor, enabled, percent, revision):
    if not math.isfinite(percent) or not 0 <= percent <= 100 or round(percent, 4) != percent:
        raise ValueError("分成比例须在 0 到 100 之间，最多四位小数")
    if enabled and percent == 0:
        raise ValueError("开启消费分成时，比例必须大于 0")
    with db._conn() as c:
        c.execute("BEGIN IMMEDIATE")
        current = consumption_rule(c)
        if revision != current["revision"]:
            raise Conflict("消费分成已被其他管理员修改，请刷新后重新核对")
        if current["enabled"] == enabled and current["percent"] == percent and revision:
            return current
        rule = dict(enabled=enabled, percent=percent, revision=revision + 1,
                    updated_at=int(time.time()), actor=actor)
        c.execute("""INSERT INTO settings(key,value) VALUES('referral_consumption',?)
                     ON CONFLICT(key) DO UPDATE SET value=excluded.value""", (_dump(rule),))
    return rule


def consumption_terms(rule):
    if not rule["enabled"]:
        return None
    return {"rate": float(Decimal(str(rule["percent"])) / 100), "min_payout": CONSUMPTION["min_payout"]}


def on_usage(log_id, user, actual_cost, snapshot=None, *, legacy=False, **_):
    if (snapshot or {}).get("policy") == "subscription" or not actual_cost or actual_cost <= 0:
        return
    inviter_id = (user or {}).get("inviter_id")
    if not inviter_id:
        return
    if "referral_consumption" in (snapshot or {}):
        rule = snapshot["referral_consumption"]
    else:
        # 兼容直接发送旧格式事件的调用方。手动注册旧处理器仅在无后台设置时有效。
        from core import portal_state
        rule = consumption_rule(portal_state.USER_DB._conn(), inviter_id)
        if legacy and not rule["revision"] and not rule.get("personal_revision"):
            rule["enabled"] = True
    terms = consumption_terms(rule)
    if not terms or not 0 < terms["rate"] <= 1:
        return
    amount = actual_cost * terms["rate"]
    if amount < terms["min_payout"]:
        return
    credit(inviter_id, amount, REASON_AFFILIATE, f"aff:usage:{log_id}",
           meta={"kind": "revshare", "log_id": log_id, "source_user_id": user["id"],
                 "rate": terms["rate"], "consumption_revision": rule["revision"],
                 "personal_revision": rule.get("personal_revision")})


def register_rewards():
    enabled = enabled_rewards()
    for group, event, fn in (("registration", "user.registered", on_registered),
                             ("recharge", "order.paid", on_order_paid),
                             ("recharge", "code.redeemed", on_code_redeemed)):
        if group in enabled and fn not in hooks.handlers(event):
            hooks.on(event)(fn)
    # 开关支持运行中修改，始终只挂接一次，由结算时的配置决定是否入账。
    if on_usage not in hooks.handlers("usage.recorded"):
        hooks.on("usage.recorded")(on_usage)


def reward_defaults(consumption):
    enabled = enabled_rewards()
    return {"registration": REGISTRATION if "registration" in enabled else None,
            "recharge": RECHARGE if "recharge" in enabled else None,
            "consumption": consumption_terms(consumption)}
