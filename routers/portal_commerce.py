"""个人订阅、收银台、发布与收款核对。所有写入口使用门户会话及 CSRF 保护。"""

from contextlib import contextmanager
import time
from typing import Literal

from fastapi import Depends, HTTPException, Query
from pydantic import Field

from core import adapter, checkout, orders, portal_state, referrals, subscriptions as plans, wallet, workforce
from routers.portal_ops import Form, need
from routers.portal_shared import current_user, require_admin, router


def _db():
    return portal_state.USER_DB


@contextmanager
def _checked():
    try:
        yield
    except (wallet.Conflict, orders.OrderError) as exc:
        raise HTTPException(409, str(exc)) from exc


@router.get("/subscriptions")
def my_subscriptions(user=Depends(current_user), team_options: bool = False):
    db, uid = _db(), user["id"]
    with _checked():
        funds = wallet.snapshot(db, uid)
        with db._conn() as c:
            c.execute("BEGIN")
            available = plans.catalog(c)
            active = plans.customer(c, uid)
            if team_options:
                from core.teams import seat_options
                recipients = seat_options(c, uid, int(time.time()))
        return {
            "products": available,
            "items": active,
            "available": funds["available"],
            "channels": checkout.channels(c, "subscription"),
            **({"recipients": recipients} if team_options else {}),
        }


class Binding(Form):
    subscription_id: int | None = Field(None, gt=0, lt=2**63)


@router.put("/keys/{key_id}/subscription")
def bind_key(key_id: int, req: Binding, user=Depends(current_user)):
    uid = user["id"]
    with _checked(), _db()._conn() as c:
        c.execute("BEGIN IMMEDIATE")
        key = c.execute("SELECT * FROM api_keys WHERE id=? AND user_id=?", (key_id, uid)).fetchone()
        if not key:
            raise HTTPException(404, "密钥不存在")
        if c.execute("SELECT 1 FROM team_keys WHERE key_id=?", (key_id,)).fetchone():
            raise wallet.Conflict("团队密钥由团队额度或成员席位结算，不能另绑个人套餐")
        if req.subscription_id:
            sub = plans.current(c, uid, req.subscription_id)
            if (
                plans.state(sub, time.time()) != "active"
                or key["status"] != "active"
                or (key["expires_at"] and key["expires_at"] <= time.time())
            ):
                raise wallet.Conflict("仅可绑定生效中的密钥和订阅")
            c.execute(
                """INSERT INTO subscription_keys VALUES(?,?,?) ON CONFLICT(key_id) DO UPDATE SET
                       subscription_id=excluded.subscription_id""",
                (key_id, uid, req.subscription_id),
            )
        else:
            c.execute("DELETE FROM subscription_keys WHERE key_id=? AND user_id=?", (key_id, uid))
        workforce.event(
            c,
            uid,
            "变更密钥计费",
            f"密钥 #{key_id} · " + (f"订阅 #{req.subscription_id}" if req.subscription_id else "原分组计费"),
            uid,
        )
    return {"subscription_id": req.subscription_id}


class Preferences(Form):
    period_id: int = Field(gt=0, lt=2**63)
    auto_renew: bool
    authorized_price: float | None = Field(None, gt=0, allow_inf_nan=False)
    overage: bool


@router.put("/subscriptions/{sid}/preferences")
def set_preferences(sid: int, req: Preferences, user=Depends(current_user)):
    with _checked(), _db()._conn() as c:
        c.execute("BEGIN IMMEDIATE")
        plans.preferences(c, user["id"], sid, req)
    return {"ok": True}


@router.get("/referrals")
def referral_account(user=Depends(current_user)):
    return referrals.rewards(_db()._conn(), user["id"])


@router.post("/referrals/{ident}/transfer")
def transfer_rebate(ident: int, user=Depends(current_user)):
    with _checked():
        return {"ledger_id": referrals.transfer(_db(), user["id"], ident)}


