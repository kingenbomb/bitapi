"""客户钱包和员工资金复核共用 USD 账本与筛选口径。"""
import time
from typing import Literal

from fastapi import Depends, HTTPException, Query
from pydantic import Field

from core import portal_state, refundable, subscriptions, wallet, workforce
from core.credit import publish_balance_change
from routers.portal_ops import Decision, Form, need
from routers.portal_shared import current_user, require_admin, router


def _db():
    return portal_state.USER_DB


def funds_access(user=Depends(need("funds"))):
    if not {"finance", "amounts"} <= set(workforce.permissions(_db(), user)):
        raise HTTPException(403, "缺少财务或金额查看权限")
    return user


def _statement(uid, view, offset, query, actor=None):
    db = _db()
    wallet.expire(db, uid)
    with db._conn() as c:
        c.execute("BEGIN")
        if not c.execute("SELECT 1 FROM users WHERE id=?", (uid,)).fetchone():
            raise HTTPException(404, "钱包不存在")
        result = wallet.history(c, uid, view, offset, query.strip(), actor is not None)
        result["summary"] = wallet.overview(c, uid)
        if actor is not None:
            result["version"] = wallet.version(c, uid, actor)
        else:
            basis = refundable.facts(c, uid)
            result["summary"].update({k: basis[k] for k in ("principal", "refundable", "other", "verified_history")})
            if view == "orders":
                by_id = {o["id"]: o for o in basis["items"]}
                for row in result["items"]:
                    receipt = by_id.get(row["id"])
                    if receipt:
                        row.update({k: receipt[k] for k in ("refundable", "refunded", "billable", "lock")})
    return result


View = Literal["holds", "ledger", "changes", "grants", "orders", "pending"]


@router.get("/wallet")
def my_wallet(view: View = "holds", offset: int = Query(0, ge=0), query: str = Query("", max_length=160),
              user=Depends(current_user)):
    return _statement(user["id"], view, offset, query)


class WarningForm(Form):
    warning: float = Field(ge=0, allow_inf_nan=False)


@router.put("/wallet/warning")
def set_warning(req: WarningForm, user=Depends(current_user)):
    with _db()._conn() as c:
        c.execute("""INSERT INTO wallet_preferences(user_id,warning) VALUES(?,?)
            ON CONFLICT(user_id) DO UPDATE SET warning=excluded.warning""", (user["id"],req.warning))
    return {"warning": req.warning}


@router.get("/ops/funds")
def wallets(q: str = Query("", max_length=120), offset: int = Query(0, ge=0),
            queue: Literal["all", "pending", "changes"] = "all", request_id: str = Query("", max_length=160),
            user=Depends(funds_access)):
    db = _db()
    rows, total = db.search_users(q=q, offset=offset, limit=20, wallet_queue=queue,
                                  wallet_request=request_id.strip())
    items = []
    with db._conn() as c:
        for u in rows:
            uid = u["id"]
            pending, changes = c.execute("""SELECT
                (SELECT COUNT(*) FROM wallet_holds WHERE user_id=? AND state='pending'),
                (SELECT COUNT(*) FROM wallet_changes WHERE user_id=? AND state='pending')""", (uid,uid)).fetchone()
            items.append({"id": uid, "email": u["email"][:2] + "***@" + u["email"].split("@")[-1],
                          "pending": pending, "changes": changes, "status": u["status"]})
    return {"items": items, "total": total, "actor": user["id"]}


@router.get("/ops/funds/{uid}")
def wallet_details(uid: int, view: View = "holds", offset: int = Query(0, ge=0),
                   query: str = Query("", max_length=160), user=Depends(funds_access)):
    return _statement(uid, view, offset, query, user["id"])


class Change(Form):
    target_id: int = Field(gt=0, lt=2**63)
    action: Literal["freeze", "unfreeze", "adjust", "grant", "compensate", "gift_plan"]
    version_id: int | None = Field(None,gt=0,lt=2**63)
    starts_at: int | None = Field(None,gt=0,le=253402300799)
    amount: float = Field(allow_inf_nan=False)
    reason: str = Field(min_length=1, max_length=300)
    expires_at: int | None = Field(None, gt=0, le=253402300799)
    model: str | None = Field(None, min_length=1, max_length=200)
    version: str = Field(min_length=64, max_length=64)


