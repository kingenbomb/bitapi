"""单 worker 临时数据与访问撤销。独立于可回滚的业务库和业务备份。"""

from contextlib import contextmanager
import hashlib
import hmac
import io
import json
import os
from pathlib import Path
import re
import secrets
import sqlite3
import time
import zipfile

from cryptography.hazmat.primitives.ciphers.aead import AESGCM
import config
from core import site_release
from core.wallet import Conflict

TTL = 86400
MAX_BYTES = 64 * 1024 * 1024
SCHEMA = """
CREATE TABLE IF NOT EXISTS choices(owner TEXT PRIMARY KEY,zero INTEGER NOT NULL,changed INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS media(name TEXT PRIMARY KEY,owner TEXT NOT NULL,expires INTEGER NOT NULL,
 size INTEGER NOT NULL,removed INTEGER);
CREATE INDEX IF NOT EXISTS media_owner ON media(owner,expires);
CREATE TABLE IF NOT EXISTS jobs(id TEXT PRIMARY KEY,owner TEXT NOT NULL,kind TEXT NOT NULL,state TEXT NOT NULL,
 created INTEGER NOT NULL,expires INTEGER NOT NULL,items TEXT NOT NULL,proof TEXT NOT NULL,
 size INTEGER DEFAULT 0,downloads INTEGER DEFAULT 0,payload BLOB);
CREATE INDEX IF NOT EXISTS jobs_owner ON jobs(owner,created);
CREATE TABLE IF NOT EXISTS approvals(token TEXT PRIMARY KEY,owner TEXT NOT NULL,expires INTEGER NOT NULL,
 operation TEXT NOT NULL,scope TEXT NOT NULL,targets TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS inspection(id INTEGER PRIMARY KEY AUTOINCREMENT,group_id INTEGER NOT NULL,
 model TEXT NOT NULL,rid TEXT NOT NULL,flag TEXT NOT NULL,at INTEGER NOT NULL,expires INTEGER NOT NULL,
 diagnostic TEXT);
CREATE INDEX IF NOT EXISTS inspection_group ON inspection(group_id,at);
CREATE TABLE IF NOT EXISTS audit_actions(id INTEGER PRIMARY KEY,owner TEXT NOT NULL,action TEXT NOT NULL,
 target TEXT NOT NULL,at INTEGER NOT NULL);
"""


def _path(db):
    return str(db.path) + ".privacy.sqlite3"


@contextmanager
def vault(db, write=False):
    c = sqlite3.connect(_path(db), timeout=8)
    c.row_factory = sqlite3.Row
    try:
        if c.execute("PRAGMA user_version").fetchone()[0] < 2:
            from core import prompt_audit
            c.executescript(SCHEMA + prompt_audit.SCHEMA + "PRAGMA user_version=2;")
        c.execute("PRAGMA secure_delete=ON")
        with c:
            c.execute("BEGIN IMMEDIATE" if write else "BEGIN")
            yield c
    finally:
        c.close()


def identity(user):
    # 业务备份回滚后，复用数字 ID 的新账号不能接管原账号的文件。
    return hashlib.sha256(f"{user['id']}|{user['created_at']}|{user['aff_code']}".encode()).hexdigest()


def proof(user):
    return hashlib.sha256(
        f"{identity(user)}|{user.get('password_changed_at')}|{user['email']}".encode()
    ).hexdigest()


def log(c, owner, action, target):
    c.execute(
        "INSERT INTO audit_actions(owner,action,target,at) VALUES(?,?,?,?)",
        (owner, action, target, int(time.time())),
    )


def zero(c, owner):
    return bool(c.execute("SELECT 1 FROM choices WHERE owner=? AND zero=1", (owner,)).fetchone())


def set_zero(db, user, value):
    owner = identity(user)
    with vault(db, True) as c:
        c.execute(
            """INSERT INTO choices VALUES(?,?,?) ON CONFLICT(owner) DO UPDATE SET
         zero=excluded.zero,changed=excluded.changed""",
            (owner, int(value), int(time.time())),
        )
        if value:
            c.execute("DELETE FROM guard_queue WHERE owner=?", (owner,))
        log(c, owner, "zero", str(value))


DEFAULT_AUDIT = {
    "enabled": False,
    "groups": [],
    "detector": "local/all",
    "hours": 24,
    "until": 0,
    "reason": "",
    "revision": 0,
}
RULES = {
    "credential": re.compile(
        r"(?i)(?:\bsk-[A-Za-z0-9_-]{12,}|-----BEGIN [A-Z ]*PRIVATE KEY-----|\bbearer\s+\S{12,})"
    ),
    "contact": re.compile(r"[\w.+-]{1,64}@[\w.-]{1,96}\.[A-Za-z]{2,20}\b|(?<!\d)1[3-9]\d{9}(?!\d)"),
}