class Quote(Form):
    kind: Literal["recharge", "purchase", "upgrade"]
    seat_member_id: int | None = Field(None, gt=0, lt=2**63)
    provider: Literal["balance", "mock", "epay", "alipay", "wechat"]
    amount: float | None = Field(None, gt=0, allow_inf_nan=False)
    version_id: int | None = Field(None, gt=0, lt=2**63)
    subscription_id: int | None = Field(None, gt=0, lt=2**63)


@router.post("/checkout/quotes")
def quote_order(req: Quote, user=Depends(current_user)):
    with _checked():
        return checkout.preview(_db(), user["id"], req)


@router.post("/checkout/quotes/{token}/confirm")
def confirm_order(token: str, user=Depends(current_user)):
    with _checked():
        uid, db = user["id"], _db()
        oid = checkout.confirm(db, uid, token)
        return checkout.order_details(db, uid, oid, resume=True)


@router.post("/checkout/orders/{oid}/{action}")
def act_on_order(oid: int, action: Literal["resume", "query", "cancel"], user=Depends(current_user)):
    uid, db = user["id"], _db()
    with _checked():
        if action == "cancel":
            checkout.cancel(db, uid, oid)
        if action == "query":
            row = db.get_order(oid)
            if not row or row["user_id"] != uid:
                raise HTTPException(404, "订单不存在")
            if row["status"] in ("pending", "expired", "failed"):
                return checkout.requery(db, row)
        return checkout.order_details(db, uid, oid, resume=action == "resume")


class Release(Form):
    name: str = Field(min_length=1, max_length=96)
    code: str = Field(pattern=r"^[A-Za-z0-9_-]{1,48}$")
    revision: int = Field(ge=0)
    position: int = Field(ge=0, le=100000)


class Service(Release):
    commitment: str = Field(min_length=1, max_length=600)
    delivery: str = Field(min_length=1, max_length=240)
    scenario: str = Field(min_length=1, max_length=240)
    exclusions: str = Field(min_length=1, max_length=400)
    effective_at: int = Field(ge=0, le=253402300799)


class Product(Release):
    service_id: int = Field(gt=0, lt=2**63)
    family: str = Field(min_length=1, max_length=64)
    level: int = Field(gt=0, le=10000)
    months: Literal[1, 3, 12]
    price: float = Field(gt=0, allow_inf_nan=False)
    models: list[str] = Field(min_length=1, max_length=200)
    five_hour: float = Field(gt=0, allow_inf_nan=False)
    seven_day: float = Field(gt=0, allow_inf_nan=False)
    monthly: float = Field(gt=0, allow_inf_nan=False)


@router.get("/admin/catalog")
def sales_catalog(user=Depends(require_admin)):
    c = _db()._conn()
    return {
        "versions": plans.catalog(c, admin=True),
        "models": sorted(adapter.model_to_channel()),
        "rules": checkout.rules(c),
        "referrals": [dict(r) for r in c.execute("SELECT * FROM referral_rules ORDER BY id DESC")],
    }


def _publish(kind, req, actor):
    spec = req.model_dump(exclude={"position", "revision"})
    if kind == "product":
        if round(req.price, 2) != req.price:
            raise HTTPException(400, "价格最多两位小数")
        if not req.five_hour <= req.seven_day <= req.monthly:
            raise HTTPException(400, "额度应满足五小时 ≤ 七天 ≤ 月度")
        rates = {}
        models = adapter.model_to_channel()
        for model in req.models:
            if model not in models or model in rates:
                raise HTTPException(400, "请选择已启用且不重复的模型")
            try:
                rate = portal_state.PRICING.resolve_listed(model, None)
            except ValueError as exc:
                raise HTTPException(400, f"{model} 缺少通用价格") from exc
            rates[model] = {
                k: v
                for k, v in rate.items()
                if k.endswith("_price")
                or k in ("billing_mode", "price_rules", "long_threshold", "id", "source", "pricing_model", "model_pattern")
            }
        spec["rates"] = rates
    with _checked(), _db()._conn() as c:
        c.execute("BEGIN IMMEDIATE")
        return {"id": plans.publish(c, kind, spec, actor, req.revision, req.position)}


