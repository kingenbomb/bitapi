"""员工工作台与个人安全中心，复用门户会话。"""
import asyncio
import csv
import hashlib
import io
import sqlite3
from ipaddress import IPv4Address, IPv6Address
import json
import time
from typing import Literal

from fastapi import Depends, HTTPException, Query, Request
from pydantic import BaseModel, ConfigDict, Field

import config
from core import account_runtime, adapter, auth, incidents, mailer, model_status, pool_state, portal_state, workforce
from routers.portal_shared import _usage_filters, current_user, require_admin, router


def _db():
    return portal_state.USER_DB


def need(capability):
    def check(user=Depends(current_user)):
        if capability not in workforce.permissions(_db(), user):
            raise HTTPException(403, "当前岗位无此权限")
        return user
    return check


class Form(BaseModel):
    model_config = ConfigDict(extra="forbid", str_strip_whitespace=True)


@router.get("/me/security")
def security(request: Request, since: int = 0, before: int = None, user=Depends(current_user)):
    uid, now = user["id"], int(time.time())
    token = request.headers.get("authorization", "").removeprefix("Bearer ").strip()
    sid = (auth.decode_session_token(token) or {}).get("sid")
    with _db()._conn() as c:
        sessions = [dict(r, current=r["sid"] == sid) for r in c.execute("""SELECT sid,device,issued_at,expires_at
            FROM personal_sessions WHERE user_id=? AND revoked_at IS NULL AND expires_at>? AND issued_at>=?
            ORDER BY issued_at DESC""", (uid, now, user.get("password_changed_at") or 0))]
        events = [dict(r) for r in c.execute("""SELECT id,actor_id,action,item,at FROM personal_events
            WHERE user_id=? AND at>=? AND (? IS NULL OR id<?) ORDER BY id DESC LIMIT 51""", (uid, since, before, before))]
        terms = [dict(r) for r in c.execute("""SELECT t.id,t.title,t.content,t.language,a.accepted_at
            FROM terms_consent a JOIN portal_terms t ON a.terms_id=t.id WHERE a.user_id=?
            ORDER BY a.accepted_at DESC""", (uid,))]
        opt = c.execute("SELECT login_email FROM user_preferences WHERE user_id=?", (uid,)).fetchone()
    return {"sessions": sessions, "legacy": not sid, "events": events[:50], "more": len(events) > 50,
            "terms": terms, "login_email": bool(opt and opt[0]),
            "can_email": bool(user.get("email_verified_at") and mailer.configured())}


@router.delete("/me/sessions/{sid}")
def revoke_session(sid: str, user=Depends(current_user)):
    with _db()._conn() as c:
        if not c.execute("""UPDATE personal_sessions SET revoked_at=?
                WHERE sid=? AND user_id=? AND revoked_at IS NULL""", (int(time.time()), sid, user["id"])).rowcount:
            raise HTTPException(404, "会话不存在或已退出")
        workforce.event(c, user["id"], "退出设备")
    return {"ok": True}


class EmailPreference(Form):
    enabled: bool


@router.put("/me/login-email")
def login_notice(req: EmailPreference, user=Depends(current_user)):
    if req.enabled and not (user.get("email_verified_at") and mailer.configured()):
        raise HTTPException(400, "需要已验证邮箱和已配置的邮件服务")
    with _db()._conn() as c:
        c.execute("""INSERT INTO user_preferences VALUES (?,?) ON CONFLICT(user_id)
                  DO UPDATE SET login_email=excluded.login_email""", (user["id"], req.enabled))
        workforce.event(c, user["id"], "开启登录邮件" if req.enabled else "关闭登录邮件")
    return {"ok": True}


@router.get("/terms")
def public_terms():
    with _db()._conn() as c:
        rows = c.execute("""SELECT id,title,content,language,active,created_at FROM portal_terms
            ORDER BY id DESC""")
        return {"versions": [dict(r) for r in rows]}


class Terms(Form):
    previous: int = Field(ge=0)
    title: str = Field(default="", max_length=100)
    content: str = Field(default="", max_length=30000)
    language: str = Field(default="zh-CN", min_length=2, max_length=16)
    active: bool


@router.post("/ops/terms")
def publish_terms(req: Terms, user=Depends(require_admin)):
    if req.active and (not req.title or not req.content):
        raise HTTPException(400, "请填写协议标题和正文")
    with _db()._conn() as c:
        c.execute("BEGIN IMMEDIATE")
        if (c.execute("SELECT max(id) FROM portal_terms WHERE active=1").fetchone()[0] or 0) != req.previous:
            raise HTTPException(409, "协议已换版，请刷新")
        c.execute("UPDATE portal_terms SET active=0 WHERE active=1")
        if req.active:
            c.execute("""INSERT INTO portal_terms(title,content,language,active,actor_id,created_at)
                VALUES (?,?,?,1,?,?)""", (req.title, req.content, req.language, user["id"], int(time.time())))
    return {"ok": True}


