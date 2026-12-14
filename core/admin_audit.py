"""记录管理写操作的操作者、目标、结果和有限的业务字段，不存凭据。"""
import asyncio
import json
import math
import re
import time
import uuid

from starlette.requests import Request
import config
from core import auth, throttle
from core.security import secret_equal

_FIELDS = {"role", "group_id", "status", "email", "balance", "email_verified_at",
           "password_changed_at", "totp_secret"}
_INPUTS = {"channel", "identity", "name", "amount", "value", "count", "role", "group_id",
           "status", "action", "ids", "paused", "enabled", "notes", "user_id"}


def _actor(db, headers):
    token = (headers.get("x-bitapi-admin-key") or headers.get("authorization") or "").removeprefix("Bearer ").strip()
    if secret_equal(token, config.ADMIN_KEY):
        return "admin_key"
    if secret_equal(token, config.API_KEY):
        return "api_key"
    payload = auth.decode_session_token(token)
    from core import workforce
    if payload and workforce.valid_session(db, payload):
        user = db.get_user(int(payload.get("sub") or 0))
        if (user and (user.get("role") == "admin" or workforce.permissions(db, user)) and user.get("status") == "active"
                and int(payload.get("iat") or 0) >= int(user.get("password_changed_at") or 0)):
            return "user:" + str(user["id"])


def safe_action(action):
    # 历史的停用请求路径含完整码。查询时同样屏蔽，不改写原始审计。
    return re.sub(r"(/api/admin/codes/)[^? ]+", r"\1***", action)


def _event(method, path):
    parts = safe_action(path).strip("/").removeprefix("api/").split("/")
    resource = ".".join(p for p in parts[:4] if re.fullmatch("[a-z][a-z_-]*", p))
    verb = {"POST": "create", "PATCH": "update", "PUT": "update", "DELETE": "delete"}.get(method, method.lower())
    return resource + "." + verb


def _snapshot(db, path):
    target = re.fullmatch(r"/api/admin/checkout/referrals/(defaults|users/(\d{1,18}))", path)
    if target:
        from core.referrals import custom
        spec = custom(db._conn(), int(target[2] or 0))
        return {**spec, "code": bool(spec.get("code"))}
    if path == "/api/admin/checkout/referrals/consumption":
        from core.referrals import consumption_rule
        rule = consumption_rule(db._conn())
        return {"consumption_enabled": rule["enabled"], "consumption_percent": rule["percent"]}
    if path.startswith("/api/admin/codes/"):
        record = db.get_code(path.removeprefix("/api/admin/codes/").strip().upper())
        return {"code_id": record["id"]} if record else None
    if path == "/api/admin/settings" or path.startswith("/api/admin/settings/"):
        from core import verification
        snapshot = {key: db.get_setting(key) for key in ("registration_closed", "payment_enabled", "signup_concurrency", "signup_rpm", "require_invite", "default_group", "signup_bonus", "mail_enabled",
                    "backup_interval", "backup_keep")}
        from core import site_release
        snapshot["checkin_enabled"] = site_release.enabled(db._conn(), "checkin")
        cfg = verification.values(db._conn())
        snapshot.update({k: v for k, v in cfg.items() if isinstance(v, (bool, int)) or k == "sms_provider"})
        return snapshot
    match = re.fullmatch(r"/api/ops/staff/(\d+)", path)
    if match:
        from core import workforce
        with db._conn() as c:
            return workforce.access(c, int(match[1]))
    match = re.match(r"/api/admin/users/(\d+)(?:/|$)", path)
    if match:
        user = db.get_user(int(match[1])) or {}
        return {key: (bool(value) if key == "totp_secret" else value)
                for key, value in user.items() if key in _FIELDS}
    return None


class AdminAuditMiddleware:
    def __init__(self, app):
        self.app = app

    async def __call__(self, scope, receive, send):
        path = scope.get("path", "")
        if (scope["type"] != "http" or scope["method"] in {"GET", "HEAD", "OPTIONS"}
                or not path.startswith(("/api/admin/", "/api/ops/", "/admin/", "/mcp/"))):
            return await self.app(scope, receive, send)
        from core import portal_state
        db = portal_state.USER_DB
        start = time.monotonic()
        request = Request(scope)
        actor = await asyncio.to_thread(_actor, db, request.headers)
        if not actor:
            return await self.app(scope, receive, send)
        before = await asyncio.to_thread(_snapshot, db, path)
        target = {key: value for key, value in request.query_params.items() if key in _INPUTS}
        mode = ("cookie" if scope.get("bit_cookie_auth") else "bearer") if actor.startswith("user:") else actor
        ua = re.sub(r"(?i)(bearer\s+|sk-|key[=:])\S+", "[redacted]", request.headers.get("user-agent", "")[:300])
        audit_id = await asyncio.to_thread(db.start_admin_audit, actor,
            safe_action(scope["method"] + " " + path), target, before, throttle.client_ip(request),
            auth_type=mode, request_id=uuid.uuid4().hex, user_agent=ua, event=_event(scope["method"], path))
        captured, status = bytearray(), 500

        async def capture_receive():
            message = await receive()
            if len(captured) <= 16384:
                captured.extend(message.get("body", b"")[:16385 - len(captured)])
            return message

        async def capture_send(message):
            nonlocal status
            if message["type"] == "http.response.start":
                status = message["status"]
            await send(message)
        try:
            await self.app(scope, capture_receive, capture_send)
        finally:
            changes = {}
            if captured and len(captured) <= 16384:
                try:
                    body = json.loads(captured)
                    if isinstance(body, dict):
                        changes = {k: (str(v) if isinstance(v, float) and not math.isfinite(v) else v)
                                   for k, v in body.items() if k in _INPUTS and
                                   (isinstance(v, (str, int, float, bool)) or v is None)}
                        if path.startswith("/api/admin/plugins/magpie/"):
                            changes = {key: body[key][:220] for key in ("package", "version", "integrity")
                                       if isinstance(body.get(key), str)}
                        elif path.startswith("/api/ops/desk/"):
                            # 工单正文与附件仅按案件授权访问。通用审计只记操作及版本。
                            changes = {k: body[k] for k in ("action", "revision", "kind")
                                       if isinstance(body.get(k), (str, int))}
                        elif path.startswith("/api/ops/"):
                            for key in ("target_id", "assignee", "approve", "revision", "expected", "reason", "note"):
                                if isinstance(body.get(key), (str, int, bool)):
                                    changes[key] = body[key]
                        if isinstance(body.get("ids"), list):
                            changes["ids"] = [value for value in body["ids"]
                                              if isinstance(value, int) and not isinstance(value, bool)]
                        # 只记录敏感配置的字段名，绝不记录它们的值。
                        changes["fields"] = sorted(body)
                except (ValueError, UnicodeError):
                    pass
            after = await asyncio.to_thread(_snapshot, db, path)
            await asyncio.to_thread(db.finish_admin_audit, audit_id, status, changes, after,
                                    round((time.monotonic() - start) * 1000))
