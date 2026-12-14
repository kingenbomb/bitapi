"""Runtime registration policy, Turnstile challenges and one-time SMS proofs."""
import base64
import hashlib
import hmac
import re
import time
import urllib.parse
import urllib.request

from cryptography.fernet import Fernet, InvalidToken
from fastapi import HTTPException
from pydantic import BaseModel, Field, StrictBool

import config
from core import auth, public_http, site_release, sms, throttle

KEY = "verification_policy"
DEFAULTS = {
    "code_minutes": 15, "code_cooldown": 60, "code_attempts": 5,
    "turnstile_login": False, "turnstile_register": False,
    "turnstile_send_code": False, "turnstile_forgot": False,
    "turnstile_site_key": "", "turnstile_secret": "",
    "sms_enabled": False, "sms_provider": "aliyun", "sms_minutes": 5,
    "sms_access_id": "", "sms_secret": "", "sms_app_id": "", "sms_sign": "",
    "sms_template": "", "sms_url": "", "sms_include_minutes": False,
    "sms_text": "您的验证码是 {code}，{minutes} 分钟内有效。",
}
SECRETS = ("turnstile_secret", "sms_secret")
SCENES = ("login", "register", "send_code", "forgot")


class VerificationPatch(BaseModel):
    code_minutes: int | None = Field(None, strict=True, ge=1, le=60)
    code_cooldown: int | None = Field(None, strict=True, ge=30, le=600)
    code_attempts: int | None = Field(None, strict=True, ge=1, le=10)
    turnstile_login: StrictBool | None = None
    turnstile_register: StrictBool | None = None
    turnstile_send_code: StrictBool | None = None
    turnstile_forgot: StrictBool | None = None
    turnstile_site_key: str | None = Field(None, max_length=255)
    turnstile_secret: str | None = None
    sms_enabled: StrictBool | None = None
    sms_provider: str | None = None
    sms_minutes: int | None = Field(None, strict=True, ge=1, le=15)
    sms_access_id: str | None = Field(None, max_length=128)
    sms_secret: str | None = None
    sms_app_id: str | None = Field(None, max_length=128)
    sms_sign: str | None = Field(None, max_length=128)
    sms_template: str | None = Field(None, max_length=128)
    sms_url: str | None = Field(None, max_length=1024)
    sms_include_minutes: StrictBool | None = None
    sms_text: str | None = Field(None, max_length=500)


def _cipher(name):
    digest = hmac.digest(config.JWT_SECRET.encode(), ("verification:" + name).encode(), "sha256")
    return Fernet(base64.urlsafe_b64encode(digest))


def values(c):
    return DEFAULTS | site_release.setting(c, KEY, {})


def _plain(cfg):
    result = cfg.copy()
    for key in SECRETS:
        if result[key]:
            try:
                result[key] = _cipher(key).decrypt(result[key].encode()).decode()
            except InvalidToken:
                result[key] = ""
    return result


def admin_values(c):
    stored = site_release.setting(c, KEY, {})
    view = _plain(DEFAULTS | stored)
    for key in SECRETS:
        view[key + "_set"] = bool(view.pop(key))
    return view, {key: key in stored for key in DEFAULTS}


def merged(c, updates, reset=None):
    stored = site_release.setting(c, KEY, {})
    before = DEFAULTS | stored
    if reset:
        stored.pop(reset, None)
    for name, raw in updates.items():
        if name not in DEFAULTS:
            continue
        if raw is None:
            raise ValueError("验证设置不能为空")
        value = raw.strip() if isinstance(raw, str) else raw
        if isinstance(value, str) and (len(value) > 2048 or re.search(r"[\x00-\x1f]", value)):
            raise ValueError("验证配置含非法字符或过长")
        if name in SECRETS and value:
            value = _cipher(name).encrypt(value.encode()).decode()
        stored[name] = value
    cfg = DEFAULTS | stored
    # A provider change must never forward a previously saved credential to a different service.
    for key, identity in (("sms_secret", ("sms_provider", "sms_url", "sms_access_id")),
                          ("turnstile_secret", ("turnstile_site_key",))):
        if any(cfg[k] != before[k] for k in identity) and key not in updates:
            stored.pop(key, None)
    cfg = _plain(DEFAULTS | stored)
    if any(cfg["turnstile_" + name] for name in SCENES):
        if not cfg["turnstile_site_key"] or not cfg["turnstile_secret"]:
            raise ValueError("请先填写匹配的 Turnstile 站点密钥和私密密钥")
    sms.validate(cfg, required=cfg["sms_enabled"])
    return stored


