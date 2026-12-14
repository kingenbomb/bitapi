"""独立的员工授权与个人会话。用户角色、分组与员工岗位各自判断。"""
import json
import secrets
import time

from core import auth


PROFILES = {
    "support": {"customers", "traces", "requests", "desk", "tickets"},
    "aftercare": {"desk", "care", "amounts", "prepare_case"},
    "examiner": {"desk", "care", "amounts", "review_case"},
    "settler": {"desk", "care", "amounts", "execute_case"},
    "operations": {"desk", "services", "traces", "incidents", "publish"},
    "finance": {"finance", "traces", "amounts", "desk"},
    "treasury": {"desk", "finance", "amounts", "funds", "fund_request"},
    "engineer": {"desk", "services", "traces", "incidents", "respond", "probe", "proxies"},
}
CAPABILITIES = set.union(*PROFILES.values())

SCHEMA = """
CREATE TABLE IF NOT EXISTS staff_access (
    user_id INTEGER PRIMARY KEY, profiles TEXT NOT NULL, denied TEXT NOT NULL,
    revision INTEGER NOT NULL, actor_id INTEGER NOT NULL, changed_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS staff_requests (
    id INTEGER PRIMARY KEY, actor_id INTEGER NOT NULL, target_id INTEGER NOT NULL,
    action TEXT NOT NULL, note TEXT NOT NULL, version TEXT NOT NULL, created_at INTEGER NOT NULL,
    state TEXT NOT NULL DEFAULT 'pending', reviewer INTEGER, reviewed_at INTEGER, result_note TEXT);
CREATE INDEX IF NOT EXISTS ix_staff_requests ON staff_requests(state, actor_id, id);
CREATE TABLE IF NOT EXISTS personal_sessions (
    sid TEXT PRIMARY KEY, user_id INTEGER NOT NULL, device TEXT NOT NULL, issued_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL, revoked_at INTEGER);
CREATE INDEX IF NOT EXISTS ix_personal_sessions ON personal_sessions(user_id, expires_at);
CREATE TABLE IF NOT EXISTS personal_events (
    id INTEGER PRIMARY KEY, user_id INTEGER NOT NULL, actor_id INTEGER NOT NULL,
    action TEXT NOT NULL, item TEXT NOT NULL, at INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS ix_personal_events ON personal_events(user_id, at, id);
CREATE TABLE IF NOT EXISTS portal_terms (
    id INTEGER PRIMARY KEY, title TEXT NOT NULL, content TEXT NOT NULL, language TEXT NOT NULL,
    active INTEGER NOT NULL, actor_id INTEGER NOT NULL, created_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS terms_consent (
    user_id INTEGER NOT NULL, terms_id INTEGER NOT NULL, accepted_at INTEGER NOT NULL,
    entry TEXT NOT NULL, group_id INTEGER, PRIMARY KEY(user_id,terms_id));
CREATE TABLE IF NOT EXISTS signup_defaults (
    user_id INTEGER PRIMARY KEY, group_id INTEGER, entry TEXT NOT NULL, registered_at INTEGER NOT NULL, limits TEXT);
CREATE TABLE IF NOT EXISTS user_preferences (
    user_id INTEGER PRIMARY KEY, login_email INTEGER NOT NULL DEFAULT 0);
"""


class ConsentRequired(ValueError):
    pass


def registration(c, uid, entry, group_id, accepted, now):
    # 使用建号事务的连接。协议换版时不能留下未同意的账号或消耗邀请码。
    terms = c.execute("SELECT id FROM portal_terms WHERE active=1").fetchone()
    if terms:
        if terms["id"] != accepted:
            raise ConsentRequired("请阅读并同意当前版本的注册协议")
        c.execute("INSERT INTO terms_consent VALUES(?,?,?,?,?)", (uid, accepted, now, entry, group_id))
    group = c.execute("""SELECT concurrency_limit,daily_limit,weekly_limit,monthly_limit,limit_unit
                         FROM groups WHERE id=?""", (group_id,)).fetchone()
    c.execute("INSERT INTO signup_defaults VALUES(?,?,?,?,?)",
              (uid, group_id, entry, now, json.dumps(dict(group)) if group else None))


