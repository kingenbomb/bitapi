"""Team membership, scoped keys and attribution. The payer is always an existing user."""
import hashlib
import secrets
import time

from core import site_release, wallet

KEY_PREFIX = "sk-team-"
SCHEMA = """
CREATE TABLE IF NOT EXISTS teams(
 id INTEGER PRIMARY KEY, name TEXT NOT NULL, owner_id INTEGER NOT NULL REFERENCES users(id),
 created INTEGER NOT NULL, dissolved INTEGER);
CREATE TABLE IF NOT EXISTS team_members(
 id INTEGER PRIMARY KEY, team_id INTEGER NOT NULL REFERENCES teams(id), user_id INTEGER NOT NULL REFERENCES users(id),
 joined INTEGER NOT NULL, ended INTEGER, allocation REAL NOT NULL DEFAULT 0, spent REAL NOT NULL DEFAULT 0);
CREATE UNIQUE INDEX IF NOT EXISTS ix_team_active_member ON team_members(team_id,user_id) WHERE ended IS NULL;
CREATE INDEX IF NOT EXISTS ix_team_person ON team_members(user_id,ended);
CREATE TABLE IF NOT EXISTS team_invitations(
 id INTEGER PRIMARY KEY, team_id INTEGER NOT NULL REFERENCES teams(id), digest TEXT UNIQUE NOT NULL,
 recipient INTEGER, registration_floor INTEGER, created INTEGER NOT NULL, expires INTEGER NOT NULL,
 accepted INTEGER, accepted_by INTEGER, revoked INTEGER);
CREATE INDEX IF NOT EXISTS ix_team_invites ON team_invitations(team_id,id);
CREATE TABLE IF NOT EXISTS team_keys(
 key_id INTEGER PRIMARY KEY, member_id INTEGER NOT NULL REFERENCES team_members(id));
CREATE INDEX IF NOT EXISTS ix_team_keys ON team_keys(member_id);
CREATE TABLE IF NOT EXISTS team_seats(
 subscription_id INTEGER PRIMARY KEY, member_id INTEGER NOT NULL REFERENCES team_members(id));
CREATE INDEX IF NOT EXISTS ix_team_seats ON team_seats(member_id);
CREATE TABLE IF NOT EXISTS team_calls(
 hold_id INTEGER PRIMARY KEY, member_id INTEGER NOT NULL REFERENCES team_members(id),
 seat_id INTEGER, at INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS ix_team_calls ON team_calls(member_id,at);
CREATE INDEX IF NOT EXISTS ix_key_pending ON wallet_holds(key_id) WHERE state IN ('held','pending') AND released_at IS NULL;
"""


def require(ok, message):
    if not ok:
        raise wallet.Conflict(message)


def membership(c, tid, uid, *, owner=False):
    row = c.execute("""SELECT t.id team_id,t.name,t.owner_id,t.created,m.id member_id,
        m.user_id,m.joined,m.allocation,m.spent FROM teams t JOIN team_members m ON t.id=m.team_id
        WHERE t.id=? AND m.user_id=? AND m.ended IS NULL AND t.dissolved IS NULL""", (tid, uid)).fetchone()
    if not row or owner and row["owner_id"] != uid:
        raise PermissionError("无权管理此团队")
    return dict(row)


def recipient(c, owner, mid):
    row = c.execute("""SELECT m.user_id FROM team_members m JOIN teams t ON t.id=m.team_id
        JOIN users u ON u.id=m.user_id WHERE m.id=? AND t.owner_id=? AND t.dissolved IS NULL
        AND m.user_id<>t.owner_id AND m.ended IS NULL AND u.status='active'""", (mid, owner)).fetchone()
    require(row, "成员已变更或不属于此团队")
    return row[0]


_SEAT_FROM = """FROM team_seats x
    JOIN customer_subscriptions s ON s.id=x.subscription_id
    JOIN subscription_periods p ON p.id=s.current_period
    JOIN sales_versions v ON v.id=p.version_id
    WHERE p.starts_at<=:now AND p.ends_at>:now"""


def seat(c, mid, now):
    return c.execute(f"""SELECT s.id,v.name,p.ends_at {_SEAT_FROM}
        AND x.member_id=:mid ORDER BY s.id DESC LIMIT 1""", {"mid": mid, "now": now}).fetchone()


def seat_options(c, uid, now):
    if not site_release.enabled(c, "teams"):
        return []
    return [dict(r) for r in c.execute(f"""SELECT t.name team, m.id, m.user_id,
        COALESCE(NULLIF(u.display_name,''),substr(u.email,1,1)||'***') name
        FROM teams t JOIN team_members m ON m.team_id=t.id JOIN users u ON u.id=m.user_id
        WHERE t.owner_id=:uid AND t.dissolved IS NULL AND m.user_id<>:uid AND m.ended IS NULL
        AND u.status='active' AND NOT EXISTS (SELECT 1 {_SEAT_FROM} AND x.member_id=m.id)
        ORDER BY t.id DESC,m.id""", {"uid":uid,"now":now})]


