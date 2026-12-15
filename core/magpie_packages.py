"""Magpie discovery and immutable npm releases. No package URL or command comes from HTTP."""
import base64
from dataclasses import dataclass
import gzip
import hashlib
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
import zlib

import config
from core.magpie_download import (MIRROR, NPM, InstallProgress, PackageError,
                                  SourceUnavailable as _SourceUnavailable, download as _download)

REGISTRY = "https://raw.githubusercontent.com/magpie-community/plugins/main/registry.json"
PACKAGE = re.compile(r"(?:@[a-z0-9][a-z0-9._-]*/)?[a-z0-9][a-z0-9._-]*")
VERSION = re.compile(r"\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?")
_RELEASE_LIMIT = 12 << 20
_CATALOG_LOCK = threading.Lock()
_cache = (0, [])
_last_archive = None


def _document(url):
    try:
        data = json.loads(_download(url, 8 << 20))
    except (json.JSONDecodeError, UnicodeError, RecursionError):
        raise PackageError("插件源未返回有效的 JSON") from None
    if not isinstance(data, dict):
        raise PackageError("插件源格式无效")
    return data


# 目录可检索的类型和当前可安装的供应商分开，查询不会授予安装资格。
_EXTENSION_KINDS = ("page", "middleware", "tools", "agent")
# Only this reviewed release has a page service adapter.
FINGERPRINT = "magpie-fingerprint-lab"
FINGERPRINT_VERSION = "0.1.4"
FINGERPRINT_TITLE = "模型指纹检测"
FINGERPRINT_DESCRIPTION = "检测模型指纹，查看检测记录、信任看板和趋势。"
FINGERPRINT_INTEGRITY = "sha512-Udzvw6Fk601fA2Mr/eFR233THe6mvSL/r5xXu8maf68afSOP61u9HqJRMjquVdY+dVLZ70eDfXMh7oiXkX+/sA=="


def _label(value, limit):
    if isinstance(value, dict):
        value = value.get("zh") or value.get("en")
    return value.strip()[:limit] if isinstance(value, str) else ""


def _plugin_entry(package, metadata):
    providers = metadata.get("providers")
    ids = [s[:80] for s in providers[:24] if isinstance(s, str) and s] if isinstance(providers, list) else []
    kind = metadata.get("kind")
    if ids:
        kind = "provider"
    elif kind not in _EXTENSION_KINDS:
        kind = next((k for k in _EXTENSION_KINDS if metadata.get(k)), "unknown")
    # 浏览器仅从站内加载已随版本发布的品牌资源。
    icon = metadata.get("icon")
    return {"package": package, "name": _label(metadata.get("name"), 96) or package,
            "page_supported": kind == "page" and package == FINGERPRINT,
            "providers": ids, "kind": kind, "summary": _label(metadata.get("summary"), 300),
            "icon": icon if isinstance(icon, str) and re.fullmatch("[a-z0-9-]{1,64}", icon) else ""}


def _catalog(url=REGISTRY):
    plugins = _document(url).get("plugins")
    if not isinstance(plugins, list):
        raise PackageError("插件目录格式已改变")
    out = {}
    for item in plugins:
        if not isinstance(item, dict):
            continue
        name = item.get("package")
        if not isinstance(name, str) or len(name) > 214 or not PACKAGE.fullmatch(name):
            continue
        row = _plugin_entry(name, item)
        if row["kind"] != "unknown":
            out[name] = row
    if not out:
        raise PackageError("目录暂无可识别的插件")
    return list(out.values())


def catalog(refresh=False, *, include_extensions=False, db=None):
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
    result = {item["package"]: item for item in items
              if include_extensions or item["kind"] == "provider"}
    from core.magpie_discovery import extra
    additional, errors = extra(db, refresh)
    for row in additional:
        if include_extensions or row["kind"] == "provider":
            result.setdefault(row["package"], row)
    error = "，".join(e for e in [error, *errors] if e)
    # The community directory can omit standalone pages. Offer the reviewed version
    # by name even then. Preview and install still check npm independently.
    if include_extensions:
        result[FINGERPRINT] = {**_plugin_entry(FINGERPRINT, {
            "name": FINGERPRINT_TITLE, "kind": "page", "summary": FINGERPRINT_DESCRIPTION,
            "icon": "fingerprint"}), "version": FINGERPRINT_VERSION}
    for name in config.env_list("MAGPIE_PACKAGES"):
        if len(name) <= 214 and PACKAGE.fullmatch(name):
            result.setdefault(name, _plugin_entry(name, {"summary": "本站配置的 npm 包"}))
    return list(result.values()), error


def _check_name(name):
    if len(name) > 214 or not PACKAGE.fullmatch(name):
        raise PackageError("请输入完整的 npm 包名，不能使用 URL 或文件路径")


