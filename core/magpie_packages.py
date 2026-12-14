"""Magpie discovery and immutable npm releases. No package URL or command comes from HTTP."""
import base64
from dataclasses import dataclass
import gzip
import hashlib
from http.client import HTTPException
import io
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tarfile
import threading
import time
import urllib.error
import urllib.request
import zlib

import config

REGISTRY = "https://raw.githubusercontent.com/magpie-community/plugins/main/registry.json"
NPM = "https://registry.npmjs.org/"
PACKAGE = re.compile(r"(?:@[a-z0-9][a-z0-9._-]*/)?[a-z0-9][a-z0-9._-]*")
VERSION = re.compile(r"\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?")
_RELEASE_LIMIT = 12 << 20
_CATALOG_LOCK = threading.Lock()
_cache = (0, [])


class PackageError(ValueError):
    pass


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, _fp, code, msg, headers, _newurl):
        raise PackageError("插件源发生重定向，已停止下载")


def _download(url, limit):
    try:
        req = urllib.request.Request(url, headers={"User-Agent": "bit-api/plugin-market"})
        with urllib.request.build_opener(_NoRedirect()).open(req, timeout=15) as response:
            data = response.read(limit + 1)
    except urllib.error.HTTPError as exc:
        exc.close()
        if exc.code == 404:
            raise PackageError("未找到对应的 npm 包或版本，请核对包名或稍后再试") from None
        raise PackageError(f"插件源暂不可用（HTTP {exc.code}）") from None
    except (OSError, HTTPException):
        raise PackageError("连接插件源失败，请检查服务端网络后重试") from None
    if len(data) > limit:
        raise PackageError("插件源返回的数据超过大小限制")
    return data


def _document(url):
    try:
        data = json.loads(_download(url, 8 << 20))
    except (json.JSONDecodeError, UnicodeError, RecursionError):
        raise PackageError("插件源未返回有效的 JSON") from None
    if not isinstance(data, dict):
        raise PackageError("插件源格式无效")
    return data


def _catalog():
    plugins = _document(REGISTRY).get("plugins")
    if not isinstance(plugins, list):
        raise PackageError("喜鹊社区目录格式已改变")
    out = {}
    for item in plugins:
        if not isinstance(item, dict):
            continue
        name = item.get("package")
        ids = item.get("providers")
        if (not isinstance(name, str) or not PACKAGE.fullmatch(name) or len(name) > 214
                or not isinstance(ids, list) or not ids):
            continue
        summary = item.get("summary") or {}
        description = summary.get("zh") or summary.get("en") if isinstance(summary, dict) else summary
        out[name] = {"package": name, "name": str(item.get("name") or name)[:96],
                     "providers": [s[:80] for s in ids[:24] if isinstance(s, str)],
                     "summary": str(description or "")[:300]}
    if not out:
        raise PackageError("社区目录暂无可识别的供应商插件")
    return list(out.values())


def catalog(refresh=False):
    global _cache
    error = ""
    with _CATALOG_LOCK:
        until, items = _cache
        if refresh or time.monotonic() >= until:
            try:
                items = _catalog()
                _cache = (time.monotonic() + 900, items)
            except PackageError as exc:
                error = str(exc)
    result = {item["package"]: item for item in items}
    for name in config.env_list("MAGPIE_PACKAGES"):
        if PACKAGE.fullmatch(name):
            result.setdefault(name, {"package": name, "name": name, "providers": [], "summary": "本站配置的 npm 包"})
    return list(result.values()), error


def _validate_name(name):
    if len(name) > 214 or not PACKAGE.fullmatch(name):
        raise PackageError("请输入完整的 npm 包名，不能使用 URL 或文件路径")
    if not name.startswith("@magpie-community/") and name not in config.env_list("MAGPIE_PACKAGES"):
        entries, error = catalog()
        if not any(entry["package"] == name for entry in entries):
            raise PackageError(error or "该包不在插件目录或本站允许列表中")


@dataclass(frozen=True)
class Release:
    package: str
    version: str
    integrity: str
    url: str
    dependencies: tuple

    def download(self):
        data = _download(self.url, _RELEASE_LIMIT)
        if "sha512-" + base64.b64encode(hashlib.sha512(data).digest()).decode() != self.integrity:
            raise PackageError("npm 包完整性校验失败，未安装")
        return data


def _dependency_specs(info):
    dependencies = info.get("dependencies", {})
    if (not isinstance(dependencies, dict) or len(dependencies) > 64 or
            any(not PACKAGE.fullmatch(name) or not isinstance(spec, str) or
                not re.fullmatch(r"[0-9a-zA-Z*.^~|<>= +_-]{1,100}", spec)
                for name, spec in dependencies.items())):
        raise PackageError("插件依赖包含不支持的来源，仅支持 npm 版本范围")
    return tuple(sorted(dependencies.items()))