def _can_apply(c, actor):
    initiator = c.execute("SELECT status,role FROM users WHERE id=?", (actor,)).fetchone()
    return initiator and initiator["status"] == "active" and (
        initiator["role"] == "admin" or {"finance","amounts","funds","fund_request"} <= set(
            workforce.access(c, actor)["capabilities"]))


@router.post("/ops/funds/changes")
def request_change(req: Change, user=Depends(funds_access)):
    db, uid, actor = _db(), req.target_id, user["id"]
    if uid == actor:
        raise HTTPException(403, "不能为自己申请资金变动")
    if req.model and req.action == "grant":
        from core.adapter import model_to_channel
        if req.model not in model_to_channel():
            raise HTTPException(400, "请填写已启用的模型 ID")
    wallet.expire(db, uid)
    with db._conn() as c:
        c.execute("BEGIN IMMEDIATE")
        if not _can_apply(c, actor):
            raise HTTPException(403, "缺少资金申请权限")
        try:
            wallet.check_change(c, dict(req.model_dump(), user_id=uid, actor=actor))
            if req.action == "gift_plan":
                subscriptions.version(c,req.version_id,sale=True)
                if req.starts_at and req.starts_at<=time.time():
                    raise wallet.Conflict("计划生效时间必须在未来")
            elif req.version_id or req.starts_at:
                raise wallet.Conflict("仅赠送订阅可指定销售版本和开始时间")
        except wallet.Conflict as exc:
            raise HTTPException(409, str(exc)) from exc
        ident = c.execute("""INSERT INTO wallet_changes
            (user_id,actor,action,amount,reason,expires_at,model,version,created_at)
            VALUES(?,?,?,?,?,?,?,?,?)""", (uid,actor,req.action,req.amount,req.reason,req.expires_at,
                                          req.model,req.version,int(time.time()))).lastrowid
        if req.action == "gift_plan":
            c.execute("INSERT INTO subscription_gifts VALUES(?,?,?)",(ident,req.version_id,req.starts_at))
        workforce.event(c, uid, "提交资金申请", f"申请 #{ident}", actor)
    return {"id": ident, "state": "pending"}


@router.post("/ops/funds/changes/{ident}/decision")
def review_change(ident: int, req: Decision, user=Depends(require_admin)):
    db, reviewer, ledger = _db(), user["id"], None
    with db._conn() as c:
        c.execute("BEGIN IMMEDIATE")
        row = c.execute("SELECT * FROM wallet_changes WHERE id=?", (ident,)).fetchone()
        if not row or row["state"] != "pending":
            raise HTTPException(409, "申请已处理或不存在")
        uid = row["user_id"]
        if reviewer in (row["actor"], uid):
            raise HTTPException(403, "申请人、账户持有人不能复核自己的申请")
        if req.approve:
            if not _can_apply(c, row["actor"]):
                raise HTTPException(409, "申请人已失去权限")
            try:
                ledger = wallet.apply_change(db, c, row, reviewer)
            except wallet.Conflict as exc:
                raise HTTPException(409, str(exc)) from exc
        state = "approved" if req.approve else "rejected"
        c.execute("""UPDATE wallet_changes SET state=?,reviewer=?,decision=?,reviewed_at=?,ledger_id=?
                     WHERE id=?""", (state,reviewer,req.note,int(time.time()),ledger["id"] if ledger else None,ident))
        workforce.event(c, uid, "通过资金申请" if req.approve else "驳回资金申请", f"申请 #{ident}", reviewer)
    if ledger:
        publish_balance_change(ledger)
        portal_state.BILLING.invalidate()
    return {"state": state}


@router.post("/ops/funds/retry/{ident}")
def recover_usage(ident: int, user=Depends(require_admin)):
    try:
        return {"usage_id": portal_state.BILLING.retry_settlement(ident, user["id"])}
    except wallet.Conflict as exc:
        raise HTTPException(409, str(exc)) from exc
