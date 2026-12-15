"""Resolve public GitHub plugin references; only GitHub's fixed hosts receive requests."""
import base64
import gzip
import hashlib
from http.client import HTTPException
import io
import json
import re
import tarfile
import zlib
from urllib.parse import urlsplit

from core import magpie_download as transfer, magpie_packages as pkg
from core.magpie_packages import PackageError

_RAW = "https://raw.githubusercontent.com/"
_CODE = "https://codeload.github.com/"
_SHA = re.compile(r"[0-9a-f]{40}")
_REPO = re.compile(r"[A-Za-z0-9](?:[A-Za-z0-9-]{0,37}[A-Za-z0-9])?/[A-Za-z0-9_.-]{1,100}")
_REF = re.compile(r"[A-Za-z0-9_][A-Za-z0-9._-]{0,120}")


def parse(text):
    """Keep search words out of repository URLs and never forward browser parameters."""
    value = text.strip()
    if not value or ("/" not in value and ":" not in value):
        return None
    if len(value) > 512 or any(ord(c) < 32 for c in value):
        raise PackageError("GitHub 仓库地址无效")
    if "://" in value:
        try:
            parts = urlsplit(value)
        except ValueError:
            raise PackageError("GitHub 仓库地址无效") from None
        if parts.scheme != "https" or parts.netloc.lower() not in ("github.com", "www.github.com"):
            raise PackageError("只支持 https://github.com/作者/仓库")
        value = parts.path[1:]
    else:
        value = value.removeprefix("github:").removeprefix("github.com/")
    fields = value.rstrip("/").split("/")
    repo = "/".join(fields[:2]).removesuffix(".git")
    if not _REPO.fullmatch(repo) or repo.endswith(".") or ".." in repo:
        raise PackageError("请填写公开 GitHub 仓库链接或 作者/仓库")
    if len(fields) == 2:
        return repo, "HEAD"
    if len(fields) == 4 and fields[2] in ("tree", "commit") and _REF.fullmatch(fields[3]) and ".." not in fields[3]:
        return repo, fields[3]
    raise PackageError("请使用仓库首页、分支或提交链接，插件清单应在仓库根目录")


def _revision(repo, ref):
    if _SHA.fullmatch(ref):
        return ref
    # GitHub puts the full commit in the global pax header. Read only its first
    # blocks, without consuming a search/REST quota or unpacking any source files.
    try:
        with transfer._open(_CODE + repo + "/tar.gz/" + ref) as response:
            prefix = response.read(16384)
        with gzip.GzipFile(fileobj=io.BytesIO(prefix)) as src:
            header = src.read(4096)
        with tarfile.open(fileobj=io.BytesIO(header), mode="r:") as tar:
            sha = tar.pax_headers.get("comment", "")
    except (PackageError, HTTPException) as exc:
        raise PackageError("无法读取 GitHub 公开仓库，请核对仓库、分支和网络连接") from exc
    except (OSError, tarfile.TarError, EOFError, zlib.error, ValueError):
        raise PackageError("无法读取 GitHub 归档版本") from None
    if not _SHA.fullmatch(sha):
        raise PackageError("无法确定 GitHub 提交版本")
    return sha


def identity(package, revision, raw):
    # This binds consent to a repository, immutable commit and exact manifest.
    data = package.encode() + b"\0" + revision.encode() + b"\0" + raw
    return "sha512-" + base64.b64encode(hashlib.sha512(data).digest()).decode()


def _manifest(repo, revision):
    try:
        raw = pkg._download(_RAW + repo + "/" + revision + "/package.json", 512 << 10)
    except PackageError as exc:
        raise PackageError("未能读取根目录 package.json，请核对仓库和版本，或稍后重试") from exc
    try:
        info = json.loads(raw)
    except (ValueError, RecursionError):
        raise PackageError("GitHub 插件清单不是有效的 JSON") from None
    if not isinstance(info, dict):
        raise PackageError("GitHub 插件清单无效")
    name, version = info.get("name"), info.get("version")
    if not isinstance(name, str) or len(name) > 214 or not pkg.PACKAGE.fullmatch(name):
        raise PackageError("插件清单缺少有效的 npm 包名")
    if not isinstance(version, str) or len(version) > 80 or not pkg.VERSION.fullmatch(version):
        raise PackageError("插件清单缺少有效的版本号")
    meta = info.get("magpie") or {}
    if not isinstance(meta, dict):
        raise PackageError("magpie 插件声明无效")
    meta = dict(meta)
    if isinstance(meta.get("providers"), dict):
        meta["providers"] = list(meta["providers"])
    row = pkg._plugin_entry(name, meta)
    if row["kind"] == "unknown":
        tags = info.get("keywords", [])
        if not isinstance(tags, list):
            tags = []
        if meta.get("hooks"):
            row["kind"] = "middleware"
        elif "tools" in tags or "opencode-tool" in tags or "tools-" in name:
            row["kind"] = "tools"
        elif (meta or "magpie" in name or "opencode" in name or
              any(t in tags for t in ("magpie-plugin", "opencode-plugin", "opencode-auth"))):
            row["kind"] = "provider"
        else:
            raise PackageError("此仓库未声明可识别的 Magpie 或 OpenCode 插件")
    package = "github:" + repo.lower()
    row.update(package=package, repository="https://github.com/" + repo, source="github",
               revision=revision, version=version, npm_name=name,
               summary=row["summary"] or pkg._label(info.get("description"), 300))
    return raw, info, row


def lookup(repo, ref):
    return _manifest(repo, _revision(repo, ref))[2]


def release(package, revision=None):
    parsed = parse(package)
    if not parsed or package != "github:" + parsed[0].lower():
        raise PackageError("请重新选择 GitHub 仓库")
    repo = parsed[0]
    if revision is not None and not _SHA.fullmatch(revision):
        raise PackageError("GitHub 提交编号无效")
    revision = revision or _revision(repo, "HEAD")
    raw, info, row = _manifest(repo, revision)
    kind = row["kind"]
    permissions = pkg.extension_manifest(info, kind)
    return pkg.Release(package, row["version"], identity(package, revision, raw),
                       _CODE + repo + "/tar.gz/" + revision, pkg._dependency_specs(info),
                       kind=kind, permissions=permissions, revision=revision, npm_name=info["name"])
