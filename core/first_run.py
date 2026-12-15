"""One-time administrator creation. Public registration never grants an admin role."""
import os
import secrets
import time

from pydantic import EmailStr, TypeAdapter, ValidationError

import config
from core import auth, preflight, workforce

DEFAULT_EMAIL = "admin@example.com"
_EMAIL = TypeAdapter(EmailStr)


def _option(key, default=""):
    return config.env(key, os.environ.get(key, default))


def pending(db):
    return not db.get_setting("setup_completed") and not db._conn().execute(
        "SELECT 1 FROM users LIMIT 1").fetchone()


def create_admin(db, group_id, email, password):
    """Return the generated password to the initiating operator only, after commit."""
    try:
        email = str(_EMAIL.validate_python(email.strip())).lower()
    except ValidationError:
        raise ValueError("管理员邮箱格式不正确") from None
    if password and (not 8 <= len(password) <= 128 or not password.strip()):
        raise ValueError("管理员密码须为 8 至 128 位，不能全为空格")
    generated = None if password else secrets.token_urlsafe(18)
    digest = auth.hash_password(password or generated)
    with db._conn() as c:
        c.execute("BEGIN IMMEDIATE")
        if not pending(db):
            return None
        uid = c.execute(
            "INSERT INTO users(email,password_hash,role,group_id,aff_code,created_at) "
            "VALUES(?,?,'admin',?,?,?)",
            (email, digest, group_id, auth.generate_aff_code(), int(time.time()))).lastrowid
        db.set_setting("setup_completed", True, transaction=c)
        workforce.event(c, uid, "初始化管理员")
    return {"email": email, "generated_password": generated}


def prepare(db):
    fresh = pending(db)
    preflight.prepare_secrets(fresh=fresh)
    if not fresh and db.get_setting("setup_completed") and preflight.default_secrets_in_use():
        raise RuntimeError("缺少初始化密钥，请恢复数据库对应的 .secrets.json 或原环境配置")
    ok, problems = preflight.check()
    if not ok:
        raise RuntimeError("拒绝启动:" + " ".join(problems))
    if defaults := preflight.default_secrets_in_use():
        print("[bitapi] 提醒: " + ", ".join(defaults) + " 仍是默认值，上线前必须改", flush=True)
    return fresh


def initialize(db, group_id):
    """Only called for an empty installation, before the first HTTP request."""
    auto = _option("AUTO_SETUP", "false").strip().lower()
    if auto in ("0", "false", "no", "off", ""):
        code = secrets.token_urlsafe(18)
        print("[bitapi] 打开 /setup 初始化管理员。setup code: " + code, flush=True)
        return code
    if auto not in ("1", "true", "yes", "on"):
        raise ValueError("AUTO_SETUP 应设置为 true 或 false")
    result = create_admin(db, group_id, _option("ADMIN_EMAIL") or DEFAULT_EMAIL,
                          _option("ADMIN_PASSWORD"))
    if result:
        print("[bitapi] admin email: " + result["email"], flush=True)
        if result["generated_password"]:
            print("[bitapi] admin password: " + result["generated_password"], flush=True)
    return None
