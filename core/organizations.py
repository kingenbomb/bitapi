"""只用于读取既有负编号账单、售后核对和完成在途结算。新团队使用 core.teams。"""
from core import cases

SCHEMA = """
CREATE TABLE IF NOT EXISTS organizations(
 id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, registration TEXT NOT NULL UNIQUE,
 group_id INTEGER NOT NULL REFERENCES groups(id), balance REAL NOT NULL DEFAULT 0,total_spent REAL NOT NULL DEFAULT 0,
 origin TEXT NOT NULL,created_at INTEGER NOT NULL,revision INTEGER NOT NULL DEFAULT 1);
CREATE TABLE IF NOT EXISTS org_members(
 org_id INTEGER NOT NULL REFERENCES organizations(id),user_id INTEGER NOT NULL REFERENCES users(id),
 role TEXT NOT NULL,joined INTEGER NOT NULL,ended INTEGER, PRIMARY KEY(org_id,user_id));
CREATE TABLE IF NOT EXISTS org_keys(
 id INTEGER PRIMARY KEY AUTOINCREMENT,org_id INTEGER NOT NULL,project_id INTEGER NOT NULL,issuer INTEGER NOT NULL,
 holder INTEGER,service_id INTEGER,prefix TEXT UNIQUE NOT NULL,mac TEXT UNIQUE NOT NULL,name TEXT NOT NULL,
 status TEXT NOT NULL,expires_at INTEGER NOT NULL,created_at INTEGER NOT NULL,last_used_at INTEGER,
 used_quota REAL NOT NULL DEFAULT 0,submission TEXT NOT NULL, UNIQUE(issuer,submission),
 CHECK((holder IS NULL)<>(service_id IS NULL)));
"""


def permit(ok):
    if not ok:
        raise cases.Forbidden()


def org(c, oid):
    r = c.execute("SELECT * FROM organizations WHERE id=?", (oid,)).fetchone()
    permit(r)
    return dict(r)


def member(c, oid, uid, owner=False):
    r = c.execute(
        """SELECT m.role FROM org_members m JOIN users u ON u.id=m.user_id
      WHERE m.org_id=? AND m.user_id=? AND m.ended IS NULL AND u.status='active'""",
        (oid, uid),
    ).fetchone()
    permit(r and (not owner or r[0] == "owner"))
    return r[0]


def principal(c, oid):
    company = org(c, oid)
    return {
        "id": -oid,
        "group_id": company["group_id"],
        "balance": company["balance"],
        "status": "active",
        "display_name": company["name"],
        "_org": oid,
    }
