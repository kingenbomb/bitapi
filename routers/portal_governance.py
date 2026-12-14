"""站点发布、个人资料包和管理员专属的审计与通知。"""

from contextlib import contextmanager
import re
from urllib.parse import urlsplit
import time
from typing import Literal

from fastapi import BackgroundTasks, Depends, HTTPException, Query, Response
from pydantic import Field, EmailStr

from core import prompt_audit as guard
from core import delivery, mailer, portal_state, privacy, site_release as site, wallet
from routers.portal_shared import _ann_visible, current_user, require_admin, router
from routers.portal_ops import Form


def _db():
    return portal_state.USER_DB


@contextmanager
def checked():
    try:
        yield
    except wallet.Conflict as exc:
        raise HTTPException(409, str(exc)) from exc
    except mailer.MailError as exc:
        raise HTTPException(502, "发送失败，请核对发信设置") from exc


class Endpoint(Form):
    name: str = Field(min_length=1, max_length=40)
    url: str = Field(min_length=1, max_length=512)


class Endpoints(Form):
    api_endpoints: list[Endpoint] = Field(max_length=32)


@router.put("/admin/settings/endpoints")
def save_endpoints(req: Endpoints, user=Depends(require_admin)):
    """首项作为默认地址，不改变服务监听或上游路由。"""
    items = []
    for pos, entry in enumerate(req.api_endpoints, 1):
        try:
            url = urlsplit(entry.url)
            if (url.scheme not in {"https", "http"} or not url.hostname or url.username is not None
                    or url.port == 0 or not re.fullmatch(r"[a-zA-Z0-9.:_\[\]-]+", url.netloc)
                    or not re.fullmatch(r"[/a-zA-Z0-9._~-]*", url.path) or "?" in entry.url or "#" in entry.url
                    or ".." in url.path.split("/") or any(c.isspace() for c in entry.url)):
                raise ValueError
        except ValueError:
            raise HTTPException(400, f"第 {pos} 个端点需为 HTTP(S) 根地址，不能含凭据、查询参数或片段") from None
        base = url.scheme + "://" + url.netloc.lower() + url.path.rstrip("/")
        if base.endswith("/v1"):
            raise HTTPException(400, f"第 {pos} 个端点请去掉末尾 /v1，接入示例会自动补齐")
        if any(e["url"] == base or e["name"] == entry.name for e in items):
            raise HTTPException(400, f"第 {pos} 个端点的名称或地址重复")
        items.append({"name": entry.name, "url": base})
    _db().set_setting("api_endpoints", items)
    return {"api_endpoints": items}


@router.get("/site")
def public_site():
    with _db()._conn() as c:
        info = site.public(c)
    info["api_endpoints"] = _db().get_setting("api_endpoints", [])
    info["notices"] = []
    if info["features"]["home"] and info["features"]["announcements"]:
        info["notices"] = [
            {k: a.get(k) for k in ("title", "level", "body", "link", "starts_at", "ends_at", "priority")}
            for a in _ann_visible()
            if site.visible(a, None)
        ]
    return info


@router.get("/site/ranking")
def public_ranking(
    metric: Literal["input_tokens", "output_tokens", "requests", "total_tokens"] = "total_tokens",
    days: Literal["7", "30", "all"] = "7",
    page: int = Query(1, ge=1, le=1000000),
):
    db = _db()
    site.gate(db, "home")
    site.gate(db, "public_ranking")
    now = int(time.time())
    data = db.token_leaderboard(0, 0 if days == "all" else now - int(days) * 86400, now, page, 20, metric)
    rows = [
        dict(
            rank=r["rank"] if r[metric] else None,
            position=r["position"],
            **{k: r[k] for k in ("input_tokens", "output_tokens", "total_tokens", "requests")},
        )
        for r in data["rows"]
    ]
    return {"rows": rows, "total_users": data["total_users"], "page": page, "metric": metric}


class Site(Form):
    revision: int = Field(ge=0)
    name: str = Field(min_length=1, max_length=64, pattern=r"^[^\r\n]+$")
    intro: str = Field("", max_length=240)
    company: str = Field("", max_length=140)
    contact: str = Field("", max_length=180)
    mode: Literal["standard", "compact"] = "standard"
    features: dict[str, bool]


