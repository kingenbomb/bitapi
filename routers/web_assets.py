"""Serve the public UI only. API, streamed completions and private media bypass this router."""

import gzip
from functools import lru_cache
from pathlib import Path
from stat import S_ISREG

from fastapi import APIRouter, HTTPException, Request
from fastapi.responses import FileResponse, HTMLResponse, RedirectResponse, Response
from starlette.staticfiles import NotModifiedResponse, StaticFiles

from core import portal_state, site_release

router = APIRouter()
_ROOT = Path(__file__).resolve().parents[1]
_STATIC = StaticFiles(directory=_ROOT / "static", check_dir=False)
_TYPES = {
    ".js": "application/javascript", ".css": "text/css", ".html": "text/html",
    ".map": "application/json", ".svg": "image/svg+xml", ".png": "image/png",
    ".woff2": "font/woff2",
}
_TEXT = {".js", ".css", ".html", ".map", ".svg"}


def _accepts_gzip(header: str) -> bool:
    """An explicit gzip preference takes precedence over a wildcard."""
    wildcard = False
    for item in header.lower().split(","):
        coding, _, params = item.strip().partition(";")
        coding = coding.strip()
        if coding not in {"gzip", "*"}:
            continue
        try:
            allowed = not params or 0 < float(params.replace(" ", "").removeprefix("q=")) <= 1
        except ValueError:
            allowed = False
        if coding == "gzip":
            return allowed
        wildcard = allowed
    return wildcard


@lru_cache(maxsize=24)
def _compressed(path: Path, version: str) -> bytes:
    # The FileResponse validator changes with size/mtime. Cache only public, bounded text files.
    return gzip.compress(path.read_bytes(), compresslevel=5, mtime=0)


def _file(request: Request, path: Path, stat) -> Response:
    ext = path.suffix.lower()
    response = FileResponse(path, stat_result=stat, media_type=_TYPES.get(ext, "application/octet-stream"),
                            headers={"Cache-Control": "no-cache"})
    compressible = ext in _TEXT and 1024 <= stat.st_size <= 4 * 1024 * 1024
    if compressible:
        response.headers["Vary"] = "Accept-Encoding"
    gzip_requested = (compressible and "range" not in request.headers
                      and _accepts_gzip(request.headers.get("accept-encoding", "")))
    if gzip_requested:
        response.headers["etag"] = response.headers["etag"][:-1] + '-gzip"'
    if _STATIC.is_not_modified(response.headers, request.headers):
        return NotModifiedResponse(response.headers)
    if not gzip_requested:
        return response
    body = _compressed(path, response.headers["etag"])
    headers = dict(response.headers)
    headers.pop("accept-ranges", None)
    headers.pop("content-length")
    headers["content-encoding"] = "gzip"
    return Response(body, headers=headers)


def _entry(request: Request, name: str) -> Response:
    path = _ROOT / name
    return _file(request, path, path.stat())


@router.get("/", response_class=HTMLResponse)
def home_ui(request: Request):
    if getattr(request.app.state, "setup_code", None):
        return RedirectResponse("/setup", status_code=303, headers={"Cache-Control": "no-store"})
    # Feature visibility must be checked even on a conditional GET.
    if not site_release.enabled(portal_state.USER_DB._conn(), "home"):
        return RedirectResponse("/portal#/login", status_code=303)
    return _entry(request, "home.html")


@router.get("/portal", response_class=HTMLResponse)
@router.get("/portal/", response_class=HTMLResponse)
def portal_ui(request: Request):
    if getattr(request.app.state, "setup_code", None):
        return RedirectResponse("/setup", status_code=303, headers={"Cache-Control": "no-store"})
    return _entry(request, "portal.html")


@router.get("/setup", response_class=HTMLResponse)
def setup_ui(request: Request):
    if not getattr(request.app.state, "setup_code", None):
        return RedirectResponse("/portal#/login", status_code=303, headers={"Cache-Control": "no-store"})
    return _entry(request, "portal.html")


@router.get("/mcp-guide", response_class=HTMLResponse)
def mcp_guide(request: Request):
    return _entry(request, "mcp.html")


@router.get("/portal-app.js")
def portal_app_js(request: Request):
    return _entry(request, "portal-app.js")


@router.get("/static/{name:path}")
def static_asset(name: str, request: Request):
    # StaticFiles confines real paths, including symlinks, to the static directory.
    try:
        path, stat = _STATIC.lookup_path(name)
    except ValueError as exc:  # invalid local path or a different Windows volume
        raise HTTPException(404, "not found") from exc
    if not stat or not S_ISREG(stat.st_mode):
        raise HTTPException(404, "not found")
    return _file(request, Path(path), stat)
