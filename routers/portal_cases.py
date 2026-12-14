"""个人售后和员工工作台。所有详情、附件与动作均重验访问范围。"""

from contextlib import contextmanager
import hashlib
import json
from typing import Annotated, Literal
from urllib.parse import quote

from fastapi import Depends, HTTPException, Path, Query, Response
from pydantic import Field, field_validator

from core import after_sales, cases, desk, portal_state, refundable, wallet
from routers.portal_ops import Form
from routers.portal_shared import current_user, router

Ident = Annotated[int, Path(gt=0, lt=2**63)]
Reference = Annotated[str, Field(min_length=1, max_length=180)]


class Upload(Form):
    name: str = Field(min_length=1, max_length=120)
    content: str = Field(min_length=1, max_length=2796204)


class Message(Form):
    note: str = Field("", max_length=3000)
    file: Upload | None = None
    buyer: str = Field("", max_length=100, pattern=r"^[^\r\n]*$")
    amount: float | None = Field(None, gt=0, lt=1e12, allow_inf_nan=False)

    @field_validator("amount")
    @classmethod
    def precision(cls, value):
        if value is not None and round(value, 8) != value:
            raise ValueError("金额最多 8 位小数")
        return value


class Submission(Message):
    submission: str = Field(min_length=8, max_length=80)
    kind: Literal["ticket", "invoice", "refund", "dispute", "difference", "chargeback", "complaint"]
    uid: int | None = Field(None, gt=0, lt=2**63)
    title: str = Field("", max_length=140)
    expected: str = Field("", max_length=600)
    category: str = Field("other", max_length=40)
    order_no: Reference | None = None
    request_id: Reference | None = None
    external: Reference | None = None
    balance: bool = False
    notify: bool = False
    orders: list[Reference] = Field(default_factory=list, max_length=100)
    batch: str = Field("", max_length=120)
    difference: float = Field(0, allow_inf_nan=False)
    unit: Literal["USD", "CNY", "毛"] = "USD"


class Action(Message):
    action: str = Field(min_length=1, max_length=24)
    revision: int | None = Field(None, ge=1)
    policy: str = Field("", max_length=40)
    topic: str = Field("", max_length=40)
    priority: str = Field("", max_length=20)
    assignee: int | None = Field(None, gt=0, lt=2**63)


class Page(Form):
    kind: str = ""
    owner: Literal["", "mine", "unassigned"] = ""
    state: str = ""
    category: str = ""
    batch: str = ""
    uid: int | None = Field(None, gt=0, lt=2**63)
    org_id: int | None = Field(None, gt=0, lt=2**63)
    q: str = Field("", max_length=180)
    pending: bool = False
    offset: int = Field(0, ge=0, lt=2**31)


@contextmanager
def checked(db, actor, staff=False, cid=None, action="access"):
    try:
        yield
    except (cases.Forbidden, wallet.Conflict) as exc:
        if cid:
            with db._conn() as c:
                cases.audit(
                    c, cid, actor, staff, action, "denied" if isinstance(exc, cases.Forbidden) else "conflict"
                )
        if isinstance(exc, cases.Forbidden):
            raise HTTPException(403, "没有访问此记录的权限") from exc
        raise HTTPException(409, str(exc)) from exc


@router.get("/service/basis")
def personal_basis(user=Depends(current_user)):
    with portal_state.USER_DB._conn() as c:
        c.execute("BEGIN")
        return refundable.facts(c, user["id"])


@router.get("/ops/desk/basis")
def invoice_basis(uid: int = Query(gt=0, lt=2**63), user=Depends(current_user)):
    db, actor = portal_state.USER_DB, user["id"]
    with checked(db, actor, True), db._conn() as c:
        c.execute("BEGIN IMMEDIATE")
        cases.require(cases.caps(c, actor), "desk", "care", "amounts", "prepare_case")
        cases.check(uid != actor, "请从个人入口申请")
        after_sales._person(c, uid)
        cases.audit(c, 0, actor, True, "basis:" + str(uid))
        return refundable.facts(c, uid)


@router.get("/ops/desk/sources")
def sources(
    q: str = Query("", max_length=180), offset: int = Query(0, ge=0, lt=2**31), user=Depends(current_user)
):
    db, actor = portal_state.USER_DB, user["id"]
    with checked(db, actor, True), db._conn() as c:
        c.execute("BEGIN")
        return desk.sources(c, actor, q.strip(), offset)


@router.get("/ops/desk/audit/{cid}")
def case_audit(cid: Ident, offset: int = Query(0, ge=0, lt=2**31), user=Depends(current_user)):
    db, actor = portal_state.USER_DB, user["id"]
    with checked(db, actor, True, cid, "audit"), db._conn() as c:
        c.execute("BEGIN")
        cases.require(cases.caps(c, actor), "case_audit")
        subject = c.execute("SELECT user_id FROM service_cases WHERE id=?", (cid,)).fetchone()
        if subject and cases.affiliated(c, subject[0], actor):
            raise cases.Forbidden
        return {
            "total": c.execute("SELECT count(*) FROM case_audit WHERE case_id=?", (cid,)).fetchone()[0],
            "items": [
                dict(a)
                for a in c.execute(
                    """SELECT * FROM case_audit WHERE case_id=?
            ORDER BY id DESC LIMIT 50 OFFSET ?""",
                    (cid, offset),
                )
            ]
        }


@router.get("/service/cases")
def case_list(staff: bool = False, query: Page = Depends(), user=Depends(current_user)):
    db, actor = portal_state.USER_DB, user["id"]
    with checked(db, actor, staff), db._conn() as c:
        c.execute("BEGIN")
        return desk.queue(c, actor, staff, query)