@router.get("/ops/staff")
def staff_list(q: str = Query("", max_length=120), offset: int = Query(0, ge=0),
               team_only: bool = False, user=Depends(require_admin)):
    rows, total = _db().search_users(q=q, limit=30, offset=offset, team_only=team_only)
    with _db()._conn() as c:
        items = [{"id": u["id"], "email": u["email"], "status": u["status"], "role": u["role"],
                  **workforce.access(c, u["id"])} for u in rows]
    return {"items": items, "total": total, "templates": {k: sorted(v) for k, v in workforce.PROFILES.items()}}


class Assignment(Form):
    profiles: list[str]
    denied: list[str]
    revision: int = Field(ge=0)
    reason: str = Field(min_length=1, max_length=240)


@router.put("/ops/staff/{uid}")
def assign_staff(uid: int, req: Assignment, user=Depends(require_admin)):
    if set(req.profiles) - workforce.PROFILES.keys() or set(req.denied) - workforce.CAPABILITIES:
        raise HTTPException(400, "无效岗位或权限")
    with _db()._conn() as c:
        c.execute("BEGIN IMMEDIATE")
        row = c.execute("SELECT role,status FROM users WHERE id=?", (uid,)).fetchone()
        if not row or row["role"] == "admin" or (req.profiles and row["status"] != "active"):
            raise HTTPException(400, "只可向启用的普通账号分配岗位，停用账号可撤权")
        previous = workforce.access(c, uid)
        if req.revision != previous["revision"]:
            raise HTTPException(409, "授权版本已变化，请刷新")
        profiles, denied = sorted(set(req.profiles)), sorted(set(req.denied))
        c.execute("""INSERT INTO staff_access VALUES(?,?,?,?,?,?) ON CONFLICT(user_id) DO UPDATE SET
            profiles=excluded.profiles,denied=excluded.denied,revision=excluded.revision,
            actor_id=excluded.actor_id,changed_at=excluded.changed_at""",
            (uid, json.dumps(profiles), json.dumps(denied), req.revision + 1, user["id"], int(time.time())))
        workforce.event(c, uid, "变更员工岗位" if profiles else "撤销员工岗位", "、".join(profiles), user["id"])
    return {"ok": True}


@router.get("/ops/customers")
def customer_list(q: str = Query("", max_length=120), offset: int = Query(0, ge=0),
                  user=Depends(need("customers"))):
    rows, total = _db().search_users(q=q, limit=30, offset=offset)
    items = []
    with _db()._conn() as c:
        for u in rows:
            uid = u["id"]
            keys = [dict(row) for row in c.execute("""SELECT id,status,expires_at,created_at,
                quota>0 AS has_quota, allowed_models IS NOT NULL AND allowed_models!='[]' AS restrict_models,
                allowed_ips IS NOT NULL AND allowed_ips!='[]' AS restrict_ips FROM api_keys
                WHERE user_id=? ORDER BY id DESC""", (uid,))]
            signup = c.execute("SELECT * FROM signup_defaults WHERE user_id=?", (uid,)).fetchone()
            items.append({"id": uid, "email": u["email"][:2] + "***@" + u["email"].split("@")[-1],
                          "concurrency": (_db().effective_group(u) or {}).get("concurrency_limit"),
                          "group_id": _db().effective_group_id(u), "status": u["status"], "keys": keys,
                          "signup_group": signup["group_id"] if signup else None,
                          "signup_limits": json.loads(signup["limits"]) if signup and signup["limits"] else None,
                          "eligible": u["role"] != "admin" and not workforce.access(c, uid)["profiles"] and uid != user["id"],
                          "version": workforce.target_version(c, uid, user["id"])})
    return {"items": items, "total": total}


class StaffRequest(Form):
    target_id: int = Field(gt=0)
    action: Literal["freeze", "restore", "issue_key"]
    version: str
    note: str = Field(min_length=1, max_length=300)