def preview_sms(draft):
    cfg = _plain(DEFAULTS | draft)
    sms.build(cfg, "+8613800000000", "123456")
    return sms.PROVIDERS[cfg["sms_provider"]]


def enforce(c, request, scene, *, test=None):
    settings = values(c) if test is None else DEFAULTS | test
    if test is None and not settings["turnstile_" + scene]:
        return
    cfg = _plain(settings)
    if not cfg["turnstile_secret"] or not cfg["turnstile_site_key"]:
        raise HTTPException(503, "人机验证密钥不可用，请联系管理员重新配置")
    token = request.headers.get("x-bitapi-turnstile", "")
    if not token:
        raise HTTPException(403, {"code": "turnstile_required", "site_key": cfg["turnstile_site_key"],
                                  "action": scene, "message": "请完成人机验证"})
    if len(token) > 2048:
        raise HTTPException(403, "人机验证无效，请重新验证")
    payload = {"secret": cfg["turnstile_secret"], "response": token}
    try:
        check = public_http.post_json_response(urllib.request.Request(
            "https://challenges.cloudflare.com/turnstile/v0/siteverify",
            data=urllib.parse.urlencode(payload).encode()))
    except Exception:
        raise HTTPException(503, "人机验证服务暂不可用，请稍后重试") from None
    if (check.get("success") is not True or check.get("action") != scene
            or str(check.get("hostname", "")).lower() != request.url.hostname):
        raise HTTPException(403, "人机验证未通过或已过期，请重新验证")


def _digest(*parts):
    return hmac.digest(config.JWT_SECRET.encode(), "\0".join(("sms", *parts)).encode(), "sha256").hex()


def send_code(db, request, email, raw):
    try:
        phone = sms.phone_number(raw)
    except ValueError as exc:
        raise HTTPException(400, str(exc)) from None
    key = _digest(phone)
    now = int(time.time())
    code = auth.generate_email_code()
    proof = _digest(phone, email, code)
    with db._conn() as c:
        c.execute("BEGIN IMMEDIATE")
        cfg = _plain(values(c))
        if not cfg["sms_enabled"]:
            raise HTTPException(403, "未开启注册短信验证")
        cooldown, ttl = cfg["code_cooldown"], cfg["sms_minutes"] * 60
        row = c.execute("SELECT created_at FROM registration_sms WHERE phone_hash=?", (key,)).fetchone()
        if row and row[0] + cooldown > now:
            raise HTTPException(429, "请稍后再获取短信验证码",
                                headers={"Retry-After": str(row[0] + cooldown - now)})
        for limiter, target in ((throttle.SMS_IP, throttle.client_ip(request)), (throttle.SMS_PHONE, key)):
            if target and limiter.hit(target):
                raise HTTPException(429, "发送次数过多，请稍后再试",
                                    headers={"Retry-After": str(limiter.retry_after(target))})
        c.execute("DELETE FROM registration_sms WHERE expires_at<=? AND created_at<=?", (now, now - cooldown))
        c.execute("INSERT OR REPLACE INTO registration_sms(phone_hash, proof, created_at, expires_at) "
                  "VALUES (?,?,?,?)", (key, proof, now, now + ttl))
    try:
        sent = sms.send(cfg, phone, code)
    except Exception:
        sent = False
    with db._conn() as c:
        op = "UPDATE registration_sms SET sent=1" if sent else "DELETE FROM registration_sms"
        c.execute(op + " WHERE phone_hash=? AND proof=?", (key, proof))
    if not sent:
        raise HTTPException(502, "短信发送失败，请稍后重试或联系管理员")
    return {"ok": True, "sent": True, "retry_after": cooldown, "expires_in": ttl}


class InvalidProof(ValueError):
    """Only raised before the registration transaction has made any other changes."""


def consume_sms(c, email, raw, code, now):
    cfg = values(c)
    if not cfg["sms_enabled"]:
        return
    try:
        phone = sms.phone_number(raw)
    except ValueError:
        raise InvalidProof("请先填写手机号并获取短信验证码") from None
    key = _digest(phone)
    row = c.execute("SELECT * FROM registration_sms WHERE phone_hash=? AND sent=1", (key,)).fetchone()
    if not row or row["expires_at"] <= now or row["attempts"] >= cfg["code_attempts"]:
        raise InvalidProof("请重新获取短信验证码")
    if not hmac.compare_digest(row["proof"], _digest(phone, email, code or "")):
        c.execute("UPDATE registration_sms SET attempts=attempts+1 WHERE phone_hash=?", (key,))
        raise InvalidProof("短信验证码不正确")
    c.execute("DELETE FROM registration_sms WHERE phone_hash=?", (key,))