def _validate_name(name, db=None):
    _check_name(name)
    if not name.startswith("@magpie-community/") and name not in config.env_list("MAGPIE_PACKAGES"):
        entries, error = catalog(include_extensions=True, db=db)
        if not any(entry["package"] == name for entry in entries):
            raise PackageError(error or "该包不在插件目录或本站允许列表中")


def _supported_page(info):
    meta = info.get("magpie")
    page = meta.get("page") if isinstance(meta, dict) else None
    dist = info.get("dist")
    return (info.get("name") == FINGERPRINT and info.get("version") == FINGERPRINT_VERSION
            and isinstance(dist, dict) and dist.get("integrity") == FINGERPRINT_INTEGRITY
            and isinstance(page, dict) and page.get("file") == "page/index.html"
            and isinstance(page.get("service"), dict) and not meta.get("permissions")
            and not meta.get("providers") and not info.get("dependencies"))


def _npm_entry(package, info):
    meta = info.get("magpie")
    item = _plugin_entry(package, meta if isinstance(meta, dict) else {})
    if item["page_supported"] and not _supported_page(info):
        item["page_supported"] = False
        item["blocked"] = f"当前支持 {package}@{FINGERPRINT_VERSION}，请核对版本与发布包。"
    if not item["summary"]:
        item["summary"] = _label(info.get("description"), 300)
    return item


def _metadata_version(package, version, *, single=False):
    try:
        if single:
            try:
                return _document(NPM + package.replace("/", "%2f") + "/" + (version or "latest"))
            except _SourceUnavailable:
                pass
        return _published_version(package, version)
    except PackageError as original:
        if not package.startswith("@magpie-community/"):
            raise
        from core.magpie_discovery import community
        try:
            return community(package, version)
        except PackageError:
            raise original from None


def lookup(package, version=None, *, db=None):
    """只读取指定包单个版本的公开元数据，不下载压缩包、不运行插件。"""
    _check_name(package)
    if version is not None and not VERSION.fullmatch(version):
        raise PackageError("请输入完整的 npm 版本号")
    info = _metadata_version(package, version, single=True)
    actual = info.get("version")
    if (info.get("name") != package or not isinstance(actual, str) or not VERSION.fullmatch(actual)
            or (version is not None and actual != version)):
        raise PackageError("npm 包名或版本与查询不符")
    item = _npm_entry(package, info)
    item["version"] = actual
    if package == FINGERPRINT and not item["page_supported"]:
        item["blocked"] = f"该页面仅支持已核对的 {FINGERPRINT_VERSION} 版本"
    elif package != FINGERPRINT and (db is not None or item["kind"] not in _EXTENSION_KINDS):
        try:
            _validate_name(package, db)
            if db is not None:
                rows, _ = catalog(include_extensions=True, db=db)
                listed = next((row for row in rows if row["package"] == package), None)
                if listed and listed["kind"] != "unknown":
                    item["kind"] = listed["kind"]
                if item["kind"] in _EXTENSION_KINDS:
                    if not listed:
                        raise PackageError("该扩展未加入受信任目录")
                    extension_manifest(info, item["kind"])
        except PackageError as exc:
            item["blocked"] = str(exc)
    return item


@dataclass(frozen=True)
class Release:
    package: str
    version: str
    integrity: str
    url: str
    dependencies: tuple
    page: bool = False
    kind: str = "provider"
    permissions: tuple = ()
    community: bool = False
    revision: str = ""
    npm_name: str = ""

    @property
    def origin(self):
        if self.revision:
            return {"repository": "https://github.com/" + self.package.removeprefix("github:"),
                    "revision": self.revision, "npm_name": self.npm_name}
        return {}

    def download(self, progress=None):
        global _last_archive
        progress = progress or InstallProgress(self.package, self.version)
        if self.revision:
            # Pinned repository, commit and package.json are verified during extraction.
            return _download(self.url, _RELEASE_LIMIT, progress)
        # Keep at most one verified npm tarball (up to 12 MiB). A retry after
        # a failed Bun install can use it without downloading the same bytes.
        cached = _last_archive
        if cached and cached[0] > time.monotonic() and cached[1] == self:
            progress.stage("cached")
            return cached[2]
        sources = [self.url]
        if progress.mirror and not self.community:
            sources.insert(0, MIRROR + self.url.removeprefix(NPM))
        for source in sources:
            try:
                data = _download(source, _RELEASE_LIMIT, progress)
                progress.stage("verify")
                if "sha512-" + base64.b64encode(hashlib.sha512(data).digest()).decode() != self.integrity:
                    raise PackageError("npm 包完整性校验失败，未安装")
                _last_archive = (time.monotonic() + 600, self, data)
                return data
            except PackageError:
                if source == self.url:
                    raise