def _check_target(c, uid, actor, action, version):
    if uid == actor or workforce.target_version(c, uid, actor) != version:
        raise HTTPException(409, "申请人权限或目标已变化，请重新查看")
    row = c.execute("SELECT role,status FROM users WHERE id=?", (uid,)).fetchone()
    if not row or row["role"] != "user" or workforce.access(c, uid)["profiles"]:
        raise HTTPException(403, "不能通过客服流程操作员工账号")
    if row["status"] != ("disabled" if action == "restore" else "active"):
        raise HTTPException(409, "账号状态与申请动作不匹配")
    if action == "issue_key" and c.execute("SELECT 1 FROM api_keys WHERE user_id=?", (uid,)).fetchone():
        raise HTTPException(409, "仅支持首次签发，已有密钥请由持有人自行管理")


@router.post("/ops/requests")
def new_request(req: StaffRequest, user=Depends(need("requests"))):
    if "customers" not in workforce.permissions(_db(), user):
        raise HTTPException(403, "无客户访问权限")
    with _db()._conn() as c:
        c.execute("BEGIN IMMEDIATE")
        _check_target(c, req.target_id, user["id"], req.action, req.version)
        if c.execute("""SELECT 1 FROM staff_requests WHERE target_id=? AND state='pending'
                     AND version=? AND action=? AND actor_id=?""",
                     (req.target_id, req.version, req.action, user["id"])).fetchone():
            raise HTTPException(409, "此申请已提交")
        ident = c.execute("""INSERT INTO staff_requests(actor_id,target_id,action,note,version,created_at)
            VALUES(?,?,?,?,?,?)""", (user["id"], req.target_id, req.action, req.note, req.version, int(time.time()))).lastrowid
    return {"id": ident}


@router.get("/ops/requests")
def request_list(offset: int = Query(0, ge=0), user=Depends(need("requests"))):
    review = user["role"] == "admin"
    with _db()._conn() as c:
        filt = "" if review else " WHERE actor_id=?"
        args = [] if review else [user["id"]]
        total = c.execute("SELECT count(*) FROM staff_requests" + filt, args).fetchone()[0]
        rows = c.execute("SELECT * FROM staff_requests" + filt + " ORDER BY state='pending' DESC,id DESC LIMIT 30 OFFSET ?",
                         (*args, offset))
        return {"items": [dict(r) for r in rows], "total": total, "review": review, "me": user["id"]}


class Decision(Form):
    approve: bool
    note: str = Field(min_length=1, max_length=300)


@router.post("/ops/requests/{ident}/decision")
def review_request(ident: int, req: Decision, user=Depends(require_admin)):
    db, now = _db(), int(time.time())
    with db._conn() as c:
        c.execute("BEGIN IMMEDIATE")
        row = c.execute("SELECT * FROM staff_requests WHERE id=?", (ident,)).fetchone()
        if not row or row["state"] != "pending":
            raise HTTPException(409, "申请已处理或不存在")
        uid, actor, action = row["target_id"], row["actor_id"], row["action"]
        if actor == user["id"]:
            raise HTTPException(403, "须由另一名管理员复核")
        if req.approve:
            initiator = c.execute("SELECT status,role FROM users WHERE id=?", (actor,)).fetchone()
            if (not initiator or initiator["status"] != "active" or
                    (initiator["role"] != "admin" and not {"customers", "requests"} <= set(workforce.access(c, actor)["capabilities"]))):
                raise HTTPException(409, "申请人已失去权限")
            _check_target(c, uid, actor, action, row["version"])
            if action == "issue_key":
                c.execute("""INSERT INTO api_keys(user_id,key,name,status,expires_at,created_at)
                          VALUES (?,?,?,'active',0,?)""", (uid, auth.generate_api_key(), "首次签发", now))
            else:
                c.execute("UPDATE users SET status=? WHERE id=?", ("disabled" if action == "freeze" else "active", uid))
                if action == "freeze":
                    c.execute("UPDATE personal_sessions SET revoked_at=? WHERE user_id=? AND revoked_at IS NULL", (now, uid))
            workforce.event(c, uid, {"freeze": "冻结账号", "restore": "恢复账号", "issue_key": "首次签发密钥"}[action],
                            f"申请 #{ident}", user["id"])
        c.execute("UPDATE staff_requests SET state=?,reviewer=?,reviewed_at=?,result_note=? WHERE id=?",
                  ("approved" if req.approve else "rejected", user["id"], now, req.note, ident))
    if req.approve:
        portal_state.BILLING.invalidate()
    return {"ok": True}