@router.get("/service/cases/{cid}")
def case_detail(cid: Ident, staff: bool = False, user=Depends(current_user)):
    db, actor = portal_state.USER_DB, user["id"]
    with checked(db, actor, staff, cid, "view"), db._conn() as c:
        c.execute("BEGIN IMMEDIATE")
        r, perms = cases.visible(c, cid, actor, staff)
        result = desk.detail(c, r, actor, staff, perms)
        cases.audit(c, cid, actor, staff, "view")
        cases.seen(c, cid, actor, staff, result["events"][-1]["id"])
        return result


def download(name, body):
    return Response(
        body,
        media_type="application/octet-stream",
        headers={
            "Content-Disposition": "attachment; filename*=UTF-8''" + quote(name, safe=""),
            "Cache-Control": "private, no-store",
            "X-Content-Type-Options": "nosniff",
        },
    )


@router.get("/service/cases/{cid}/files/{event}")
def attachment(cid: Ident, event: Ident, staff: bool = False, user=Depends(current_user)):
    db, actor = portal_state.USER_DB, user["id"]
    with checked(db, actor, staff, cid, "download:" + str(event)), db._conn() as c:
        c.execute("BEGIN IMMEDIATE")
        r, _ = cases.visible(c, cid, actor, staff)
        file = cases.read_file(c, r, event, actor, staff)
        return download(file["name"], file["content"])


@router.get("/service/cases/{cid}/invoice")
def invoice(cid: Ident, red: bool = False, staff: bool = False, user=Depends(current_user)):
    db, actor = portal_state.USER_DB, user["id"]
    with checked(db, actor, staff, cid, "invoice"), db._conn() as c:
        c.execute("BEGIN IMMEDIATE")
        r, _ = cases.visible(c, cid, actor, staff)
        doc = after_sales.document(c, r, red)
        cases.audit(c, cid, actor, staff, "red_document" if red else "document")
        return download(*doc)


def submit(actor, req, staff):
    db = portal_state.USER_DB
    digest = hashlib.sha256((str(staff) + req.model_dump_json()).encode()).hexdigest()
    with checked(db, actor, staff), db._conn() as c:
        c.execute("BEGIN IMMEDIATE")
        if staff:
            cases.require(cases.caps(c, actor), "desk", "care", "amounts", "prepare_case")
            cases.check(
                req.kind in ("chargeback", "complaint", "difference", "invoice"), "仅客户本人可提交原始诉求"
            )
            cases.check(req.uid != actor, "不能经办本人申请")
        else:
            cases.check(not req.uid and req.kind in cases.PERSONAL, "请使用个人申请入口")
        old = c.execute(
            "SELECT * FROM service_submissions WHERE actor=? AND submission=?", (actor, req.submission)
        ).fetchone()
        if old:
            cases.check(old["digest"] == digest, "此提交编号已用于其他内容")
            ids = json.loads(old["ids"])
        else:
            if req.kind == "invoice":
                cases.check(not req.file, "票据不接受附件")
                ids = after_sales.invoices(c, actor, req.uid if staff else actor, req, staff)
            elif staff:
                ids = [after_sales.register(c, actor, req)]
            else:
                ids = [cases.open_personal(c, actor, req)]
            c.execute(
                "INSERT INTO service_submissions VALUES(?,?,?,?)",
                (actor, req.submission, digest, json.dumps(ids)),
            )
        return {"id": ids[0], "ids": ids}


@router.post("/service/cases")
def personal_submit(req: Submission, user=Depends(current_user)):
    return submit(user["id"], req, False)


@router.post("/ops/desk/cases")
def staff_submit(req: Submission, user=Depends(current_user)):
    return submit(user["id"], req, True)


def change(cid, actor, req, staff):
    db = portal_state.USER_DB
    entries = []
    with checked(db, actor, staff, cid, req.action):
        if staff and req.action in ("query", "execute"):
            cases.check(not req.file, "执行时不可上传附件")
            return after_sales.execute(db, cid, actor, req)
        with db._conn() as c:
            c.execute("BEGIN IMMEDIATE")
            r, perms = cases.visible(c, cid, actor, staff)
            cases.check(not staff or req.revision == r["revision"], "案件有变更，请刷新后核对")
            cases.check(
                req.action in desk.actions(c, r, perms, actor, staff), "请核对权限、处理人和当前案件状态"
            )
            if req.action == "reissue":
                cases.check(not req.file, "票据不接受附件")
                cid = after_sales.reissue(c, r, actor, req, staff)
            elif staff:
                entries = after_sales.action(db, c, r, actor, perms, req)
                if req.action in ("reply", "ask", "resolve"):
                    event_id = c.execute(
                        "SELECT MAX(id) FROM case_events WHERE case_id=? AND private=0 AND staff=1", (cid,)
                    ).fetchone()[0]
            else:
                cases.customer_action(c, r, actor, req)
    for entry in entries:
        wallet.publish_balance_change(entry)
    if staff and req.action in ("reply", "ask", "resolve"):
        cases.notify_reply(db, cid, r["user_id"], event_id)
    return {"id": cid}


@router.post("/service/cases/{cid}/actions")
def personal_action(cid: Ident, req: Action, user=Depends(current_user)):
    return change(cid, user["id"], req, False)


@router.post("/ops/desk/cases/{cid}/actions")
def handle_case(cid: Ident, req: Action, user=Depends(current_user)):
    return change(cid, user["id"], req, True)