def inspect_request(db, user, group, model, rid, body):
    """在内存中匹配本机规则。仅写命中类别与定位元数据，不记录输入、输出或片段。"""
    from core import account_runtime

    ctx = account_runtime.request_context()
    uid = user["id"]
    # 团队密钥只记调用元数据，不进入负责人的个人媒体或检测记录。
    if user.get("_team"):
        ctx["media_uid"] = -1
        return
    ctx["media_uid"] = uid
    policy = site_release.setting(db._conn(), "inspection", DEFAULT_AUDIT)
    gid = (group or {}).get("id")
    if not policy["enabled"] or gid not in policy["groups"] or not isinstance(body, dict):
        return
    owner = identity(db.get_user(uid))
    with vault(db) as c:
        if zero(c, owner):
            return
    values = [
        body.get(key) for key in ("messages", "input", "prompt", "instructions", "system") if key in body
    ]
    if not values:
        return
    text = json.dumps(values, ensure_ascii=False)
    flags = [
        k
        for k, rule in RULES.items()
        if policy["detector"] in ("local/all", "local/" + k) and rule.search(text)
    ]
    now = int(time.time())
    diagnostic = None
    if now < policy["until"]:
        diagnostic = f"输入字符数 {len(text)} · " + ("流式" if body.get("stream") else "非流式")
    if not flags and not diagnostic:
        return
    with vault(db, True) as c:
        if zero(c, owner) or policy != site_release.setting(db._conn(), "inspection", DEFAULT_AUDIT):
            return
        c.execute(
            """INSERT INTO inspection(group_id,model,rid,flag,at,expires,diagnostic)
         VALUES(?,?,?,?,?,?,?)""",
            (gid, model, rid, ",".join(flags) or "diagnostic", now, now + policy["hours"] * 3600, diagnostic),
        )


def cache_owner(db):
    from core import account_runtime

    uid = account_runtime.request_context().get("media_uid")
    if not uid:
        return None
    if uid < 0:
        return ""
    owner = identity(db.get_user(uid))
    with vault(db) as c:
        return "" if zero(c, owner) else owner


def managed_file(db, owner, raw, ext):
    """在同一次授权检查下写入短期文件和白名单。未登记的托管文件不可读。"""
    from core import media_cache

    with vault(db, True) as c:
        if zero(c, owner):
            return None
        name = "g7_" + secrets.token_urlsafe(20) + "." + ext
        path = Path(media_cache.resolve_dir()) / name
        path.parent.mkdir(parents=True, exist_ok=True)
        with path.open("xb") as f:
            f.write(raw)
        c.execute(
            "INSERT INTO media VALUES(?,?,?,?,NULL)",
            (name, owner, int(time.time()) + config.MEDIA_TTL, len(raw)),
        )
        return name


def media_visible(db, name):
    if not name.lower().startswith("g7_"):
        return True
    with vault(db) as c:
        return bool(
            c.execute(
                "SELECT 1 FROM media WHERE name=? AND removed IS NULL AND expires>?", (name, int(time.time()))
            ).fetchone()
        )


def _file(name):
    from core import media_cache

    if not re.fullmatch(r"g7_[A-Za-z0-9_-]{27}\.[a-z0-9]+", name):
        raise ValueError("invalid media reference")
    root = Path(media_cache.resolve_dir()).resolve()
    file = root / name
    if file.is_symlink() or file.resolve().parent != root:
        raise ValueError("invalid media location")
    return file


def _media(c, owner, now):
    return [
        dict(r)
        for r in c.execute(
            """SELECT name,size,expires FROM media WHERE owner=? AND
        removed IS NULL AND expires>? ORDER BY name""",
            (owner, now),
        )
    ]


def _active(c, owner, now):
    return [
        r[0]
        for r in c.execute(
            """SELECT id FROM jobs WHERE owner=? AND kind='personal'
        AND state IN ('queued','building','ready') AND expires>? ORDER BY id""",
            (owner, now),
        )
    ]


