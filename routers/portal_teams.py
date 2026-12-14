"""Team operations use the portal session. No administrative privileges are inherited."""
from contextlib import contextmanager
import secrets
import time
from typing import Annotated, Literal

from fastapi import Depends, HTTPException, Query, Request, Response
from pydantic import BaseModel, ConfigDict, Field

from core import auth, portal_state, site_release, teams, throttle, totp, wallet, workforce
from core.teams import require
from routers.portal_keys import KeyCreateReq, issue_keys
from routers.portal_ops import Form
from routers.portal_shared import current_user, router

Ident = Annotated[int, Field(ge=1,lt=2**63)]
Name = Annotated[str, Field(min_length=1,max_length=64,pattern=r"^[^\x00-\x1f]+$")]


@contextmanager
def transaction(write=False):
    try:
        with portal_state.USER_DB._conn() as c:
            c.execute("BEGIN IMMEDIATE" if write else "BEGIN")
            if not site_release.enabled(c, "teams"):
                raise PermissionError("站点已关闭团队功能")
            yield c
    except PermissionError as exc:
        raise HTTPException(403, str(exc)) from exc
    except wallet.Conflict as exc:
        raise HTTPException(409, str(exc)) from exc


class Named(Form):
    name: Name


@router.get("/teams")
def my_teams(user=Depends(current_user)):
    with transaction() as c:
        return {"items":[dict(r) for r in c.execute("""SELECT t.id,t.name,t.owner_id,m.id member_id
            FROM team_members m JOIN teams t ON t.id=m.team_id
            WHERE m.user_id=? AND m.ended IS NULL AND t.dissolved IS NULL ORDER BY t.id DESC""",(user["id"],))]}


@router.post("/teams")
def create_team(req: Named, user=Depends(current_user)):
    uid, now = user["id"], int(time.time())
    with transaction(True) as c:
        tid = c.execute("INSERT INTO teams(name,owner_id,created) VALUES(?,?,?)",(req.name,uid,now)).lastrowid
        c.execute("INSERT INTO team_members(team_id,user_id,joined) VALUES(?,?,?)",(tid,uid,now))
        workforce.event(c,uid,"创建团队",tid)
        return {"id":tid}


class Invitation(Form):
    token: str = Field(min_length=30,max_length=128)


@router.post("/teams/invitation")
def preview_invite(req: Invitation, user=Depends(current_user)):
    with transaction() as c:
        return teams.invitation(c,user["id"],req.token,int(time.time()))


@router.post("/teams/join")
def join_team(req: Invitation, user=Depends(current_user)):
    uid = user["id"]
    with transaction(True) as c:
        now = int(time.time())
        invitation = teams.invitation(c,uid,req.token,now)
        tid = invitation["team_id"]
        require(not c.execute("SELECT 1 FROM team_members WHERE user_id=? AND team_id=? AND ended IS NULL",
                              (uid,tid)).fetchone(), "已加入该团队")
        c.execute("INSERT INTO team_members(team_id,user_id,joined) VALUES(?,?,?)",(tid,uid,now))
        c.execute("UPDATE team_invitations SET accepted=?,accepted_by=? WHERE id=?",(now,uid,invitation["id"]))
        workforce.event(c,uid,"加入团队",tid)
        return {"id":tid}


@router.get("/teams/{tid}")
def team_detail(tid: Ident, user=Depends(current_user)):
    uid, now = user["id"], int(time.time())
    with transaction() as c:
        info = teams.membership(c,tid,uid)
        owner = info["owner_id"] == uid
        people = teams.roster(c,info,now,owner)
        keys = [dict(r) for r in c.execute("""SELECT k.id,k.name,k.status,k.expires_at,k.last_used_at,
            k.quota,k.used_quota,substr(k.key,1,10)||'…'||substr(k.key,-4) masked
            FROM team_keys x JOIN api_keys k ON k.id=x.key_id WHERE x.member_id=? ORDER BY k.id DESC""",
            (info["member_id"],))]
        count = c.execute("SELECT COUNT(*) FROM team_members WHERE team_id=? AND ended IS NULL",(tid,)).fetchone()[0]
        info.update(owner=owner,count=count,members=people,keys=keys,has_totp=bool(user.get("totp_secret")))
        if owner:
            info.update(balance=wallet.balances(c,uid)["balance"],
                        unspent=sum(max(0,m["allocation"]-m["spent"]-m["reserved"]) for m in people))
            info["invites"] = [dict(row) for row in c.execute("""SELECT id,recipient,created,expires,accepted_by,
                CASE WHEN accepted IS NOT NULL THEN '已接受' WHEN revoked IS NOT NULL THEN '已撤销'
                     WHEN expires<=? THEN '已过期' ELSE '待接受' END status
                FROM team_invitations WHERE team_id=? ORDER BY id DESC""",(now,tid))]
        return info


@router.get("/teams/{tid}/usage")
def team_usage(tid: Ident, days: int = Query(7,ge=1,le=90), exclude_owner: bool = False,
               user=Depends(current_user)):
    now = int(time.time())
    with transaction() as c:
        info = teams.membership(c,tid,user["id"])
        since = now - (now+28800)%86400 - (days-1)*86400
        return teams.report(c,tid,since,now,exclude_owner,
                            None if info["owner_id"]==user["id"] else info["member_id"])