@router.post("/admin/catalog/services")
def publish_service(req: Service, user=Depends(require_admin)):
    return _publish("service", req, user["id"])


@router.post("/admin/catalog/products")
def publish_product(req: Product, user=Depends(require_admin)):
    return _publish("product", req, user["id"])


class Listing(Form):
    revision: int = Field(ge=1)
    enabled: bool
    position: int = Field(ge=0, le=100000)


@router.put("/admin/catalog/listings/{version_id}")
def change_listing(version_id: int, req: Listing, user=Depends(require_admin)):
    with _db()._conn() as c:
        if not c.execute(
            """UPDATE sales_listings SET enabled=?,position=?,revision=revision+1
                WHERE version_id=? AND revision=?""",
            (req.enabled, req.position, version_id, req.revision),
        ).rowcount:
            raise HTTPException(409, "已发布其他版本，请刷新")
    return {"ok": True}


Channel = Literal["epay", "alipay", "wechat", "mock"]


class Rules(Form):
    revision: int = Field(ge=0)
    ttl: int = Field(ge=60, le=86400)
    title: str = Field(min_length=1, max_length=36)
    pending_limit: int = Field(ge=0, le=10000)
    cancel_limit: int = Field(ge=0, le=10000)
    recharge_channels: list[Channel]
    subscription_channels: list[Channel]


@router.put("/admin/checkout/rules")
def update_checkout(req: Rules, user=Depends(require_admin)):
    with _db()._conn() as c:
        c.execute("BEGIN IMMEDIATE")
        if checkout.rules(c)["revision"] != req.revision:
            raise HTTPException(409, "收银设置已变化，请刷新")
        rev = c.execute(
            "INSERT INTO checkout_rules(spec,actor,created_at) VALUES(?,?,?)",
            (req.model_dump_json(exclude={"revision"}), user["id"], int(time.time())),
        ).lastrowid
    return {"revision": rev}


class Rewards(Form):
    owner: int = Field(ge=0, lt=2**63)
    trigger: Literal["registration", "first_call"]
    rate: float | None = Field(None, ge=0, le=100, allow_inf_nan=False)


class ConsumptionRule(Form):
    enabled: bool = Field(strict=True)
    percent: float = Field(strict=True, allow_inf_nan=False, ge=0, le=100)
    revision: int = Field(strict=True, ge=0, lt=2**63)


@router.put("/admin/checkout/referrals/consumption")
def set_consumption(req: ConsumptionRule, user=Depends(require_admin)):
    try:
        return referrals.save_consumption(_db(), user["id"], req.enabled, req.percent, req.revision)
    except wallet.Conflict as exc:
        raise HTTPException(409, str(exc)) from exc
    except ValueError as exc:
        raise HTTPException(422, str(exc)) from exc