def summary(db, user, admin=False):
    now = int(time.time())
    owner = identity(user)
    with vault(db) as c:
        rows = c.execute(
            """SELECT id,kind,state,created,expires,items,size,downloads,proof FROM jobs
           WHERE owner=? AND (kind IN ('audit','purge'))=? ORDER BY created DESC,rowid DESC LIMIT 50""",
            (owner, admin),
        )
        jobs = []
        for r in rows:
            item = dict(r)
            authorized = item.pop("proof") == proof(user)
            if item["state"] in ("queued", "building", "ready") and item["kind"] in ("personal", "audit"):
                if item["expires"] <= now:
                    item["state"] = "expired"
                elif not authorized:
                    item["state"] = "revoked"
            item["items"] = json.loads(item["items"])
            jobs.append(item)
        media = _media(c, owner, now)
        return dict(
            zero=zero(c, owner),
            jobs=jobs,
            media_count=len(media),
            media_size=sum(o["size"] for o in media),
            packages=len(_active(c, owner, now)),
        )


def _targets(c, owner, operation, scope, now):
    if operation == "purge":
        sql = "SELECT id FROM inspection WHERE at<=? AND expires>?"
        args = [scope["through"], now]
        if scope.get("group_id"):
            sql += " AND group_id=?"
            args.append(scope["group_id"])
        return {"inspection": [r[0] for r in c.execute(sql + " ORDER BY id", args)]}
    result = {}
    if scope.get("media"):
        result["media"] = [r["name"] for r in _media(c, owner, now)]
    # 导出的 ZIP 可能包含所选媒体，必须一同失效。
    if scope.get("packages") or scope.get("media"):
        result["packages"] = _active(c, owner, now)
    return result


def preview(db, user, operation, scope):
    owner = identity(user)
    now = int(time.time())
    token = secrets.token_urlsafe(24)
    with vault(db, True) as c:
        targets = _targets(c, owner, operation, scope, now)
        counts = {k: len(v) for k, v in targets.items()}
        if not any(counts.values()):
            raise Conflict("选定范围内没有可清理的数据")
        c.execute(
            "INSERT INTO approvals VALUES(?,?,?,?,?,?)",
            (token, proof(user), now + 600, operation, json.dumps(scope), json.dumps(targets)),
        )
        log(c, owner, operation + "-preview", json.dumps(counts))
    return dict(preview_id=token, counts=counts, expires=now + 600, scope=scope)


def confirm(db, user, operation, token, phrase):
    if phrase != "确认清理":
        raise Conflict("请完整输入确认清理")
    owner = identity(user)
    now = int(time.time())
    ident = secrets.token_hex(12)
    with vault(db, True) as c:
        r = c.execute(
            "SELECT * FROM approvals WHERE owner=? AND token=? AND operation=? AND expires>?",
            (proof(user), token, operation, now),
        ).fetchone()
        if not r:
            raise Conflict("预览已失效，请重新核对范围")
        scope = json.loads(r["scope"])
        targets = _targets(c, owner, operation, scope, now)
        if targets != json.loads(r["targets"]):
            raise Conflict("范围已变化，请重新预览并确认")
        counts = {k: len(v) for k, v in targets.items()}
        c.execute("DELETE FROM approvals WHERE token=?", (token,))
        c.executemany(
            "UPDATE media SET removed=? WHERE owner=? AND name=?",
            [(now, owner, n) for n in targets.get("media", [])],
        )
        c.executemany(
            "UPDATE jobs SET state='revoked',payload=NULL WHERE id=? AND owner=?",
            [(n, owner) for n in targets.get("packages", [])],
        )
        c.executemany("DELETE FROM inspection WHERE id=?", [(i,) for i in targets.get("inspection", [])])
        c.execute(
            """INSERT INTO jobs(id,owner,kind,state,created,expires,items,proof,payload)
            VALUES(?,?,?,'cleaning',?,0,?,?,?)""",
            (
                ident,
                owner,
                operation,
                now,
                json.dumps(counts),
                proof(user),
                json.dumps(targets.get("media", [])).encode(),
            ),
        )
        log(c, owner, operation, ident + " " + json.dumps(scope))
    return ident


def cleanup(db, ident):
    with vault(db, True) as c:
        row = c.execute(
            "SELECT * FROM jobs WHERE id=? AND state IN ('cleaning','partial')", (ident,)
        ).fetchone()
        if not row:
            return
        remaining = []
        for name in json.loads(row["payload"]):
            try:
                _file(name).unlink(missing_ok=True)
            except (OSError, ValueError):
                remaining.append(name)
        c.execute(
            "UPDATE jobs SET state=?,payload=? WHERE id=?",
            (
                "partial" if remaining else "done",
                json.dumps(remaining).encode() if remaining else None,
                ident,
            ),
        )