@router.get("/ops/services")
def service_overview(user=Depends(need("services"))):
    db = _db()
    now = int(time.time())
    stored = {(r["channel"], r["model"]): r for r in db.latest_model_status()}
    pools = pool_state.DB.stats()
    busy = account_runtime.busy_ids()
    with pool_state.DB._conn() as c:
        for row in c.execute("SELECT id,channel FROM accounts"):
            stats = pools.setdefault(row["channel"], {})
            stats["inflight"] = stats.get("inflight", 0) + busy.get(row["id"], 0)
    items = []
    for channel, ad in sorted(adapter.enabled_adapters().items()):
        monitored = set() if getattr(ad, "kind", "") == "generation" else set(model_status.monitored_models(ad))
        for model in sorted(monitored | set(ad.models)):
            if not adapter.route_enabled(channel, model):
                continue
            row = stored.get((channel, model), {}) if model in monitored else {}
            at = row.get("checked_at")
            state = incidents.signal(row.get("ok"), row.get("latency_ms"), row.get("ttft_ms"))
            if at and now - at > incidents.freshness():
                state = "stale"
            pool = pools.get(channel, {})
            items.append({"channel": channel, "model": model, "monitored": model in monitored,
                          "state": state, "checked_at": at, "latency_ms": row.get("latency_ms"),
                          "ttft_ms": row.get("ttft_ms"), "accounts": pool.get("total", 0),
                          "inflight": pool.get("inflight", 0), "limit": getattr(ad, "key_concurrency", 0),
                          "active": (pool.get("by_status") or {}).get("active", 0)})
    totals = db.usage_totals(since=now-86400)
    result = {"items": items, "running": model_status.is_running(), "interval": config.MODEL_STATUS_INTERVAL,
              "max_bytes": config.MAX_REQUEST_BYTES, "timeout": config.SEND_TIMEOUT,
              "slow_ms": config.MODEL_STATUS_SLOW_MS,
              "summary": {k: totals[k] for k in ("requests", "tokens", "avg_ms", "frt_ms", "failed")}}
    if "incidents" in workforce.permissions(db, user):
        with db._conn() as c:
            result["open"] = c.execute("SELECT count(*) FROM service_incidents WHERE closed_at IS NULL").fetchone()[0]
    return result


@router.post("/ops/probe")
async def start_probes(user=Depends(need("probe"))):
    if "services" not in workforce.permissions(_db(), user):
        raise HTTPException(403, "缺少服务查看权限")
    from core import site_release
    site_release.gate(_db(),"probes")
    if model_status.is_running():
        raise HTTPException(409, "巡检正在进行")
    asyncio.create_task(model_status.run_checked(_db(), pool_state.POOL, pool_state.DB, adapter.enabled_adapters))
    return {"started": True}


@router.get("/ops/traces")
def trace_list(request_id: str = None, channel: str = None, model: str = None, user_id: int = None,
               end_reason: str = None, slow: bool = False, since: int = 0, until: int = None,
               offset: int = Query(0, ge=0), user=Depends(need("traces"))):
    db = _db()
    f = _usage_filters(model, channel, since, until, end_reason, request_id=request_id)
    if slow:
        f["slow_ms"] = config.MODEL_STATUS_SLOW_MS
    if user_id is not None:
        f["user_id"] = user_id
    rows, total = db.query_usage(limit=30, offset=offset, **f)
    raw = db.usage_totals(**f)
    permissions = workforce.permissions(db, user)
    summary = {k: raw[k] for k in ("requests", "tokens", "avg_ms", "frt_ms", "failed")}
    if "amounts" in permissions:
        summary["amount"] = raw["actual_cost"]
    items = []
    for r in rows:
        snap = r.get("pricing_snapshot")
        snap = snap if isinstance(snap, dict) else {}
        item = {k: r.get(k) for k in ("id", "model", "channel", "input_tokens", "output_tokens",
                "duration_ms", "created_at", "user_id", "token_source")}
        item.update({k: snap.get(k) for k in ("request_id", "frt_ms", "end_reason", "cache_read_tokens",
                                           "cache_write_tokens", "project_id")})
        if "services" in permissions:
            item["account_id"] = r.get("upstream_account_id")
            item["attempts"] = snap.get("attempts")
        if "amounts" in permissions:
            item.update(amount=r.get("actual_cost"), debit=r.get("ledger_amount"), policy=snap.get("policy"))
        items.append(item)
    return {"items": items, "total": total, "summary": summary, "slow_ms": config.MODEL_STATUS_SLOW_MS}