def release(package, version=None):
    _validate_name(package)
    data = _document(NPM + package.replace("/", "%2f"))
    tags, versions = data.get("dist-tags"), data.get("versions")
    if version is None and isinstance(tags, dict):
        version = tags.get("latest")
    if not isinstance(version, str) or not VERSION.fullmatch(version):
        raise PackageError("无法确定 npm 精确版本")
    info = versions.get(version) if isinstance(versions, dict) else None
    if not isinstance(info, dict) or info.get("name") != package or info.get("version") != version:
        raise PackageError("npm 包名或版本与所选版本不符")
    dist = info["dist"] if isinstance(info.get("dist"), dict) else {}
    url = NPM + package + "/-/" + package.split("/")[-1] + "-" + version + ".tgz"
    integrity = dist.get("integrity") or ""
    if (dist.get("tarball") != url or not isinstance(integrity, str)
            or not re.fullmatch(r"sha512-[A-Za-z0-9+/]{86}==", integrity)):
        raise PackageError("仅支持 npm 官方源带 SHA-512 校验的发布包")
    return Release(package, version, integrity, url, _dependency_specs(info))


def node():
    binary = shutil.which("node.exe" if os.name == "nt" else "node")
    if not binary:
        raise PackageError("服务端缺少 Node.js 24，无法启动喜鹊兼容层")
    try:
        version = subprocess.check_output([binary, "--version"], timeout=4, stderr=subprocess.DEVNULL,
                                          creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        if not version.startswith(b"v24."):
            raise PackageError("喜鹊兼容层需要 Node.js 24")
    except (OSError, subprocess.SubprocessError):
        raise PackageError("无法启动 Node.js 24，请检查服务端运行环境") from None
    return binary


def bun():
    return shutil.which("bun.exe" if os.name == "nt" else "bun")


def _dependencies(root, dependencies):
    if not dependencies:
        return
    tool = bun()
    if not tool:
        raise PackageError("此插件带运行依赖，请先在服务端安装 Bun")
    # Never run bun in a package-controlled project. Only copy its production dependency list.
    (root / "package.json").write_text(json.dumps({"private": True, "dependencies": dependencies}), "utf-8")
    env = {k: os.environ[k] for k in ("SYSTEMROOT", "WINDIR", "TMP", "TEMP") if k in os.environ}
    env.update(HOME=str(root.parent), USERPROFILE=str(root.parent), BUN_INSTALL_CACHE_DIR=str(root.parent / ".cache"),
               BUN_INSTALL_REGISTRY=NPM, BUN_INSTALL_GLOBAL_DIR=str(root.parent / ".global"))
    try:
        subprocess.run([tool, "install", "--production", "--ignore-scripts", "--no-progress",
                        "--backend=copyfile", "--linker=hoisted"], cwd=root, env=env,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True, timeout=90,
                       creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
    except (OSError, subprocess.SubprocessError):
        raise PackageError("Bun 安装运行依赖失败，请检查依赖版本与 npm 连接") from None


def _extract(archive, root):
    total = 0
    # Bound the whole expansion, including metadata and padding outside file bodies.
    with gzip.GzipFile(fileobj=io.BytesIO(archive)) as stream:
        unpacked = stream.read((48 << 20) + 1)
    if len(unpacked) > (48 << 20):
        raise PackageError("插件压缩包展开后超过 48 MiB")
    with tarfile.open(fileobj=io.BytesIO(unpacked), mode="r:") as tar:
        for index, member in enumerate(tar):
            if index >= 2048:
                raise PackageError("插件文件数量超限")
            pieces = member.name.rstrip("/").split("/")
            if (pieces[0] != "package" or any(not part or part in (".", "..") or "\\" in part or ":" in part
                    or part.endswith((" ", ".")) or Path(part).is_reserved() for part in pieces)
                    or len(pieces) > 32 or len(member.name) > 512):
                raise PackageError("插件包含非法文件路径")
            if member.isdir():
                continue
            if not member.isfile() or member.issparse() or len(pieces) < 2 or member.size < 0:
                raise PackageError("插件包含链接、设备或特殊文件")
            total += member.size
            if total > 40 << 20:
                raise PackageError("插件解压后体积超过 40 MiB")
            target = root.joinpath(*pieces)
            target.parent.mkdir(parents=True, exist_ok=True)
            with target.open("xb") as output:
                shutil.copyfileobj(tar.extractfile(member), output)


def prepare(release_info, root):
    archive = release_info.download()
    try:
        _extract(archive, root)
        manifest = json.loads((root / "package" / "package.json").read_text("utf-8"))
    except (OSError, tarfile.TarError, EOFError, UnicodeError, json.JSONDecodeError, RecursionError, zlib.error):
        raise PackageError("无法读取插件压缩包或 package.json") from None
    if (not isinstance(manifest, dict) or manifest.get("name") != release_info.package
            or manifest.get("version") != release_info.version):
        raise PackageError("插件清单与 npm 版本不匹配")
    if _dependency_specs(manifest) != release_info.dependencies:
        raise PackageError("插件依赖与预览不一致，请刷新后重新核对")
    _dependencies(root, dict(release_info.dependencies))