@router.get("/admin/site")
def site_state(user=Depends(require_admin)):
    with _db()._conn() as c:
        c.execute("BEGIN")
        return {
            "current": site.current(c),
            "groups": [dict(r) for r in c.execute("SELECT id,name FROM groups ORDER BY id")],
        }


@router.put("/admin/site")
def release_site(req: Site, user=Depends(require_admin)):
    with checked(), _db()._conn() as c:
        c.execute("BEGIN IMMEDIATE")
        return site.publish(c, user["id"], req.model_dump())


@router.get("/admin/site/notices")
def notice_history(id: str = "", user=Depends(require_admin)):
    with _db()._conn() as c:
        items = (
            site.history(c, "notice", id)
            if id
            else [
                dict(r)
                for r in c.execute("""SELECT object_id,id,action,at,actor,json_extract(snapshot,'$.title') AS title
                        FROM site_versions
                        WHERE domain='notice' ORDER BY id DESC""")
            ]
        )
    return {"items": items}


class Notifications(Form):
    revision: int = Field(ge=0)
    recipients: list[EmailStr] = Field(default_factory=list, max_length=12)
    subjects: dict[str, str]
    bodies: dict[str, str]
    reminders: dict[str, bool]


def mail_view(c, data, offset, kind):
    where = " WHERE kind=?" if kind else ""
    args = (kind,) if kind else ()
    rows = [
        dict(r)
        for r in c.execute(
            """SELECT id,kind,recipient,state,attempts,updated_at,target_id
        FROM delivery_log""" + where + " ORDER BY id DESC LIMIT 20 OFFSET ?",
            (*args, offset),
        )
    ]
    for row in rows:
        row["recipient"] = row["recipient"][:10]
        row["retry"] = row["state"] == "failed" and row["kind"] in ("alert", "ticket")
    return {
        "current": data,
        "configured": mailer.configured(),
        "history": rows,
        "names": delivery.LABELS,
        "total": c.execute("SELECT COUNT(*) FROM delivery_log" + where, args).fetchone()[0],
        "failed": c.execute("""SELECT count(*) FROM (SELECT state FROM delivery_log
            ORDER BY id DESC LIMIT 100) WHERE state='failed'""").fetchone()[0],
        "templates": delivery.TEMPLATES,
    }


class GuardNode(Form):
    id: str = Field(pattern=r"^[a-zA-Z0-9_-]{1,64}$")
    name: str = Field(min_length=1, max_length=80)
    enabled: bool
    base_url: str = Field(max_length=500)
    model: str = Field(min_length=1, max_length=120)
    api_key: str = Field("", max_length=4096)
    clear_key: bool = False
    timeout: int = Field(ge=250, le=60000)
    limit: int = Field(ge=128, le=131072)


class GuardSettings(Form):
    revision: int = Field(ge=0)
    enabled: bool
    blocking: bool
    latest: bool
    store_pass: bool
    all_groups: bool
    groups: list[int] = Field(max_length=500)
    scanners: dict[str, Literal["allow", "warn", "block"]]
    workers: int = Field(ge=1, le=16)
    capacity: int = Field(ge=1, le=10000)
    hours: int = Field(ge=1, le=168)
    nodes: list[GuardNode] = Field(max_length=12)


@router.get("/admin/site/prompt-audit")
def guard_state(user=Depends(require_admin)):
    db = _db()
    return dict(current=guard.view(guard.settings(db)), runtime=guard.runtime(db), scanners=guard.SCANNERS)


@router.put("/admin/site/prompt-audit")
def guard_save(req: GuardSettings, user=Depends(require_admin)):
    with checked():
        try:
            return guard.save(_db(), user["id"], req.model_dump())
        except wallet.Conflict:
            raise
        except ValueError as exc:
            raise HTTPException(422, str(exc)) from exc


@router.post("/admin/site/prompt-audit/probe")
def probe_node(req: GuardNode, user=Depends(require_admin)):
    db = _db()
    with checked():
        try:
            cur = guard.settings(db)
            n = guard.node_config(req.model_dump(), cur["nodes"])
            return guard.scan(db, [n], "Hello", cur["scanners"], probe=True)
        except ValueError as exc:
            raise HTTPException(422, str(exc)) from exc