@router.get("/admin/checkout/referrals")
def referral_history(view: Literal["rules", "tasks", "rebates"] = "rules",
                     owner: int | None = Query(None, ge=0, lt=2**63),
                     offset: int = Query(0, ge=0, lt=2**63), user=Depends(require_admin)):
    import json
    with _db()._conn() as c:
        c.execute("BEGIN")
        table, cols, sort = {
            "rules": ("referral_rules", "r.*,(SELECT spec FROM referral_terms WHERE revision=r.id) spec", "r.id"),
            "tasks": ("referral_tasks", """r.invitee AS id,r.owner,r.revision,r.trigger,r.result,r.usage_id,
                r.ledger_id,r.created_at,json_extract(r.spec,'$.amount') amount""", "r.invitee"),
            "rebates": ("order_rebates", """r.id,r.owner,r.revision,r.amount,r.rate,r.created_at,r.ledger_id,
                r.transferred_at,r.reversed_at,r.reversal_ledger,
                (SELECT out_trade_no FROM orders WHERE id=r.order_id) out_trade_no,
                (SELECT COALESCE(sum(amount),0) FROM rebate_recoveries WHERE order_id=r.order_id) recovered""",
                "r.id"),
        }[view]
        sql = " FROM " + table + " r"
        args = []
        if owner is not None:
            sql += " WHERE r.owner=?"
            args.append(owner)
        total = c.execute("SELECT count(*)" + sql, args).fetchone()[0]
        rows = c.execute("SELECT " + cols + sql + " ORDER BY " + sort + " DESC LIMIT 20 OFFSET ?", (*args, offset))
        consumption = referrals.consumption_rule(c)
        items = [dict(row) for row in rows]
        if view == "rules":
            for row in items:
                if row["spec"] is not None:
                    row["spec"] = json.loads(row["spec"])
        return {"total": total, "items": items, "global_rule": referrals.custom(c, 0),
                "owner": owner, "rule": referrals.rule(c, owner or 0), "fixed": referrals.fixed_policy(c, owner or 0),
                "defaults": referrals.reward_defaults(consumption), "consumption": consumption}


class PersonalRewards(Form):
    revision: int = Field(strict=True, ge=0, lt=2**63)
    code: str = Field("", max_length=32)
    trigger: Literal["registration", "first_call"] | None = None
    amount: float | None = Field(None, strict=True, ge=0, allow_inf_nan=False)
    max_invitees: int | None = Field(None, strict=True, ge=0, lt=2**53)
    rate: float | None = Field(None, strict=True, ge=0, le=100, allow_inf_nan=False)
    percent: float | None = Field(None, strict=True, ge=0, le=100, allow_inf_nan=False)


class DefaultRewards(Form):
    revision: int = Field(strict=True, ge=0, lt=2**63)
    trigger: Literal["registration", "first_call"]
    fixed: dict
    previous_fixed: dict
    rate: float | None = Field(strict=True, ge=0, le=100, allow_inf_nan=False)
    recharge_percent: float | None = Field(None, strict=True, ge=0, le=100, allow_inf_nan=False)


def _reward_owner(c, u):
    return dict(id=u["id"], email=u["email"], name=u["display_name"], original_code=u["aff_code"],
                status=u["status"], terms=referrals.custom(c, u["id"]))


@router.get("/admin/checkout/referrals/users")
def reward_owners(q: str = Query("", max_length=200), custom_only: bool = False,
                  owner: int | None = Query(None, ge=1, lt=2**63),
                  offset: int = Query(0, ge=0, lt=2**31), user=Depends(require_admin)):
    db = _db()
    rows, total = db.search_users(q=q, user_id=owner, custom_only=custom_only, limit=20, offset=offset)
    with db._conn() as c:
        c.execute("BEGIN")
        return {"total": total, "items": [_reward_owner(c, row) for row in rows]}


@router.put("/admin/checkout/referrals/users/{owner}")
def save_personal_rewards(owner: int, req: PersonalRewards, user=Depends(require_admin)):
    if not 0 < owner < 2**63:
        raise HTTPException(422, "请指定邀请人")
    spec = req.model_dump(exclude={"revision"}, exclude_none=True)
    spec["code"] = req.code.strip()
    try:
        for key in ("amount", "rate", "percent"):
            if key in spec and round(spec[key], 4) != spec[key]:
                raise ValueError("金额和比例最多四位小数")
        with _checked(), _db()._conn() as c:
            c.execute("BEGIN IMMEDIATE")
            referrals.publish(c, user["id"], owner, spec, req.revision)
            return referrals.custom(c, owner)
    except LookupError as exc:
        raise HTTPException(404, str(exc)) from exc
    except ValueError as exc:
        raise HTTPException(422, str(exc)) from exc