def maintain(db, startup=False):
    if not os.path.isfile(_path(db)):
        return
    now = int(time.time())
    with vault(db, True) as c:
        c.execute("DELETE FROM approvals WHERE expires<=?", (now,))
        c.execute("DELETE FROM inspection WHERE expires<=?", (now,))
        c.execute("DELETE FROM guard_events WHERE expires<=?", (now,))
        c.execute("DELETE FROM guard_queue WHERE expires<=?", (now,))
        if startup:
            c.execute("UPDATE guard_queue SET state='queued' WHERE state='processing'")
        c.execute("DELETE FROM media WHERE expires<=?", (now,))
        c.execute(
            """UPDATE jobs SET payload=NULL,state='expired' WHERE kind IN ('personal','audit')
            AND state IN ('queued','building','ready') AND expires<=?""",
            (now,),
        )
        if startup:
            c.execute("UPDATE jobs SET state='failed' WHERE state IN ('queued','building')")
        pending = [r[0] for r in c.execute("SELECT id FROM jobs WHERE state IN ('cleaning','partial')")]
    for ident in pending:
        cleanup(db, ident)


def enqueue(db, user, kind):
    owner = identity(user)
    ident = secrets.token_hex(12)
    now = int(time.time())
    with vault(db, True) as c:
        if c.execute(
            """SELECT 1 FROM jobs WHERE owner=? AND kind=? AND state IN ('queued','building')""",
            (owner, kind),
        ).fetchone():
            raise Conflict("当前已有任务正在生成")
        if (
            c.execute(
                """SELECT COUNT(*) FROM jobs WHERE owner=? AND kind=? AND state='ready' AND expires>?""",
                (owner, kind, now),
            ).fetchone()[0]
            >= 3
        ):
            raise Conflict("已有三份有效资料包，请先下载或等候到期")
        c.execute(
            """INSERT INTO jobs(id,owner,kind,state,created,expires,items,proof)
             VALUES(?,?,?,'queued',?,?,'{}',?)""",
            (ident, owner, kind, now, now + TTL, proof(user)),
        )
        log(c, owner, "enqueue", ident)
    return ident


def _export_tables(c, uid, kind, db):
    from core.user_db import USAGE_REQUEST_SQL, personal_project

    if kind == "audit":
        # 归档只包含操作、结果及对象编号，排除路径参数、正文与访问凭据。
        with vault(db) as vault_db:
            yield (
                "privacy_actions",
                vault_db.execute("SELECT id,owner,action,at FROM audit_actions ORDER BY id"),
            )
        yield (
            "admin_actions",
            c.execute(
                """SELECT id,at,actor,substr(action,1,instr(action||' ',' ')-1) verb,status,
                     CASE WHEN action LIKE '% /api/admin/site%' THEN 'site'
                          WHEN action LIKE '% /api/admin/announcements%' THEN 'announcements'
                          WHEN action LIKE '% /api/ops/desk/%' THEN 'desk'
                          WHEN action LIKE '% /api/ops/funds/%' THEN 'funds'
                          WHEN action LIKE '% /api/ops/%' THEN 'staff'
                          WHEN action LIKE '% /api/admin/users%' THEN 'users'
                          WHEN action LIKE '% /api/admin/%' THEN 'admin'
                          ELSE 'other' END area FROM admin_audit ORDER BY id"""
            ),
        )
        yield (
            "service_access",
            c.execute("SELECT id,case_id,actor,staff,action,result,at FROM case_audit ORDER BY id"),
        )
        yield (
            "versions",
            c.execute("SELECT id,domain,object_id,actor,at,action FROM site_versions ORDER BY id"),
        )
        return
    yield (
        "profile",
        c.execute(
            "SELECT id,email,display_name,created_at,group_id,plan_group_id,plan_expires_at,balance FROM users WHERE id=?",
            (uid,),
        ),
    )
    yield "project", [personal_project(uid)]
    for name, sql in {
        "keys": "SELECT id,status,quota,used_quota,created_at,expires_at FROM api_keys WHERE user_id=?",
        "usage": f"""SELECT id,model,input_tokens,output_tokens,cost,actual_cost,token_source,billing_mode,
          created_at,({USAGE_REQUEST_SQL}) request_id FROM usage_logs WHERE user_id=?""",
        "ledger": "SELECT id,amount,reason,balance_after,created_at FROM credit_ledger WHERE user_id=?",
        "holds": "SELECT id,request_id,model,policy,state,reserved,paid,gift_used,created_at FROM wallet_holds WHERE user_id=?",
        "orders": "SELECT id,out_trade_no,amount,pay_amount,pay_amount_cny,pay_amount_mao,provider,status,created_at,completed_at FROM orders WHERE user_id=?",
        "subscriptions": """SELECT s.id,p.version_id,p.starts_at,p.ends_at,p.paid,p.origin FROM customer_subscriptions s
                  JOIN subscription_periods p ON p.subscription_id=s.id WHERE s.user_id=?""",
        "service": """SELECT id,kind,order_no,request_id,CASE state WHEN 'draft' THEN 'working' ELSE state END state,
                  created_at FROM service_cases WHERE kind IN ('ticket','refund','invoice','dispute') AND user_id=?""",
        "invoices": """SELECT i.case_id,i.unit,i.total,i.document,i.red_document FROM service_invoices i
                  JOIN service_cases s ON s.id=i.case_id WHERE s.user_id=?""",
    }.items():
        yield name, c.execute(sql, (uid,))