class GuardFilter(Form):
    uid: int | None = Field(None, ge=1, lt=2**63)
    gid: int | None = Field(None, ge=1, lt=2**63)
    key_id: int | None = Field(None, ge=1, lt=2**63)
    endpoint: str | None = Field(None, max_length=256)
    q: str | None = Field(None, max_length=160)
    decision: Literal["pass","flag","critical"] | None = None
    risk: Literal["low","medium","high","critical"] | None = None
    start: int | None = Field(None, ge=0, lt=2**63)
    end: int | None = Field(None, ge=0, lt=2**63)


class GuardDelete(Form):
    filters: GuardFilter
    ids: list[int] = Field(max_length=20)
    preview_id: str | None = Field(None, min_length=20, max_length=100)


@router.get("/admin/site/prompt-audit/events")
def guard_events(filters: GuardFilter = Depends(), offset: int = Query(0, ge=0, lt=2**31), user=Depends(require_admin)):
    return guard.events(_db(), filters.model_dump(), offset)


@router.get("/admin/site/prompt-audit/events/{ident}")
def guard_detail(ident: int, response: Response, user=Depends(require_admin)):
    response.headers["Cache-Control"] = "no-store"
    with checked():
        return guard.detail(_db(), user, ident)


@router.post("/admin/site/prompt-audit/delete")
def guard_cleanup(req: GuardDelete, user=Depends(require_admin)):
    if any(ident < 1 or ident >= 2**63 for ident in req.ids):
        raise HTTPException(422, "事件 ID 无效")
    with checked():
        return guard.delete_events(_db(), user, req.filters.model_dump(), req.ids, req.preview_id)


@router.get("/admin/site/mail")
def mail_state(kind: str = "", offset: int = Query(0, ge=0, lt=2**31), user=Depends(require_admin)):
    with _db()._conn() as c:
        return mail_view(c, delivery.settings(c), offset, kind)


@router.put("/admin/site/mail")
def update_mail(req: Notifications, user=Depends(require_admin)):
    data = req.model_dump()
    try:
        delivery.validate(data)
    except ValueError as exc:
        raise HTTPException(400, str(exc)) from exc
    data["recipients"] = list(dict.fromkeys(str(a).lower() for a in req.recipients))
    with _db()._conn() as c:
        c.execute("BEGIN IMMEDIATE")
        if data["revision"] != delivery.settings(c)["revision"]:
            raise HTTPException(409, "通知设置已变化")
        data["revision"] += 1
        site.write(c, "notification_settings", data)
    return data


@router.post("/admin/site/mail/{ident}/retry")
def retry_delivery(ident: int, user=Depends(require_admin)):
    with checked():
        delivery.retry(_db(), ident)
    return {"ok": True}


@router.get("/data")
def data_status(user=Depends(current_user)):
    return privacy.summary(_db(), user)


class Choice(Form):
    zero: bool


@router.put("/data/retention")
def retention(req: Choice, user=Depends(current_user)):
    privacy.set_zero(_db(), user, req.zero)
    return {"zero": req.zero}


class Package(Form):
    notify: bool = False


def _build(db, uid, ident, notify):
    privacy.build(db, uid, ident)
    if notify:
        user = db.get_user(uid)
        if not user or user["status"] != "active" or not user.get("email_verified_at"):
            return
        with privacy.vault(db) as c:
            row = c.execute(
                "SELECT id FROM jobs WHERE id=? AND proof=? AND state='ready'", (ident, privacy.proof(user))
            ).fetchone()
        if row:
            try:
                delivery.deliver(db, "export", user["email"], ref="export:" + ident)
            except mailer.MailError:
                pass


def submit_job(background, user, kind, notify=False):
    if notify and not (user.get("email_verified_at") and mailer.configured()):
        raise HTTPException(409, "请先验证邮箱并确认已配置发信服务")
    with checked():
        db = _db()
        ident = privacy.enqueue(db, user, kind)
        background.add_task(_build, db, user["id"], ident, notify)
        return {"id": ident, "state": "queued"}


@router.post("/data/export")
def export_personal(req: Package, background: BackgroundTasks, user=Depends(current_user)):
    return submit_job(background, user, "personal", req.notify)


def package(user, ident, kind):
    with checked():
        body = privacy.download(_db(), user, ident, kind)
    return Response(
        body,
        media_type="application/zip",
        headers={
            "Content-Disposition": f'attachment; filename="bit-{kind}-{ident}.zip"',
            "Cache-Control": "private, no-store",
            "X-Content-Type-Options": "nosniff",
        },
    )