@router.get("/ops/finance")
def finance_overview(since: int = 0, until: int = None, offset: int = Query(0, ge=0),
                     user=Depends(need("finance"))):
    db = _db()
    if "amounts" not in workforce.permissions(db, user):
        raise HTTPException(403, "缺少金额查看权限")
    with db._conn() as c:
        c.execute("BEGIN")
        sql = " FROM orders WHERE created_at>=? AND (? IS NULL OR created_at<?)"
        args = (since, until, until)
        total = c.execute("SELECT COUNT(*)" + sql, args).fetchone()[0]
        rows = c.execute("SELECT id,user_id,provider,amount,pay_amount,pay_amount_cny,pay_amount_mao,created_at,"
                         "out_trade_no,payment_trade_no,paid_at,completed_at,expires_at,"
                         "CASE WHEN status='pending' AND expires_at>0 AND expires_at<=? THEN 'expired' "
                         "ELSE status END status,"
                         "COALESCE((SELECT kind FROM checkout_quotes WHERE order_id=orders.id),'recharge') kind" +
                         sql + " ORDER BY id DESC LIMIT 30 OFFSET ?", (int(time.time()), *args, offset))
        items = [dict(row) for row in rows]
    return {"items": items, "total": total, "completed": db.orders_completed(since, until)}


class PoolForm(Form):
    id: int | None = Field(None, gt=0, lt=2**63)
    name: str = Field("", max_length=100)
    urls: list[str] = Field(default_factory=list, max_length=200)
    enabled: bool = True
    expires_at: int | None = Field(None, gt=0, le=253402300799)
    region: str = Field("", max_length=50)
    exit_ip: IPv4Address | IPv6Address | None = None


@router.get("/admin/proxy-pool")
def pool_list(user=Depends(require_admin)):
    from core.proxy_pool import catalog
    return {"items": catalog(pool_state.DB)}


@router.post("/admin/proxy-pool")
def pool_save(req: PoolForm, user=Depends(require_admin)):
    from core.proxy_pool import save
    try:
        return {"ids": save(pool_state.DB, req)}
    except sqlite3.IntegrityError as exc:
        raise HTTPException(409, "地址已存在，请编辑已有代理") from exc
    except (LookupError, ValueError) as exc:
        raise HTTPException(400, str(exc)) from exc


class PoolBatch(Form):
    ids: list[int] = Field(min_length=1, max_length=500)
    action: Literal["enable", "disable", "remove"]


@router.post("/admin/proxy-pool/batch")
def pool_batch(req: PoolBatch, user=Depends(require_admin)):
    ids = sorted(set(req.ids))
    marks = ",".join("?" for _ in ids)
    with pool_state.DB._conn() as c:
        c.execute("BEGIN IMMEDIATE")
        if any(not 0 < i < 2**63 for i in ids) or c.execute(
                f"SELECT COUNT(*) FROM pool_proxies WHERE id IN ({marks})", ids).fetchone()[0] != len(ids):
            raise HTTPException(409, "代理已变化，请刷新后重试")
        if req.action == "remove":
            if c.execute(f"SELECT 1 FROM accounts WHERE proxy_id IN ({marks}) LIMIT 1", ids).fetchone():
                raise HTTPException(409, "存在已绑定账号，请先解除绑定")
            c.execute(f"DELETE FROM pool_proxy_info WHERE proxy_id IN ({marks})", ids)
            c.execute(f"DELETE FROM pool_proxies WHERE id IN ({marks})", ids)
        else:
            c.execute(f"UPDATE pool_proxies SET enabled=? WHERE id IN ({marks})", [req.action=="enable", *ids])
    return {"count": len(ids)}


@router.post("/admin/proxy-pool/{proxy_id}/check")
def pool_check(proxy_id: int, user=Depends(require_admin)):
    from core.proxy_pool import check
    proxy = pool_state.DB.get_pool_proxy(proxy_id)
    if not proxy:
        raise HTTPException(404, "代理不存在")
    return check(pool_state.DB, proxy)


@router.get("/ops/proxies")
def proxy_references(user=Depends(need("proxies"))):
    # 不加载代理地址、用户名、认证信息或账号原文。
    with pool_state.DB._conn() as c:
        items = [dict(r) for r in c.execute("SELECT id, enabled FROM pool_proxies ORDER BY id")]
        for row in items:
            row["references"] = [dict(a) for a in c.execute("""SELECT id,channel,status FROM accounts
                WHERE proxy_id=? ORDER BY id""", (row["id"],))]
    version = hashlib.sha256(json.dumps(items, sort_keys=True).encode()).hexdigest()
    return {"items": items, "version": version, "can_manage": user.get("role") == "admin"}


class ProxySelection(Form):
    ids: list[int] = Field(min_length=1)
    version: str


