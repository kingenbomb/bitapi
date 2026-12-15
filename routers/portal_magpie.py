"""Administrator-only, two-step installation of registry releases."""
import asyncio
import hashlib
from typing import Literal
from urllib.parse import quote

import httpx
from fastapi import Depends, HTTPException, Request, Response
from fastapi.responses import StreamingResponse
from pydantic import BaseModel, ConfigDict, Field, StrictBool

from adapters.openai_compat import UpstreamError
from core.channels import ChannelError
from core import magpie, magpie_accounts as accounts, magpie_packages as packages, magpie_pages as pages, portal_state
from routers.portal_shared import require_admin, router
from core import magpie_discovery as discovery, magpie_extensions as extensions


class Preview(BaseModel):
    model_config = ConfigDict(extra="forbid")
    package: str = Field(min_length=1, max_length=214)
    version: str | None = Field(default=None, max_length=80)
    revision: str | None = Field(default=None, pattern=r"^[0-9a-f]{40}$")


class Install(Preview):
    version: str = Field(min_length=1, max_length=80)
    integrity: str = Field(min_length=95, max_length=95)
    previous: str | None = Field(default=None, max_length=95)
    trusted: StrictBool
    mirror: StrictBool = False


@router.get("/admin/plugins/magpie/progress")
def install_progress(response: Response, user=Depends(require_admin)):
    response.headers["Cache-Control"] = "no-store"
    return {"progress": magpie.installation(portal_state.USER_DB, user["id"])}


@router.get("/admin/plugins/magpie")
def marketplace(refresh: bool = False, user=Depends(require_admin)):
    rows, error = packages.catalog(refresh, include_extensions=True, db=portal_state.USER_DB)
    entries = [row for row in rows if row["kind"] in ("provider", "unknown")]
    extensions = [row for row in rows if row["kind"] not in ("provider", "unknown")]
    runtime_error = ""
    try:
        packages.node()
    except packages.PackageError as exc:
        runtime_error = str(exc)
    return {"entries": entries, "extensions": extensions, "error": error,
            "sources": discovery.sources(portal_state.USER_DB),
            "runtime_error": runtime_error, "bun": bool(packages.bun())}


@router.get("/admin/plugins/magpie/lookup")
def lookup(package: str, version: str | None = None, user=Depends(require_admin)):
    try:
        return packages.lookup(package, version, db=portal_state.USER_DB)
    except packages.PackageError as exc:
        raise HTTPException(400, str(exc)) from exc


@router.post("/admin/plugins/magpie/preview")
def preview(req: Preview, user=Depends(require_admin)):
    try:
        return magpie.preview(portal_state.USER_DB, req.package, req.version, req.revision)
    except packages.PackageError as exc:
        raise HTTPException(400, str(exc)) from exc


@router.post("/admin/plugins/magpie/install")
def install(req: Install, user=Depends(require_admin)):
    if not req.trusted:
        raise HTTPException(400, "请核对版本并确认信任该插件及其依赖")
    try:
        items = magpie.install(portal_state.USER_DB, req.package, req.version, req.integrity, req.previous,
                               user_id=user["id"], mirror=req.mirror, revision=req.revision)
    except packages.PackageError as exc:
        raise HTTPException(409, str(exc)) from exc
    if items and items[0].get("extension"):
        return {"extension":items[0], "providers":[]}
    if req.package == packages.FINGERPRINT:
        return {"page": items[0], "providers": []}
    portal_state.PRICING.invalidate()
    portal_state.BILLING.invalidate()
    return {"providers": items}


class Sources(BaseModel):
    urls: list[str] = Field(max_length=4)


class Recheck(BaseModel):
    model_config = ConfigDict(extra="forbid")
    package: str = Field(max_length=214)
    integrity: str = Field(min_length=95, max_length=95)


@router.post("/admin/plugins/magpie/recheck")
def recheck(req: Recheck, user=Depends(require_admin)):
    try:
        return {"providers": magpie.recheck(portal_state.USER_DB, req.package, req.integrity)}
    except (packages.PackageError, OSError) as exc:
        raise HTTPException(409, str(exc) if isinstance(exc, ValueError) else "无法读取插件目录") from exc


class Connect(BaseModel):
    model_config = ConfigDict(extra="forbid")
    provider: str = Field(pattern=r"^mp-[a-f0-9]{24}$")
    integrity: str = Field(min_length=95, max_length=95)
    method: int = Field(ge=0, le=100, strict=True)
    inputs: dict[str,str] = Field(default_factory=dict, max_length=16)
    key: str = Field(default="", max_length=4096)
    channel: str = Field(default="", max_length=32)


class Finish(BaseModel):
    model_config = ConfigDict(extra="forbid")
    session: str = Field(min_length=43, max_length=43)
    cancel: StrictBool = False
    code: str = Field(default="", max_length=8192)
    models: list[str] = Field(default_factory=list, max_length=1000)


def _account_call(request, response, user, fn, *args):
    response.headers["Cache-Control"] = "no-store"
    token = hashlib.sha256(request.headers.get("authorization", "").encode()).digest()
    owner = (portal_state.USER_DB.path, user["id"], token)
    try:
        return fn(owner, *args)
    except (packages.PackageError, ChannelError) as exc:
        raise HTTPException(400, str(exc)) from exc
    except (ValueError, OSError) as exc:
        raise HTTPException(400, "请核对供应商地址、登录方式和参数") from exc
    except UpstreamError as exc:
        if exc.code in (400,409) and exc.body in {
            "回调地址与本次授权不匹配，请重新连接", "供应商未授权，请重新连接",
            "本机回调需要 state 与 PKCE，请改用其他登录方式", "插件没有返回有效的 HTTPS 登录地址",
            "请填写有效的 API Key", "请检查登录参数后重试", "无法开始授权，请检查插件及登录方式",
        }:
            raise HTTPException(exc.code, exc.body) from exc
        raise HTTPException(502, "插件连接失败，请检查授权或模型访问权限并重试") from exc


