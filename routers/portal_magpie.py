"""Administrator-only, two-step installation of registry releases."""
from fastapi import Depends, HTTPException
from pydantic import BaseModel, ConfigDict, Field, StrictBool

from core import magpie, magpie_packages as packages, portal_state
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
        items = magpie.install(portal_state.USER_DB, req.package, req.version, req.integrity, req.previous)
    except packages.PackageError as exc:
        raise HTTPException(409, str(exc)) from exc
    portal_state.PRICING.invalidate()
    portal_state.BILLING.invalidate()
    return {"providers": items}
