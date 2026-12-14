"""站点发布、公告范围和业务开关。读取时复用当前事务。"""

import json
import time
from urllib.parse import urlsplit
import config

SCHEMA = """
CREATE TABLE IF NOT EXISTS site_versions(
 id INTEGER PRIMARY KEY,domain TEXT NOT NULL,object_id TEXT NOT NULL,actor INTEGER NOT NULL,
 at INTEGER NOT NULL,action TEXT NOT NULL,snapshot TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS ix_site_version ON site_versions(domain,object_id,id);
CREATE TABLE IF NOT EXISTS delivery_log(
 id INTEGER PRIMARY KEY,kind TEXT NOT NULL,recipient TEXT NOT NULL,ref TEXT NOT NULL,
 target_id INTEGER,state TEXT NOT NULL,attempts INTEGER NOT NULL,updated_at INTEGER NOT NULL,
 UNIQUE(kind,ref,recipient));
"""
DEFAULTS = dict(
    home=True,
    company=False,
    public_models=True,
    model_prices=True,
    prices_login=False,
    public_status=True,
    announcements=True,
    leaderboard=True,
    public_ranking=False,
    probes=True,
    playground=True,
    media=True,
    teams=True,
    checkin=True,
    recharge=True,
    redeem=True,
    invoices=True,
    purchases=True,
)
DISPLAY = {"intro": "", "company": "", "contact": "", "mode": "standard", "features": DEFAULTS}
KEY = "published_site"


def setting(c, key, default=None):
    row = c.execute("SELECT value FROM settings WHERE key=?", (key,)).fetchone()
    return json.loads(row[0]) if row else default


def write(c, key, value):
    c.execute(
        "INSERT INTO settings(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        (key, json.dumps(value, ensure_ascii=False)),
    )


def enabled(c, key):
    return setting(c, KEY, {}).get("features", {}).get(key, DEFAULTS[key])


def gate(db, key):
    from fastapi import HTTPException

    if not enabled(db._conn(), key):
        raise HTTPException(403, "此功能已由站点关闭")


def record(c, domain, ident, actor, data, action="publish"):
    return c.execute(
        """INSERT INTO site_versions(domain,object_id,actor,at,action,snapshot)
        VALUES(?,?,?,?,?,?)""",
        (domain, ident, actor, int(time.time()), action, json.dumps(data, ensure_ascii=False)),
    ).lastrowid


def history(c, domain, ident):
    return [
        dict(r, snapshot=json.loads(r["snapshot"]))
        for r in c.execute(
            "SELECT * FROM site_versions WHERE domain=? AND object_id=? ORDER BY id DESC", (domain, ident)
        )
    ]


def current(c):
    data = {**DISPLAY, **setting(c, KEY, {})}
    data["features"] = {**DEFAULTS, **data["features"]}
    data["name"] = setting(c, "site_name", config.SITE_NAME) or "bit-api"
    data["revision"] = c.execute(
        "SELECT COALESCE(MAX(id),0) FROM site_versions WHERE domain='site'"
    ).fetchone()[0]
    return data


def publish(c, actor, values, restore_name=False):
    from core.wallet import Conflict

    version = current(c)
    if values.get("revision", version["revision"]) != version["revision"]:
        raise Conflict("站点已被其他人更新，请刷新后再发布")
    if restore_name:
        c.execute("DELETE FROM settings WHERE key='site_name'")
    elif "name" in values:
        write(c, "site_name", values["name"])
    if "features" in values:
        settings = {k: values[k] for k in DISPLAY}
        features = settings["features"]
        if set(features) != set(DEFAULTS):
            raise Conflict("开关列表已变化，请刷新后再发布")
        if features["company"] and not (settings["company"] or settings["contact"]):
            raise Conflict("启用关于与联系前，请先填写主体或联系方式")
        if features["public_ranking"] and not features["home"]:
            raise Conflict("公开排行需要启用官网")
        write(c, KEY, settings)
    data = current(c)
    data.pop("revision")
    data["revision"] = record(c, "site", "main", actor, data)
    return data


def public(c):
    data = current(c)
    if not data["features"]["company"] or not data["features"]["home"]:
        data.update(company="", contact="")
    return data


def check_announcement(c, a):
    from fastapi import HTTPException

    link = a.get("link", "")
    if link:
        try:
            parts = urlsplit(link)
            ok = (
                parts.scheme == "https" and parts.hostname and not parts.username and not parts.password
            ) or (link.startswith("/") and not link.startswith("//") and not parts.netloc)
            ok = ok and "\\" not in link and not any(ch.isspace() or ord(ch) < 32 for ch in link)
        except ValueError:
            ok = False
        if not ok:
            raise HTTPException(400, "公告仅支持站内路径或 HTTPS 链接")
    if (
        a.get("audience") == "group"
        and not c.execute("SELECT id FROM groups WHERE id=?", (a.get("group_id"),)).fetchone()
    ):
        raise HTTPException(400, "请选择有效的目标分组")
    if not a["title"] or not a["body"]:
        raise HTTPException(400, "标题和正文均不能为空")


def visible(a, user, group_id=None):
    audience = a.get("audience", "members")
    return audience == "public" or (
        user is not None
        and (audience == "members" or (audience == "group" and a.get("group_id") == group_id))
    )


def notice_record(db, items, row, actor, action, previous=None):
    from routers.portal_shared import _ANN_KEY

    with db._conn() as c:
        c.execute("BEGIN IMMEDIATE")
        if action != "remove":
            check_announcement(c, row)
        if (
            previous
            and not c.execute(
                "SELECT 1 FROM site_versions WHERE domain='notice' AND object_id=?", (row["id"],)
            ).fetchone()
        ):
            record(c, "notice", row["id"], actor, previous, "prior")
        record(c, "notice", row["id"], actor, row, action)
        if action == "remove":
            c.execute("DELETE FROM announcement_reads WHERE announcement_id=?", (row["id"],))
        write(c, _ANN_KEY, items)


def counts(c, a, now):
    where = "u.status='active'"
    args = [a["id"], a.get("updated_at", 0)]
    if a.get("audience") == "group":
        where += " AND CASE WHEN u.plan_group_id IS NOT NULL AND (COALESCE(u.plan_expires_at,0)=0 OR u.plan_expires_at>?) THEN u.plan_group_id ELSE u.group_id END=?"
        args.extend((now, a.get("group_id")))
    return tuple(
        c.execute(
            """SELECT COUNT(*),COUNT(r.user_id) FROM users u LEFT JOIN announcement_reads r
     ON r.user_id=u.id AND r.announcement_id=? AND r.read_at>=? WHERE """
            + where,
            args,
        ).fetchone()
    )