@router.post("/admin/plugins/magpie/connect")
def connect(req: Connect, request: Request, response: Response, user=Depends(require_admin)):
    if any(len(k)>80 or len(v)>4096 for k,v in req.inputs.items()):
        raise HTTPException(400, "登录参数过长")
    local = request.url.hostname in ("127.0.0.1", "localhost", "::1")
    return _account_call(request, response, user, lambda owner: accounts.begin(portal_state.USER_DB, owner, req, local))


@router.get("/admin/plugins/magpie/connect")
def poll_connection(request: Request, response: Response, user=Depends(require_admin)):
    return _account_call(request, response, user, accounts.check, request.headers.get("x-magpie-login", ""))


@router.post("/admin/plugins/magpie/connect/finish")
def finish_connection(req: Finish, request: Request, response: Response, user=Depends(require_admin)):
    return _account_call(request, response, user, lambda owner: accounts.finish(portal_state.USER_DB, owner, req))


@router.get("/admin/plugins/magpie/search")
def search(source: Literal["npm","github"], q: str="", page: int=1, user=Depends(require_admin)):
    try:
        return discovery.search(portal_state.USER_DB, q, source, page)
    except packages.PackageError as exc:
        raise HTTPException(400, str(exc)) from exc


@router.post("/admin/plugins/magpie/sources")
def change_sources(req: Sources, user=Depends(require_admin)):
    try:
        return {"sources": discovery.change_sources(portal_state.USER_DB, req.urls)}
    except packages.PackageError as exc:
        raise HTTPException(400, str(exc)) from exc


class Extension(BaseModel):
    model_config = ConfigDict(extra="forbid")
    package: str = Field(min_length=1,max_length=214)
    integrity: str = Field(min_length=95,max_length=95)
    action: Literal["enable","disable","options","run","uninstall"]
    data: dict = Field(default_factory=dict)
    gateway: StrictBool = False


@router.post("/admin/plugins/magpie/extension")
def operate(req: Extension, user=Depends(require_admin)):
    try:
        if req.action=="run":
            return {"result":extensions.run(portal_state.USER_DB,req.package,req.integrity,req.data)}
        return {"extension":extensions.change(portal_state.USER_DB,req.package,req.integrity,
                                               req.action, req.data, req.gateway)}
    except packages.PackageError as exc:
        raise HTTPException(409, str(exc)) from exc


class PageChange(BaseModel):
    model_config = ConfigDict(extra="forbid")
    action: Literal["enable", "disable", "uninstall"]
    integrity: str = Field(min_length=95, max_length=95)


@router.post("/admin/plugins/magpie/fingerprint/state")
def change_page(req: PageChange, user=Depends(require_admin)):
    try:
        return {"page": pages.change(portal_state.USER_DB, req.action, req.integrity)}
    except packages.PackageError as exc:
        raise HTTPException(409, str(exc)) from exc
    except OSError as exc:
        raise HTTPException(503, "无法启动页面插件，请检查运行环境和数据目录权限") from exc


@router.get("/admin/plugins/magpie/fingerprint/ui")
def page_ui(user=Depends(require_admin)):
    try:
        return pages.document(portal_state.USER_DB)
    except (packages.PackageError, OSError) as exc:
        raise HTTPException(503, "无法加载页面，请检查插件状态或重新安装") from exc


@router.api_route("/admin/plugins/magpie/fingerprint/api/{path:path}",
                  methods=["GET", "POST", "PUT", "PATCH", "DELETE"])
async def page_request(path: str, request: Request, user=Depends(require_admin)):
    """Fixed loopback destination. Only JSON and SSE cross the admin boundary."""
    if not path or any(not part or part in (".", "..") for part in path.split("/")) or "\\" in path:
        raise HTTPException(400, "无效的插件路径")
    try:
        service = await asyncio.to_thread(pages.service, portal_state.USER_DB)
    except (packages.PackageError, OSError) as exc:
        raise HTTPException(503, "页面插件未运行") from exc
    headers = {**service.headers, "content-type": "application/json"}
    body = await request.body()
    if len(body) > 4 << 20:
        raise HTTPException(413, "请求过大")
    client = httpx.AsyncClient(trust_env=False, follow_redirects=False, timeout=httpx.Timeout(90, connect=4))
    try:
        target = httpx.URL(service.base + quote(path, safe="/"))
        req = client.build_request(request.method, target, params=request.query_params.multi_items(),
                                   content=body, headers=headers)
        result = await client.send(req, stream=True)
    except (httpx.HTTPError, httpx.InvalidURL) as exc:
        await client.aclose()
        raise HTTPException(502, "插件服务连接失败") from exc
    media = result.headers.get("content-type", "").partition(";")[0]
    if media not in ("application/json", "text/event-stream") or result.is_redirect:
        await result.aclose()
        await client.aclose()
        raise HTTPException(502, "插件返回了无效的响应")

    async def stream():
        try:
            async for chunk in result.aiter_bytes():
                yield chunk
        except (httpx.ReadError, httpx.RemoteProtocolError):
            # Stopping the plugin also terminates any open event feeds.
            if media != "text/event-stream":
                raise
        finally:
            await result.aclose()
            await client.aclose()

    return StreamingResponse(stream(), status_code=result.status_code, media_type=media,
                             headers={"Cache-Control": "no-store", "X-Accel-Buffering": "no",
                                      "X-Content-Type-Options": "nosniff"})