@router.put("/admin/checkout/referrals/defaults")
def save_reward_defaults(req: DefaultRewards, user=Depends(require_admin)):
    from core import site_settings, site_release
    try:
        fixed = site_settings.validate("invite_rewards", req.fixed)
        if req.rate and round(req.rate, 4) != req.rate:
            raise ValueError("充值比例最多四位小数")
        with _checked(), _db()._conn() as c:
            c.execute("BEGIN IMMEDIATE")
            if referrals.fixed_policy(c) != req.previous_fixed:
                raise wallet.Conflict("固定奖励已更新，请刷新后重新核对")
            if fixed != req.previous_fixed:
                site_release.write(c, "invite_rewards", fixed)
            spec = dict(trigger=req.trigger, rate=req.rate, fixed=fixed,
                        recharge_percent=req.rate or req.recharge_percent)
            return {"id": referrals.publish(c, user["id"], 0, spec, req.revision)}
    except ValueError as exc:
        raise HTTPException(422, str(exc)) from exc


@router.post("/admin/checkout/referrals")
def update_rewards(req: Rewards, user=Depends(require_admin)):
    try:
        with _checked(), _db()._conn() as c:
            c.execute("BEGIN IMMEDIATE")
            return {"id": referrals.publish(c, user["id"], req.owner,
                                            {"trigger": req.trigger, "rate": req.rate})}
    except LookupError as exc:
        raise HTTPException(404, str(exc)) from exc


@router.get("/ops/commerce")
def commerce(
    view: Literal["orders", "unmatched", "subscriptions"] = "orders",
    uid: int | None = Query(None, gt=0, lt=2**63),
    org_id: int | None = Query(None, gt=0, lt=2**63),
    number: str = Query("", max_length=140),
    trade_no: str = Query("", max_length=200),
    provider: str = Query("", max_length=64),
    kind: Literal["", "recharge", "purchase", "upgrade"] = "",
    subscription_id: int | None = Query(None, gt=0, lt=2**63),
    since: int = Query(0, ge=0, lt=2**63),
    until: int = Query(0, ge=0, lt=2**63),
    status: str = Query("", max_length=32),
    offset: int = Query(0, ge=0),
    user=Depends(need("finance")),
):
    db = _db()
    if "amounts" not in workforce.permissions(db, user):
        raise HTTPException(403, "缺少金额权限")
    with db._conn() as c:
        c.execute("BEGIN")
        if org_id and uid:
            raise HTTPException(422, "请选择个人或企业其中一个主体")
        return checkout.workspace(c, -org_id if org_id else uid, number.strip(), status, offset, view,
                                  provider=provider.strip(), trade_no=trade_no.strip(), kind=kind,
                                  since=since, until=until, subscription_id=subscription_id)


@router.post("/admin/checkout/orders/{oid}/retry")
def retry_order(oid: int, user=Depends(require_admin)):
    db = _db()
    with _checked():
        order = db.get_order(oid)
        if not order or order["status"] not in ("paid", "recharging", "completed"):
            raise wallet.Conflict("尚未核实收到款项，请先查单")
        if order["status"] == "recharging":
            with db._conn() as c:
                c.execute(
                    """UPDATE orders SET status='paid' WHERE id=? AND status='recharging'
                    AND lease_version=? AND paid_at<?""",
                    (oid, order["lease_version"], int(time.time()) - orders.STUCK_AFTER),
                )
        orders.fulfil(db, order["out_trade_no"])
        result = checkout.order_details(db, order["user_id"], oid)
        if result["status"] != "completed":
            raise wallet.Conflict("订单仍未履约，请核对异常回款或等待当前处理结束")
        return result


class Note(Form):
    note: str = Field(min_length=1, max_length=360)


@router.post("/admin/checkout/checks/{ident}")
def review_receipt(ident: int, req: Note, user=Depends(require_admin)):
    with _db()._conn() as c:
        if not c.execute(
            """UPDATE payment_checks SET reviewer=?,reviewed_at=?,note=?
            WHERE id=? AND reason<>'matched' AND reviewer IS NULL""",
            (user["id"], int(time.time()), req.note, ident),
        ).rowcount:
            raise HTTPException(409, "记录不存在或已核对")
    return {"ok": True}
