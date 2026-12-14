"""Administrator-only, two-step installation of registry releases."""
import asyncio
from typing import Literal
from urllib.parse import quote

import httpx
from fastapi import Depends, HTTPException, Request, Response
from fastapi.responses import StreamingResponse
from pydantic import BaseModel, ConfigDict, Field, StrictBool

from core import magpie, magpie_packages as packages, magpie_pages as pages, portal_state
from routers.portal_shared import require_admin, router


class Preview(BaseModel):
    model_config = ConfigDict(extra="forbid")
    package: str = Field(min_length=1, max_length=214)
    version: str | None = Field(default=None, max_length=80)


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
    rows, error = packages.catalog(refresh, include_extensions=True)
    entries = [row for row in rows if row["kind"] in ("provider", "unknown")]
    extensions = [row for row in rows if row["kind"] not in ("provider", "unknown")]
    runtime_error = ""
    try:
        packages.node()
    except packages.PackageError as exc:
        runtime_error = str(exc)
    return {"entries": entries, "extensions": extensions, "error": error,
            "runtime_error": runtime_error, "bun": bool(packages.bun())}


@router.get("/admin/plugins/magpie/lookup")
def lookup(package: str, version: str | None = None, user=Depends(require_admin)):
    try:
        return packages.lookup(package, version)
    except packages.PackageError as exc:
        raise HTTPException(400, str(exc)) from exc


@router.post("/admin/plugins/magpie/preview")
def preview(req: Preview, user=Depends(require_admin)):
    try:
        return magpie.preview(portal_state.USER_DB, req.package, req.version)
    except packages.PackageError as exc:
        raise HTTPException(400, str(exc)) from exc


@router.post("/admin/plugins/magpie/install")
def install(req: Install, user=Depends(require_admin)):
    if not req.trusted:
        raise HTTPException(400, "请核对版本并确认信任该插件及其依赖")
    try:
        items = magpie.install(portal_state.USER_DB, req.package, req.version, req.integrity, req.previous,
                               user_id=user["id"], mirror=req.mirror)
    except packages.PackageError as exc:
        raise HTTPException(409, str(exc)) from exc
    if req.package == packages.FINGERPRINT:
        return {"page": items[0], "providers": []}
    portal_state.PRICING.invalidate()
    portal_state.BILLING.invalidate()
    return {"providers": items}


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
