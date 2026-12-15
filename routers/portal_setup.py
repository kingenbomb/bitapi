"""Only the operator with access to the current startup log can finish web setup."""
from fastapi import HTTPException, Request, Response
from pydantic import BaseModel, ConfigDict, Field

from core import first_run, portal_state
from core.security import secret_equal
from routers.portal_shared import _db, router


class SetupRequest(BaseModel):
    model_config = ConfigDict(extra="forbid")
    setup_code: str = Field(min_length=1, max_length=128)
    email: str = Field(default=first_run.DEFAULT_EMAIL, max_length=254)
    password: str = Field(default="", max_length=128)


@router.get("/setup/status")
def setup_status(request: Request, response: Response):
    response.headers["Cache-Control"] = "no-store"
    return {"needs_setup": bool(getattr(request.app.state, "setup_code", None))}


@router.post("/setup")
def finish_setup(req: SetupRequest, request: Request, response: Response):
    state = request.app.state
    code = getattr(state, "setup_code", None)
    if not code:
        raise HTTPException(409, "初始化已完成，请登录")
    if not secret_equal(req.setup_code.strip(), code):
        raise HTTPException(403, "安装码不正确，请查看最近一次启动日志")
    try:
        result = first_run.create_admin(_db(), portal_state.ensure_default_group()["id"],
                                        req.email, req.password)
    except ValueError as exc:
        raise HTTPException(400, str(exc)) from exc
    state.setup_code = None
    if not result:
        raise HTTPException(409, "初始化已完成，请登录")
    response.headers["Cache-Control"] = "no-store"
    return result