@router.post("/ops/proxies/export")
def export_references(req: ProxySelection, user=Depends(need("proxies"))):
    data = proxy_references(user)
    chosen = set(req.ids)
    if req.version != data["version"] or chosen - {r["id"] for r in data["items"]}:
        raise HTTPException(409, "代理或引用已变化，请刷新预览")
    result = io.StringIO()
    writer = csv.writer(result)
    writer.writerow(["代理编号", "启用", "渠道", "账号编号", "账号状态"])
    for r in data["items"]:
        if r["id"] in chosen:
            for ref in r["references"] or [{}]:
                writer.writerow([r["id"], r["enabled"], ref.get("channel"), ref.get("id"), ref.get("status")])
    return {"csv": result.getvalue()}


@router.get("/ops/audit")
def staff_audit(q: str = Query("", max_length=160), offset: int = Query(0, ge=0, lt=2**63),
                result: Literal["", "success", "failed", "pending"] = "",
                method: Literal["", "POST", "PATCH", "PUT", "DELETE"] = "",
                actor: str = Query("", max_length=160),
                email: str = Query("", max_length=254), event: str = Query("", max_length=120),
                ip: str = Query("", max_length=64), auth_type: str = Query("", max_length=32),
                since: int = Query(0, ge=0, lt=2**63), until: int = Query(0, ge=0, lt=2**63),
                user=Depends(require_admin)):
    from core.admin_audit import safe_action
    with _db()._conn() as c:
        c.execute("BEGIN")
        condition = " WHERE 1=1"
        params = []
        if q.strip():
            condition += """ AND (instr(CASE WHEN instr(action,'/api/admin/codes/')>0 THEN
                substr(action,1,instr(action,'/api/admin/codes/')+16) ELSE action END,?)
                OR instr(actor,?) OR CAST(id AS TEXT)=? OR instr(lower(actor_email),lower(?))
                OR instr(request_id,?) OR instr(event,?) OR instr(ip,?))"""
            params.extend([q.strip()] * 7)
        for col, value in (("actor_email", email), ("event", event), ("ip", ip), ("auth_type", auth_type)):
            if value.strip():
                condition += f" AND instr(lower({col}),lower(?))" if col in ("event","actor_email") else f" AND {col}=?"
                params.append(value.strip())
        if method:
            condition += " AND action LIKE ?"
            params.append(method + " %")
        if actor.strip():
            condition += " AND actor=?"
            params.append(actor.strip())
        if since:
            condition += " AND at>=?"
            params.append(since)
        if until:
            condition += " AND at<?"
            params.append(until)
        if result:
            condition += " AND " + {"success": "status BETWEEN 200 AND 399", "failed": "status>=400",
                                     "pending": "status=0"}[result]
        stats = dict(c.execute("""SELECT count(*) total,
            count(CASE WHEN status BETWEEN 200 AND 399 THEN 1 END) success,
            count(CASE WHEN status>=400 THEN 1 END) failed,
            count(CASE WHEN status=0 THEN 1 END) pending FROM admin_audit""" + condition, params).fetchone())
        rows = c.execute("""SELECT id,actor,action,status,at,changes,before_state,after_state,ip,
            actor_email,actor_role,event,auth_type,request_id,user_agent,duration_ms FROM admin_audit""" +
            condition + " ORDER BY id DESC LIMIT 30 OFFSET ?", (*params, offset))
        items = []
        for row in rows:
            changes = json.loads(row["changes"] or "{}") or {}
            item = {key: row[key] for key in ("id", "actor", "action", "status", "at", "actor_email",
                "actor_role", "event", "auth_type", "request_id", "user_agent", "duration_ms")}
            item["action"] = safe_action(item["action"])
            item["ip"] = row["ip"]
            item["fields"] = changes.get("fields", [])
            if "/api/admin/codes/" in row["action"]:
                before = json.loads(row["before_state"] or "null") or {}
                item["code_id"] = before.get("code_id")
            if "/api/admin/users/" in row["action"]:
                old = json.loads(row["before_state"] or "null") or {}
                new = json.loads(row["after_state"] or "null") or {}
                fields = ("role", "group_id", "status", "balance", "email_verified_at", "password_changed_at")
                item["account"] = [{"field": k, "before": old.get(k), "after": new.get(k)}
                                   for k in fields if old.get(k) != new.get(k)]
                if old.get("totp_secret") != new.get("totp_secret"):
                    item["account"].append({"field": "totp_enabled", "before": bool(old.get("totp_secret")),
                                            "after": bool(new.get("totp_secret"))})
            if "/api/ops/" in row["action"]:
                item["reason"] = changes.get("reason") or changes.get("note")
                if "/ops/staff/" in row["action"]:
                    item["before"] = json.loads(row["before_state"] or "null")
                    item["after"] = json.loads(row["after_state"] or "null")
            consumption = row["action"] == "PUT /api/admin/checkout/referrals/consumption"
            if "/api/admin/settings" in row["action"] or (consumption and row["status"] == 200):
                old = json.loads(row["before_state"] or "null") or {}
                new = json.loads(row["after_state"] or "null") or {}
                fields = (("consumption_enabled", "consumption_percent") if consumption else
                          ("registration_closed", "payment_enabled", "checkin_enabled", "signup_concurrency", "signup_rpm",
                           "require_invite", "default_group"))
                item["policy"] = [{"field": k, "before": old.get(k), "after": new.get(k)}
                                  for k in fields if old.get(k) != new.get(k)]
            items.append(item)
    return dict(stats, items=items)