@router.put("/teams/{tid}/name")
def rename_team(tid: Ident, req: Named, user=Depends(current_user)):
    with transaction(True) as c:
        teams.membership(c,tid,user["id"],owner=True)
        c.execute("UPDATE teams SET name=? WHERE id=?",(req.name,tid))
        workforce.event(c,user["id"],"重命名团队",tid)
        return {"ok":True}


class Invite(Form):
    kind: Literal["register","existing"]
    username: str = Field("",max_length=100)
    email: str = Field("",max_length=254)
    days: int = Field(1,ge=1,le=30)


@router.post("/teams/{tid}/invites")
def issue_invite(tid: Ident, req: Invite, response: Response, user=Depends(current_user)):
    with transaction(True) as c:
        teams.membership(c,tid,user["id"],owner=True)
        response.headers["Cache-Control"]="private, no-store"
        result = teams.invite(c,tid,req,int(time.time()))
        workforce.event(c,user["id"],"创建团队邀请",result["id"])
        return result


@router.post("/teams/{tid}/invites/{ident}/revoke")
def revoke_invite(tid: Ident, ident: Ident, user=Depends(current_user)):
    with transaction(True) as c:
        teams.membership(c,tid,user["id"],owner=True)
        now = int(time.time())
        require(c.execute("""UPDATE team_invitations SET revoked=? WHERE id=? AND team_id=?
            AND accepted IS NULL AND revoked IS NULL AND expires>?""",(now,ident,tid,now)).rowcount,
            "邀请已失效")
        workforce.event(c,user["id"],"撤销团队邀请",ident)
        return {"ok":True}


class TeamKeyReq(KeyCreateReq):
    model_config = ConfigDict(extra="forbid", str_strip_whitespace=True)
    name: Name


@router.post("/teams/{tid}/keys")
def create_team_key(tid: Ident, req: TeamKeyReq, response: Response, user=Depends(current_user)):
    uid = user["id"]
    with transaction(True) as c:
        mid = teams.membership(c,tid,uid)["member_id"]
        response.headers["Cache-Control"]="private, no-store"
        return issue_keys(req, user, member_id=mid, transaction=c)


class Allocation(Form):
    amount: float = Field(ge=0,le=1e9,allow_inf_nan=False)


def managed_member(c, tid, uid, mid):
    teams.membership(c,tid,uid,owner=True)
    return c.execute("""SELECT * FROM team_members WHERE id=? AND team_id=? AND ended IS NULL
        AND user_id<>?""",(mid,tid,uid)).fetchone()


@router.put("/teams/{tid}/members/{mid}/allocation")
def allocate(tid: Ident, mid: Ident, req: Allocation, user=Depends(current_user)):
    with transaction(True) as c:
        m = managed_member(c,tid,user["id"],mid)
        require(m,"只能调整本团队的普通成员")
        require(req.amount >= m["spent"] + teams.pending(c,mid,user["id"]) - 1e-12 or req.amount==0,
                "累计额度不能低于已用与预占之和，设为 0 可停止新增调用")
        c.execute("UPDATE team_members SET allocation=? WHERE id=?",(req.amount,mid))
        workforce.event(c,user["id"],"设置成员累计额度",f"#{mid} USD {req.amount}")
        return {"ok":True}


@router.post("/teams/{tid}/members/{mid}/remove")
def remove_member(tid: Ident, mid: Ident, user=Depends(current_user)):
    with transaction(True) as c:
        m = managed_member(c,tid,user["id"],mid)
        require(m,"只能移除本团队的普通成员")
        teams.end_membership(c,tid,int(time.time()),mid)
        workforce.event(c,user["id"],"移除团队成员",mid)
        return {"ok":True}


class Dissolve(BaseModel):
    model_config = ConfigDict(extra="forbid")
    name: Name
    password: str = Field(min_length=1,max_length=128)
    code: str = Field(default="",max_length=8)


@router.post("/teams/{tid}/dissolve")
def dissolve(tid: Ident, req: Dissolve, request: Request, user=Depends(current_user)):
    uid, ip, email = user["id"], throttle.client_ip(request), user["email"]
    try:
        throttle.check((throttle.LOGIN_IP,ip,"login"),(throttle.LOGIN_EMAIL,email,"login"))
    except throttle.AuthThrottled as exc:
        raise HTTPException(429,"验证次数过多，请稍后再试") from exc
    def invalid():
        throttle.LOGIN_IP.hit(ip)
        throttle.LOGIN_EMAIL.hit(email)
        raise HTTPException(403,"密码或动态验证码不正确")
    if not auth.verify_password(req.password,user["password_hash"]):
        invalid()
    with transaction(True) as c:
        info = teams.membership(c,tid,uid,owner=True)
        require(req.name==info["name"],"请输入当前团队名称")
        account = c.execute("SELECT * FROM users WHERE id=?",(uid,)).fetchone()
        if account["password_hash"]!=user["password_hash"]:
            invalid()
        if account["totp_secret"]:
            step = totp.verify(account["totp_secret"],req.code,last_step=account["totp_last_step"] or 0)
            if step is None:
                invalid()
            c.execute("UPDATE users SET totp_last_step=? WHERE id=?",(step,uid))
        teams.end_membership(c,tid,int(time.time()))
        workforce.event(c,uid,"解散团队",tid)
        return {"ok":True}
