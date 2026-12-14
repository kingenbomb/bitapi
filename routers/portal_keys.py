"""个人与团队密钥共用创建和限制校验，团队归属在成员事务内写入。"""
import ipaddress
import secrets
import time

from fastapi import HTTPException
from pydantic import BaseModel, Field

from core import auth, portal_state, workforce


class KeyCreateReq(BaseModel):
    name: str = Field(default="", max_length=64)
    count: int = Field(default=1, ge=1, le=50)
    expires_at: int = 0          # unix 秒,0=永不过期
    quota: float = Field(default=0, ge=0, allow_inf_nan=False)     # 本密钥消费上限(美元),0=不限
    allowed_models: list[str] | None = None   # 空/None=跟随分组
    allowed_ips: list[str] | None = None      # 空/None=不限


def _clean_ips(items):
    """校验 IP/CIDR 写法并去重。写错一条就整体 400 —— IP 白名单写错等于把
    自己锁在门外,静默丢弃比报错更难排查。"""
    out = []
    for raw in items or []:
        s = str(raw).strip()
        if not s:
            continue
        try:
            ipaddress.ip_network(s, strict=False)
        except ValueError as e:
            raise HTTPException(status_code=400,
                                detail=f"invalid IP or CIDR: {s}") from e
        if s not in out:
            out.append(s)
    return out


def _clean_models(items):
    out = []
    for raw in items or []:
        s = str(raw).strip()
        if s and s not in out:
            out.append(s)
    return out


def issue_keys(req, user, *, member_id=None, transaction=None):
    from core import teams
    count = max(1, min(req.count or 1, 50))
    expires_at = req.expires_at or 0
    if expires_at and expires_at < int(time.time()):
        raise HTTPException(status_code=400, detail="expires_at is in the past")
    models = _clean_models(req.allowed_models)
    ips = _clean_ips(req.allowed_ips)
    base = (req.name or "").strip()
    created = []
    for i in range(count):
        name = base or None
        if base and count > 1 and i > 0:
            name = f"{base}-{secrets.token_hex(3)}"
        key = teams.KEY_PREFIX + secrets.token_hex(32) if member_id else auth.generate_api_key()
        kid = portal_state.USER_DB.create_api_key(user["id"], key, name=name, transaction=transaction,
                                     expires_at=expires_at,
                                     quota=req.quota or 0,
                                     allowed_models=models,
                                     allowed_ips=ips)
        if member_id:
            transaction.execute("INSERT INTO team_keys(key_id,member_id) VALUES(?,?)", (kid, member_id))
            workforce.event(transaction, user["id"], "创建团队密钥", kid)
        created.append({"id": kid, "name": name, "key": key})
    if not member_id:
        workforce.record(portal_state.USER_DB, user["id"], "创建密钥", ", ".join(str(x["id"]) for x in created))
    return {"ok": True, "count": len(created), "keys": created,
            "key": created[0]["key"], "id": created[0]["id"]}