@router.get("/ops/incidents")
def incident_list(view: Literal["active", "closed", "all"] = "active", model: str = None, channel: str = None,
                  offset: int = Query(0, ge=0), user=Depends(need("incidents"))):
    db = _db()
    permissions = workforce.permissions(db, user)
    with db._conn() as c:
        where = {"active": "closed_at IS NULL", "closed": "closed_at IS NOT NULL", "all": "1=1"}[view]
        args = []
        for col, val in (("model", model), ("channel", channel)):
            if val:
                where += " AND " + col + "=?"
                args.append(val)
        total = c.execute("SELECT count(*) FROM service_incidents WHERE " + where, args).fetchone()[0]
        items = [dict(r) for r in c.execute("SELECT * FROM service_incidents WHERE " + where +
                    " ORDER BY last_at DESC,id DESC LIMIT 30 OFFSET ?", (*args, offset))]
        for item in items:
            item["timeline"] = [dict(e) for e in c.execute("""SELECT * FROM incident_events
                WHERE incident_id=? ORDER BY id DESC""", (item["id"],))]
            if "publish" in permissions:
                item["preview"] = incidents.publication_state(c, item["model"])
        responders = []
        if "respond" in permissions:
            for r in c.execute("""SELECT id,role FROM users WHERE status='active' AND
                       (role='admin' OR id IN (SELECT user_id FROM staff_access))"""):
                if r["role"] == "admin" or {"respond", "incidents"} <= set(workforce.access(c, r["id"])["capabilities"]):
                    responders.append(r["id"])
    return {"items": items, "total": total, "responders": responders}


class IncidentAction(Form):
    revision: int = Field(ge=1)
    action: Literal["ack", "assign", "resolve", "note", "publish"]
    assignee: int | None = None
    note: str = Field(default="", max_length=500)
    expected: str | None = None


@router.post("/ops/incidents/{ident}")
def act_on_incident(ident: int, req: IncidentAction, user=Depends(need("incidents"))):
    db = _db()
    if ("publish" if req.action == "publish" else "respond") not in workforce.permissions(db, user):
        raise HTTPException(403, "无权执行此操作")
    with db._conn() as c:
        c.execute("BEGIN IMMEDIATE")
        row = c.execute("SELECT * FROM service_incidents WHERE id=?", (ident,)).fetchone()
        if not row or row["revision"] != req.revision:
            raise HTTPException(409, "事件已变化，请刷新后重试")
        if req.action == "assign":
            target = c.execute("SELECT role FROM users WHERE id=? AND status='active'", (req.assignee,)).fetchone()
            if not target or (target["role"] != "admin" and not {"incidents", "respond"} <=
                              set(workforce.access(c, req.assignee)["capabilities"])):
                raise HTTPException(400, "请选择在职处理人")
        try:
            incidents.transition(c, row, user["id"], req.action, req.note, req.assignee, req.expected)
        except ValueError as e:
            raise HTTPException(409, str(e)) from e
    return {"ok": True}


@router.post("/ops/alerts/{event_id}/retry")
def retry_alert(event_id: int, user=Depends(need("respond"))):
    from core.hooks import handlers
    db = _db()
    if "incidents" not in workforce.permissions(db, user):
        raise HTTPException(403, "无事件权限")
    for handler in handlers("incident.changed"):
        if handler.__module__ == "plugins.alert_webhook" and handler(db=db, event_id=event_id, retry=True, actor=user["id"]):
            return {"started": True}
    raise HTTPException(409, "告警未启用，或该通知已处理")


@router.get("/status")
def public_service_status():
    from core import site_release
    site_release.gate(_db(),"public_status")
    db = _db()
    group = portal_state.ensure_default_group()
    names = {name for ad in adapter.enabled_adapters().values() for name in adapter.listed_models(ad, group["id"])
             if portal_state.BILLING.check_model_allowed(group, name)
             and portal_state.PRICING.configured(name, group["id"])}
    return {"items": incidents.public_rows(db, names), "as_of": int(time.time())}