def event(c, uid, action, item="", actor_id=None):
    c.execute("INSERT INTO personal_events(user_id,actor_id,action,item,at) VALUES(?,?,?,?,?)",
              (uid, actor_id or uid, action, str(item), int(time.time())))


def record(db, uid, action, item="", actor_id=None):
    with db._conn() as c:
        event(c, uid, action, item, actor_id)


def issue(db, request, uid, role="user", action="登录"):
    sid = secrets.token_hex(16)
    token = auth.issue_token(uid, role=role, sid=sid)
    payload = auth.decode_token(token)
    ua = request.headers.get("user-agent", "") if request else ""
    name = next((label for key, label in (("Edg/", "Edge"), ("Firefox/", "Firefox"),
        ("Chrome/", "Chrome"), ("Safari/", "Safari")) if key in ua), "客户端")
    now = payload["iat"]
    from ipaddress import ip_address, ip_network
    from core.throttle import client_ip
    network = None
    if request is not None:
        try:
            ip = ip_address(client_ip(request))
            network = str(ip_network((ip, 24 if ip.version == 4 else 48), strict=False))
        except ValueError:
            pass
    with db._conn() as c:
        c.execute("INSERT INTO personal_sessions(sid,user_id,device,issued_at,expires_at,login_network) VALUES(?,?,?,?,?,?)",
                  (sid, uid, name, now, payload["exp"], network))
        event(c, uid, action, name)
        opted = c.execute("""SELECT u.email FROM user_preferences p JOIN users u ON p.user_id=u.id
            WHERE p.user_id=? AND u.email_verified_at>0 AND p.login_email=1""", (uid,)).fetchone()
    if opted:
        from core import delivery, mailer
        if mailer.configured():
            try:
                delivery.deliver(db,"login",opted["email"])
            except mailer.MailError:
                pass  # mailer 已记录发送失败，不应使已完成的登录失效。
    return token


def valid_session(db, payload):
    # JWT 解码已校验过期时间，库中核对签发时的同一到期值和撤销状态。
    sid = payload.get("sid")
    if sid is None:
        return True  # 兼容升级前尚在有效期内的签名会话。
    with db._conn() as c:
        return c.execute("""SELECT 1 FROM personal_sessions WHERE sid=? AND user_id=?
            AND revoked_at IS NULL AND expires_at=?""", (sid, int(payload["sub"]), payload["exp"])).fetchone() is not None


def access(c, uid):
    row = c.execute("SELECT * FROM staff_access WHERE user_id=?", (uid,)).fetchone()
    profiles = json.loads(row["profiles"]) if row else []
    denied = json.loads(row["denied"]) if row else []
    permissions = set().union(*(PROFILES.get(p, set()) for p in profiles)) - set(denied)
    return {"profiles": profiles, "denied": denied, "capabilities": sorted(permissions),
            "revision": row["revision"] if row else 0}


def permissions(db, user):
    if user["role"] == "admin":
        return sorted(CAPABILITIES | {"staff", "review", "audit", "terms"})
    with db._conn() as c:
        return access(c, user["id"])["capabilities"]


def target_version(c, uid, actor_id):
    """仅绑定待复核的账号状态、密钥集合及发起人的授权版本。"""
    import hashlib
    row = c.execute("SELECT id,status,role,group_id FROM users WHERE id=?", (uid,)).fetchone()
    if not row:
        return None
    keys = c.execute("SELECT id,status,expires_at FROM api_keys WHERE user_id=? ORDER BY id", (uid,))
    actor = c.execute("SELECT role,status FROM users WHERE id=?", (actor_id,)).fetchone()
    last = c.execute("""SELECT max(id) FROM staff_requests WHERE target_id=? AND state='approved'""",
                     (uid,)).fetchone()[0]
    data = [tuple(row), tuple(actor) if actor else None, [tuple(k) for k in keys], last,
            access(c, actor_id)["revision"], access(c, uid)["revision"]]
    return hashlib.sha256(json.dumps(data).encode()).hexdigest()