def roster(c, info, now, owner):
    params = {"tid":info["team_id"],"mid":None if owner else info["member_id"],
              "owner":info["owner_id"],"now":now}
    # Read the active holds once, even for teams with a long settlement history.
    rows = c.execute(f"""WITH reserved AS (
            SELECT a.member_id,SUM(h.reserved) amount FROM wallet_holds h
            JOIN team_calls a ON a.hold_id=h.id WHERE h.user_id=:owner
            AND h.state IN ('held','pending') AND h.released_at IS NULL AND a.seat_id IS NULL
            GROUP BY a.member_id)
        SELECT m.id,m.user_id,m.joined,m.allocation,m.spent,u.status,
            COALESCE(NULLIF(u.display_name,''),substr(u.email,1,1)||'***') name,
            COALESCE(r.amount,0) reserved, v.name seat_name, p.ends_at, p.subscription_id
        FROM team_members m JOIN users u ON u.id=m.user_id
        LEFT JOIN reserved r ON r.member_id=m.id
        LEFT JOIN subscription_periods p ON p.id=(SELECT p.id {_SEAT_FROM}
            AND x.member_id=m.id ORDER BY s.id DESC LIMIT 1)
        LEFT JOIN sales_versions v ON v.id=p.version_id
        WHERE m.team_id=:tid AND m.ended IS NULL AND (:mid IS NULL OR m.id=:mid)
        ORDER BY m.id""",params)
    result = []
    for row in rows:
        item = dict(row)
        sub = dict(id=item.pop("subscription_id"), name=item.pop("seat_name"), ends_at=item.pop("ends_at"))
        result.append(dict(item,seat=sub if sub["id"] else None))
    return result


def seat_recipient(c, owner, mid, now):
    require(site_release.enabled(c, "teams"), "站点已关闭团队功能")
    uid = recipient(c, owner, mid)
    require(not seat(c, mid, now), "成员已有生效的团队席位")
    return uid


def digest(code):
    return hashlib.sha256(code.encode()).hexdigest()


def invite(c, tid, req, now):
    target = floor = None
    if req.kind == "existing":
        require(req.username or req.email, "请为已有用户提供用户名或邮箱")
        rows = c.execute("""SELECT id FROM users WHERE status='active'
            AND (?='' OR email=? COLLATE NOCASE) AND (?='' OR display_name=? COLLATE NOCASE) LIMIT 2""",
            (req.email, req.email, req.username, req.username)).fetchall()
        require(len(rows) == 1, "无法唯一匹配该用户，请核对邮箱")
        target = rows[0][0]
        require(not c.execute("SELECT 1 FROM team_members WHERE team_id=? AND user_id=? AND ended IS NULL",
                              (tid, target)).fetchone(), "该用户已加入团队")
    else:
        require(not req.username and not req.email, "注册链接无需指定用户")
        floor = c.execute("SELECT COALESCE(MAX(id),0) FROM users").fetchone()[0]
    code = secrets.token_urlsafe(32)
    expires = now + req.days * 86400
    ident = c.execute("""INSERT INTO team_invitations(team_id,digest,recipient,registration_floor,created,expires)
        VALUES(?,?,?,?,?,?)""", (tid, digest(code), target, floor, now, expires)).lastrowid
    # SessionRoute reserves a top-level "token" for signing in the browser.
    return {"id": ident, "invite_token": code, "expires": expires}


def invitation(c, uid, code, now):
    row = c.execute("""SELECT i.id,t.id team_id,t.name,i.expires FROM team_invitations i
        JOIN teams t ON t.id=i.team_id JOIN users o ON o.id=t.owner_id
        WHERE i.digest=? AND i.expires>? AND i.revoked IS NULL AND i.accepted IS NULL
        AND t.dissolved IS NULL AND o.status='active' AND (i.recipient=? OR i.registration_floor<?)""",
        (digest(code), now, uid, uid)).fetchone()
    require(row, "邀请已失效或当前账号不符合邀请条件")
    return dict(row)


def end_membership(c, tid, now, mid=None):
    ids = [r[0] for r in c.execute("""SELECT id FROM team_members
        WHERE team_id=? AND ended IS NULL AND (? IS NULL OR id=?)""", (tid, mid, mid))]
    require(ids, "成员已离开团队")
    c.executemany("UPDATE team_members SET ended=? WHERE id=?", [(now, ident) for ident in ids])
    c.executemany("""UPDATE api_keys SET status='disabled' WHERE status='active'
        AND id IN (SELECT key_id FROM team_keys WHERE member_id=?)""", [(ident,) for ident in ids])
    if mid is None:
        c.execute("UPDATE teams SET dissolved=? WHERE id=?", (now, tid))
        c.execute("""UPDATE team_invitations SET revoked=? WHERE team_id=?
            AND accepted IS NULL AND revoked IS NULL AND expires>?""", (now, tid, now))