def _media_catalog(user):
    from core import model_catalog, site_release
    site_release.gate(_db(), "media")
    from core.gpt_web.runtime import MODEL as web_image
    group = _db().effective_group(user)
    gid = (group or {}).get("id")
    items = {}
    for ad in adapter.enabled_adapters().values():
        for name in adapter.listed_models(ad, gid):
            if not portal_state.BILLING.check_model_allowed(group, name):
                continue
            try:
                price = portal_state.PRICING.resolve_listed(name, gid)
            except ValueError:
                continue
            kind = adapter.media_kind(ad, name, price)
            if not kind:
                continue
            specs = set(items.get((kind, name), {}).get("video_specs", []))
            specs.update(getattr(ad, "video_specs", []))
            native = adapter.primary_channel(name) == "gpt"
            formats = (["png", "jpeg", "webp"] if kind == "image" and name != web_image and
                       (native or callable(getattr(ad, "images", None))) else [])
            items[(kind, name)] = {"kind": kind, "model": name, "title": model_catalog.metadata(name).get("title"),
                "group": (group or {}).get("name") or "默认分组", "formats": formats,
                "video_specs": sorted(specs), "policy": portal_state.BILLING.policy_of(group),
                "multiplier": (group or {}).get("rate_multiplier") or 1,
                "max_n": 1 if name == web_image or (native and kind=="image") or kind == "speech" else config.GEN_MAX_N,
                **{k: price.get(k) for k in ("billing_mode", "per_request_price", "input_price", "output_price", "price_rules")}}
    return items


@router.get("/media/models")
def media_models(user=Depends(current_user)):
    return {"items": list(_media_catalog(user).values())}


class MediaForm(Form):
    model: str = Field(min_length=1, max_length=255)
    kind: Literal["image", "video", "speech"]
    prompt: str = Field(min_length=1, max_length=12000)
    n: int = Field(default=1, ge=1, le=config.GEN_MAX_N)
    size: str | None = Field(default=None, pattern=r"^\d{2,5}x\d{2,5}$")
    voice: str = Field(default="alloy", min_length=1, max_length=80)
    output_format: Literal["png","jpeg","webp"] | None = None
    video_spec: str | None = None
    subscription_id: int | None = Field(None,gt=0,lt=2**63)


@router.post("/playground/media")
async def generate_media(req: MediaForm, request: Request, user=Depends(current_user)):
    import base64
    import server
    from starlette.concurrency import run_in_threadpool
    catalog = await run_in_threadpool(_media_catalog, user)
    item = catalog.get((req.kind, req.model))
    if not item or req.n > item["max_n"]:
        raise HTTPException(400, "当前模型不可用于此类型或数量，请重新选择")
    if req.output_format and req.output_format not in item["formats"]:
        raise HTTPException(400, "此模型不支持所选图片格式")
    request.state.portal_media_user = dict(user,_subscription_id=req.subscription_id,_media_kind=req.kind)
    body = {"model": req.model}
    if req.kind == "speech":
        body.update(input=req.prompt, voice=req.voice)
    else:
        body.update(prompt=req.prompt, n=req.n)
        if req.kind == "image" and req.size:
            body["size"] = req.size
        if req.output_format:
            body["output_format"] = req.output_format
        if req.kind == "video" and req.video_spec:
            if req.video_spec not in item["video_specs"]:
                raise HTTPException(400, "此视频模型不支持所选规格")
            size, seconds = req.video_spec.split("@")
            body.update(size=size, seconds=int(seconds))
    handler = {"speech": server._speech_response, "video": server._videos_response, "image": server._images_response}
    try:
        result = await handler[req.kind](body, request, None)
    except HTTPException as exc:
        if exc.status_code in (402, 403, 429):
            raise HTTPException(exc.status_code, {402: "余额或额度不足", 403: "无权调用此模型",
                                                    429: "已达请求或并发上限，请稍后再试"}[exc.status_code]) from exc
        raise HTTPException(exc.status_code, "生成未完成，请核对模型参数与调用记录，勿重复提交") from exc
    if req.kind == "speech":
        data = [{"mime": result.media_type, "b64_json": base64.b64encode(result.body).decode("ascii")}]
    else:
        data = [{k: r[k] for k in ("url", "b64_json") if isinstance(r.get(k), str)} for r in result["data"]]
    return {"request_id": getattr(request.state, "billing_request_id", None), "data": data}