def _dependency_specs(info):
    dependencies = info.get("dependencies", {})
    if (not isinstance(dependencies, dict) or len(dependencies) > 64 or
            any(not PACKAGE.fullmatch(name) or not isinstance(spec, str) or
                not re.fullmatch(r"[0-9a-zA-Z*.^~|<>= +_-]{1,100}", spec)
                for name, spec in dependencies.items())):
        raise PackageError("插件依赖包含不支持的来源，仅支持 npm 版本范围")
    return tuple(sorted(dependencies.items()))


def _published_version(package, version):
    data = _document(NPM + package.replace("/", "%2f"))
    tags, versions = data.get("dist-tags"), data.get("versions")
    if version is None and isinstance(tags, dict):
        version = tags.get("latest")
    if not isinstance(version, str) or not VERSION.fullmatch(version):
        raise PackageError("无法确定 npm 精确版本")
    info = versions.get(version) if isinstance(versions, dict) else None
    if not isinstance(info, dict) or info.get("name") != package or info.get("version") != version:
        raise PackageError("npm 包名或版本与所选版本不符")
    return info


def extension_manifest(info, kind):
    meta = info.get("magpie") or {}
    if not isinstance(meta, dict):
        raise PackageError("扩展清单无效")
    permissions = meta.get("permissions", [])
    if not isinstance(permissions, list) or not all(isinstance(p, str) and len(p) <= 96 for p in permissions):
        raise PackageError("权限声明无效")
    if kind == "page":
        page = meta.get("page")
        if not isinstance(page, dict) or not isinstance(page.get("file"), str):
            raise PackageError("页面入口无效")
        if page.get("service"):
            raise PackageError("该页面依赖独立后台服务，需专用适配器")
        unsupported = set(permissions) - {"usage:summary"}
        if unsupported:
            raise PackageError("当前页面未开放权限 " + ", ".join(sorted(unsupported)))
    return tuple(permissions)


def release(package, version=None, db=None):
    page = package == FINGERPRINT
    if page:
        version = version or FINGERPRINT_VERSION
        if version != FINGERPRINT_VERSION:
            raise PackageError(f"当前页面运行环境仅支持 {package}@{FINGERPRINT_VERSION}")
    else:
        _validate_name(package, db)
    try:
        info = _metadata_version(package, version)
    except _SourceUnavailable:
        if not page:
            raise
        info = _document(NPM + package + "/" + version)
    if page and not _supported_page(info):
        raise PackageError("模型指纹检测的版本、权限或 npm 校验值与受支持的发布包不符")
    version = info["version"]
    kind, permissions = "provider", ()
    if not page:
        rows, _ = catalog(include_extensions=True, db=db)
        listed = next((row["kind"] for row in rows if row["package"] == package), None)
        actual = _npm_entry(package, info)["kind"]
        if listed in _EXTENSION_KINDS:
            kind = listed
        elif actual in _EXTENSION_KINDS:
            if listed != "unknown":
                raise PackageError("此扩展需要其他运行环境，无法作为对话供应商安装")
            kind = actual
        if kind in _EXTENSION_KINDS:
            permissions = extension_manifest(info, kind)
    dist = info["dist"] if isinstance(info.get("dist"), dict) else {}
    url = NPM + package + "/-/" + package.split("/")[-1] + "-" + version + ".tgz"
    community = package.startswith("@magpie-community/") and dist.get("tarball") == (
        "https://raw.githubusercontent.com/magpie-community/plugins/dist/tgz/magpie-community-"
        + package.split("/")[1] + "-" + version + ".tgz")
    if community:
        url = dist["tarball"]
    integrity = dist.get("integrity") or ""
    if (dist.get("tarball") != url or not isinstance(integrity, str)
            or not re.fullmatch(r"sha512-[A-Za-z0-9+/]{86}==", integrity)):
        raise PackageError("仅支持 npm 官方源带 SHA-512 校验的发布包")
    return Release(package, version, integrity, url, _dependency_specs(info), page, kind, permissions, community)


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