def _package(db, user, kind, media):
    buffer = io.BytesIO()
    counts = {}
    size = 0
    with zipfile.ZipFile(buffer, "w", compression=zipfile.ZIP_DEFLATED) as z:
        with db._conn() as c:
            c.execute("BEGIN")
            for name, rows in _export_tables(c, user["id"], kind, db):
                counts[name] = 0
                with z.open(name + ".jsonl", "w") as output:
                    for row in rows:
                        line = (json.dumps(dict(row), ensure_ascii=False) + "\n").encode()
                        size += len(line)
                        if size > MAX_BYTES:
                            raise Conflict("资料包超过 64 MB")
                        output.write(line)
                        counts[name] += 1
        for i, row in enumerate(media):
            path = _file(row["name"])
            size += row["size"]
            if size > MAX_BYTES or path.stat().st_size != row["size"]:
                raise Conflict("生成媒体过大或已变化")
            z.write(path, "media/" + str(i + 1) + path.suffix)
        if kind == "personal":
            counts["media"] = len(media)
        z.writestr("manifest.json", json.dumps(counts))
    return buffer.getvalue(), counts


def _cipher(ident):
    key = hmac.digest(config.JWT_SECRET.encode(), ("privacy-package:" + ident).encode(), "sha256")
    return AESGCM(key)


def build(db, uid, ident):
    user = db.get_user(uid)
    if not user:
        return
    owner = identity(user)
    with vault(db, True) as c:
        row = c.execute(
            "SELECT * FROM jobs WHERE id=? AND owner=? AND state='queued'", (ident, owner)
        ).fetchone()
        if not row:
            return
        c.execute("UPDATE jobs SET state='building' WHERE id=?", (ident,))
        media = _media(c, owner, int(time.time())) if row["kind"] == "personal" and not zero(c, owner) else []
    try:
        if (
            row["proof"] != proof(user)
            or user["status"] != "active"
            or (row["kind"] == "audit" and user["role"] != "admin")
        ):
            raise Conflict("授权已变化")
        raw, counts = _package(db, user, row["kind"], media)
        nonce = os.urandom(12)
        data = nonce + _cipher(ident).encrypt(nonce, raw, owner.encode())
        with vault(db, True) as c:
            if media and (zero(c, owner) or media != _media(c, owner, int(time.time()))):
                raise Conflict("媒体范围已变化")
            c.execute(
                """UPDATE jobs SET state='ready',items=?,size=?,payload=? WHERE id=? AND state='building'""",
                (json.dumps(counts), len(raw), data, ident),
            )
    except Exception as exc:
        with vault(db, True) as c:
            c.execute(
                "UPDATE jobs SET state='failed',items=? WHERE id=? AND state='building'",
                (
                    json.dumps(
                        {
                            "error": str(exc)
                            if isinstance(exc, Conflict)
                            else "生成失败，请核对文件有效期并重试"
                        }
                    ),
                    ident,
                ),
            )


def download(db, user, ident, kind):
    from cryptography.exceptions import InvalidTag

    owner = identity(user)
    with vault(db, True) as c:
        row = c.execute(
            """SELECT * FROM jobs WHERE id=? AND owner=? AND kind=? AND state='ready'
                  AND expires>? AND proof=?""",
            (ident, owner, kind, int(time.time()), proof(user)),
        ).fetchone()
        if not row:
            raise Conflict("文件未就绪、已到期或访问权已撤销")
        data = row["payload"]
        try:
            raw = _cipher(ident).decrypt(data[:12], data[12:], owner.encode())
        except InvalidTag as exc:
            raise Conflict("文件校验失败，请重新申请") from exc
        c.execute("UPDATE jobs SET downloads=downloads+1 WHERE id=?", (ident,))
        log(c, owner, "download", ident)
    return raw