@router.get("/data/files/{ident}")
def personal_file(ident: str, user=Depends(current_user)):
    return package(user, ident, "personal")


class Scope(Form):
    packages: bool = False
    media: bool = False


class AuditScope(Form):
    through: int = Field(gt=0, lt=2**63)
    group_id: int | None = Field(None, gt=0, lt=2**63)
    reason: str = Field(min_length=1, max_length=240)


class Confirmation(Form):
    preview_id: str = Field(min_length=20, max_length=80)
    phrase: str = Field(max_length=20)


@router.post("/data/preview")
def personal_preview(req: Scope, user=Depends(current_user)):
    with checked():
        return privacy.preview(_db(), user, "clean", req.model_dump())


@router.post("/admin/site/inspection/preview")
def audit_preview(req: AuditScope, user=Depends(require_admin)):
    if req.through > time.time():
        raise HTTPException(400, "清理截止时间不能晚于当前时间")
    with checked():
        return privacy.preview(_db(), user, "purge", req.model_dump())


def start_cleanup(req, background, user, operation):
    with checked():
        db = _db()
        ident = privacy.confirm(db, user, operation, req.preview_id, req.phrase)
        background.add_task(privacy.cleanup, db, ident)
        return {"id": ident, "state": "cleaning"}


@router.post("/data/cleanup")
def personal_cleanup(req: Confirmation, background: BackgroundTasks, user=Depends(current_user)):
    return start_cleanup(req, background, user, "clean")


@router.post("/admin/site/inspection/cleanup")
def audit_cleanup(req: Confirmation, background: BackgroundTasks, user=Depends(require_admin)):
    return start_cleanup(req, background, user, "purge")


class Policy(Form):
    enabled: bool
    groups: list[int] = Field(max_length=100)
    detector: Literal["local/all", "local/contact", "local/credential"]
    hours: int = Field(ge=1, le=168)
    minutes: int = Field(0, ge=0, le=60)
    reason: str = Field(min_length=1, max_length=240)
    revision: int = Field(ge=0)


@router.put("/admin/site/inspection")
def change_policy(req: Policy, user=Depends(require_admin)):
    if req.enabled and not req.groups:
        raise HTTPException(400, "启用前请指定检测分组")
    data = req.model_dump(exclude={"minutes"})
    data["until"] = int(time.time()) + 60 * req.minutes if req.enabled and req.minutes else 0
    with _db()._conn() as c:
        c.execute("BEGIN IMMEDIATE")
        if req.enabled and site.setting(c, guard.KEY, guard.DEFAULT)["enabled"]:
            raise HTTPException(409, "正在使用节点审计，请先关闭后再切换")
        if set(req.groups) - {r[0] for r in c.execute("SELECT id FROM groups")}:
            raise HTTPException(400, "分组不存在")
        if site.setting(c, "inspection", privacy.DEFAULT_AUDIT)["revision"] != req.revision:
            raise HTTPException(409, "检测设置已被更新")
        data["revision"] += 1
        site.write(c, "inspection", data)
        site.record(c, "inspection", "policy", user["id"], data)
    return data


@router.get("/admin/site/inspection")
def inspection(
    q: str = Query("", max_length=160),
    group_id: int | None = Query(None, gt=0, lt=2**63),
    offset: int = Query(0, ge=0, lt=2**31),
    user=Depends(require_admin),
):
    db = _db()
    now = int(time.time())
    with db._conn() as c:
        policy = site.setting(c, "inspection", privacy.DEFAULT_AUDIT)
        history = site.history(c, "inspection", "policy")
    with privacy.vault(db, True) as c:
        where = " FROM inspection WHERE expires>? AND (? IS NULL OR group_id=?) AND (?='' OR rid=? OR instr(model,?) OR instr(flag,?))"
        args = (now, group_id, group_id, q, q, q, q)
        total = c.execute("SELECT COUNT(*)" + where, args).fetchone()[0]
        items = [
            dict(r)
            for r in c.execute("SELECT *" + where + " ORDER BY id DESC LIMIT 20 OFFSET ?", (*args, offset))
        ]
        privacy.log(c, privacy.identity(user), "inspect", "group=" + str(group_id))
    return {
        "current": policy,
        "items": items,
        "total": total,
        "history": history,
        "jobs": privacy.summary(db, user, True)["jobs"],
        "now": now,
    }