def _bun_add(tool, root, release_info, archive, progress):
    # Bun installs the exact tarball we measured and verified. Never run a package's
    # install hooks or let its .npmrc configure the parent workspace.
    work = root.parent / "installer"
    work.mkdir()
    manifest = {"private": True}
    if release_info.revision:
        # Resolve only the reviewed dependency list outside the source tree.
        manifest["dependencies"] = dict(release_info.dependencies)
    else:
        (work / "plugin.tgz").write_bytes(archive)
    (work / "package.json").write_text(json.dumps(manifest), "utf-8")
    env = {k: os.environ[k] for k in ("SYSTEMROOT", "WINDIR", "TMP", "TEMP") if k in os.environ}
    env.update(HOME=str(work), USERPROFILE=str(work), BUN_INSTALL_CACHE_DIR=str(work / ".cache"),
               BUN_INSTALL_GLOBAL_DIR=str(work / ".global"))
    progress.stage("dependencies" if release_info.dependencies else "install")
    try:
        action = "install" if release_info.revision else "add"
        targets = [] if release_info.revision else ["./plugin.tgz"]
        subprocess.run([tool, action, "--ignore-scripts", "--production", "--no-progress",
                        "--backend=copyfile", "--linker=hoisted", "--registry=" + NPM, *targets],
                       cwd=work, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                       check=True, timeout=90, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
    except (OSError, subprocess.SubprocessError):
        raise PackageError("Bun 安装失败，请检查运行依赖和 npm 连接") from None
    modules = work / "node_modules"
    if release_info.revision:
        if not modules.is_dir() or modules.resolve() != modules:
            raise PackageError("未能为 GitHub 插件安装运行依赖")
        modules.rename(root / "node_modules")
        return
    installed = modules / release_info.package
    if (not installed.is_dir() or installed.resolve() != installed or modules.resolve() != modules
            or not installed.is_relative_to(work) or root.resolve() != root):
        raise PackageError("Bun 未生成预期的插件目录")
    installed.rename(root / "package")
    modules.rename(root / "node_modules")


def _extract(archive, root, prefix="package", revision=""):
    total = 0
    manifest = None
    # Bound the whole expansion, including metadata and padding outside file bodies.
    with gzip.GzipFile(fileobj=io.BytesIO(archive)) as stream:
        unpacked = stream.read((48 << 20) + 1)
    if len(unpacked) > (48 << 20):
        raise PackageError("插件压缩包展开后超过 48 MiB")
    with tarfile.open(fileobj=io.BytesIO(unpacked), mode="r:") as tar:
        if revision and tar.pax_headers.get("comment") != revision:
            raise PackageError("GitHub 归档的提交版本与确认信息不一致")
        for index, member in enumerate(tar):
            if index >= 2048:
                raise PackageError("插件文件数量超限")
            pieces = member.name.rstrip("/").split("/")
            if revision and any(part.lower() in (".git", "node_modules") for part in pieces[1:]):
                raise PackageError("GitHub 插件包含不允许的仓库或依赖目录")
            if ((pieces[0].lower() if revision else pieces[0]) != prefix or any(not part or part in (".", "..") or "\\" in part or ":" in part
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
            if pieces[1:] == ["package.json"]:
                if manifest is not None:
                    raise PackageError("插件清单重复")
                manifest = tar.extractfile(member).read()
            if root is None:
                continue
            target = root.joinpath("package", *pieces[1:])
            target.parent.mkdir(parents=True, exist_ok=True)
            with target.open("xb") as output:
                shutil.copyfileobj(tar.extractfile(member), output)
    return manifest


def prepare(release_info, root, progress=None):
    progress = progress or InstallProgress(release_info.package, release_info.version)
    tool = bun()
    if release_info.dependencies and not tool:
        raise PackageError("此插件带运行依赖，请先在服务端安装 Bun")
    archive = release_info.download(progress)
    progress.stage("unpack")
    try:
        if release_info.revision:
            from core.magpie_github import identity
            prefix = release_info.package.split("/")[1] + "-" + release_info.revision
            raw = _extract(archive, root, prefix, release_info.revision)
            if not raw or identity(release_info.package, release_info.revision, raw) != release_info.integrity:
                raise PackageError("GitHub 插件清单与确认信息不一致")
        else:
            raw = _extract(archive, None if tool else root, FINGERPRINT if release_info.page else "package")
        manifest = json.loads(raw or b"")
    except (OSError, tarfile.TarError, EOFError, UnicodeError, json.JSONDecodeError, RecursionError, zlib.error):
        raise PackageError("无法读取插件压缩包或 package.json") from None
    if (not isinstance(manifest, dict) or manifest.get("name") != (release_info.npm_name or release_info.package)
            or manifest.get("version") != release_info.version):
        raise PackageError("插件清单与发布版本不匹配")
    if _dependency_specs(manifest) != release_info.dependencies:
        raise PackageError("插件依赖与预览不一致，请刷新后重新核对")
    if (release_info.kind in _EXTENSION_KINDS
            and extension_manifest(manifest, release_info.kind) != release_info.permissions):
        raise PackageError("扩展权限与安装预览不一致")
    if release_info.page and not _supported_page({**manifest, "dist": {"integrity": release_info.integrity}}):
        raise PackageError("页面插件清单与预览不一致")
    if tool and (not release_info.revision or release_info.dependencies):
        _bun_add(tool, root, release_info, archive, progress)
        if (root / "package" / "package.json").read_bytes() != raw:
            raise PackageError("Bun 安装的插件清单与下载包不一致")