def pending(c, mid, owner):
    # Start with this payer's open holds, not every past call of the member.
    return c.execute("""SELECT COALESCE(SUM(h.reserved),0) FROM wallet_holds h
        CROSS JOIN team_calls a ON h.id=a.hold_id WHERE a.member_id=? AND a.seat_id IS NULL
        AND h.user_id=? AND h.state IN ('held','pending') AND h.released_at IS NULL""",
        (mid,owner)).fetchone()[0]


def _context(c, kid, now):
    if not site_release.enabled(c, "teams"):
        return None
    row = c.execute("""SELECT m.id member_id,m.team_id,m.user_id holder_id,t.owner_id,m.allocation,m.spent
        FROM team_keys x JOIN api_keys k ON k.id=x.key_id
        JOIN team_members m ON m.id=x.member_id AND m.user_id=k.user_id
        JOIN teams t ON t.id=m.team_id JOIN users u ON u.id=m.user_id JOIN users o ON o.id=t.owner_id
        WHERE k.id=? AND k.status='active' AND (k.expires_at=0 OR k.expires_at>?)
        AND m.ended IS NULL AND t.dissolved IS NULL AND u.status='active' AND o.status='active'""",
        (kid, now)).fetchone()
    if not row:
        return None
    context = dict(row)
    plan = seat(c, row["member_id"], now)
    context["seat_id"] = plan["id"] if plan else None
    return context


def resolve(db, key):
    record = db.get_api_key(key)
    if not record:
        return None
    ctx = _context(db._conn(), record["id"], int(time.time()))
    if not ctx:
        return None
    # A named seat belongs to its recipient. Wallet calls use the owner's rate and wallet.
    payer = db.get_user(ctx["holder_id"] if ctx["seat_id"] else ctx["owner_id"])
    if not payer or payer["status"] != "active":
        return None
    return dict(payer, _team=ctx, _api_key_id=record["id"], _api_key=record), db.effective_group(payer)


def admit(c, user, estimate, now):
    """Recheck all mutable entitlements inside the wallet reservation transaction."""
    from core.billing import InsufficientBalanceError
    ctx = _context(c, user["_api_key_id"], now)
    require(ctx and all(ctx[k] == user["_team"][k] for k in ("member_id","owner_id","holder_id","seat_id")),
            "团队资格或套餐已变化，请重新请求")
    if ctx["holder_id"] != ctx["owner_id"] and not ctx["seat_id"]:
        remaining = ctx["allocation"] - ctx["spent"] - pending(c, ctx["member_id"], ctx["owner_id"])
        if remaining <= 0 or estimate > remaining + 1e-12:
            raise InsufficientBalanceError("团队可用额度不足，请联系团队负责人", balance=max(remaining,0))
    return {k: ctx[k] for k in ("team_id","member_id","holder_id","seat_id")}


def report(c, tid, since, until, exclude_owner, member_id=None):
    # Daily and model totals come from one snapshot. Keep former members' settled calls.
    rows = c.execute("""SELECT date(a.at,'unixepoch','+8 hours') day,l.model,m.id,COUNT(*) requests,
        SUM(l.input_tokens) input_tokens,SUM(l.output_tokens) output_tokens,SUM(l.actual_cost) cost
        FROM team_members m JOIN team_calls a ON a.member_id=m.id
        JOIN wallet_holds h ON h.id=a.hold_id JOIN usage_logs l ON l.id=h.usage_id
        JOIN teams t ON t.id=m.team_id WHERE m.team_id=? AND a.at BETWEEN ? AND ?
        AND (?=0 OR m.user_id<>t.owner_id) AND (? IS NULL OR m.id=?)
        GROUP BY day,l.model,m.id ORDER BY day""", (tid, since, until, exclude_owner, member_id, member_id))
    total = dict(requests=0, input_tokens=0, output_tokens=0, cost=0)
    days, models, members = {}, {}, {}
    for row in rows:
        for dest in (days.setdefault(row["day"], {}), models.setdefault(row["model"], {}),
                     members.setdefault(row["id"], {}), total):
            for key in total:
                dest[key] = dest.get(key, 0) + (row[key] or 0)
    return {"total":total, "members":members, "days":[dict(v, name=k) for k,v in days.items()],
            "models":sorted((dict(v, name=k) for k,v in models.items()), key=lambda row:-row["requests"])}
