"""Bridge inspected Magpie npm packages to the existing installed-provider lifecycle."""
from dataclasses import dataclass
from functools import partial
import hashlib
from pathlib import Path
import re
import tempfile
import threading
import time
from uuid import uuid4

from adapters.openai_compat import UpstreamError
from core import magpie_packages as packages, magpie_pages, model_catalog, provider_plugins as plugins
from core.magpie_packages import PackageError
from core.provider_host import ProviderHost

_RUNNER = Path(__file__).with_name("magpie_worker.mjs")
_MANIFEST = "magpie_packages"
_INSTALLING = threading.Lock()
_active = None
_previewed = None


def installation(db, user_id):
    active = _active
    if active and active[:2] == (db.path, user_id):
        return active[2].snapshot()
    return None


def _store(db):
    path = Path(db.path).resolve()
    return path.with_name(path.name + ".magpie")


def _launch(root, remote, script):
    if root.resolve() != root or not script.is_file() or not _RUNNER.is_file():
        raise UpstreamError(503, "喜鹊插件文件缺失，请重新安装")
    try:
        node = packages.node()
    except PackageError as exc:
        raise UpstreamError(503, str(exc)) from exc
    return [node, "--permission", "--no-warnings", "--experimental-transform-types", "--max-old-space-size=256",
            "--allow-fs-read=" + str(root), "--allow-fs-read=" + str(_RUNNER),
            str(_RUNNER), str(root), remote]


def _host(root, remote=""):
    return ProviderHost(root / "package" / "package.json", launch=partial(_launch, root, remote))


def _inspect(root):
    host = _host(root)
    host.configure(True)
    try:
        info = host.call({"operation": "inspect", "timeout": 12})
    except UpstreamError as exc:
        raise PackageError("加载插件失败，请检查插件入口、依赖及 Node.js 兼容性") from exc
    finally:
        host.configure(False)
    if not isinstance(info, dict) or not isinstance(info.get("providers"), list):
        raise PackageError("插件检查未返回有效的供应商信息")
    if not info["providers"]:
        reasons = {"login": "插件需要浏览器登录、OAuth 或自定义授权，当前只支持直接填写 API Key",
                   "protocol": "此插件要求专用协议或原始请求透传，当前兼容层仅支持 Chat Completions",
                   "load": "插件初始化失败，请检查宿主依赖及 Node.js 兼容性"}
        raise PackageError(reasons.get(info.get("reason"), "未找到兼容的 OpenCode 供应商入口"))
    return info["providers"]


def _id(package, remote):
    return "mp-" + hashlib.sha256((package + "/" + remote).encode()).hexdigest()[:24]


def _metadata(package, providers):
    result = {}
    for data in providers[:32]:
        if not isinstance(data, dict):
            continue
        remote = data.get("id")
        if not isinstance(remote, str) or not re.fullmatch(r"[A-Za-z0-9_.-]{1,100}", remote):
            continue
        try:
            url = plugins.endpoint(str(data["base_url"])) if data.get("base_url") else ""
        except ValueError:
            continue
        models = data.get("models")
        limit = data.get("concurrency")
        result[_id(package, remote)] = {
            "remote": remote, "name": str(data.get("name") or remote)[:80], "base_url": url,
            "custom_url": bool(data.get("custom_url")),
            "models": [m for m in models if valid_model(m)][:500] if isinstance(models, list) else [],
            "concurrency": limit if type(limit) is int and 0 < limit <= 1000 else 0}
    if not result:
        raise PackageError("插件没有可用的供应商 ID 或安全的上游地址")
    return result


def valid_model(name):
    return (isinstance(name, str) and 0 < len(name) <= 256 and name.isprintable()
            and not any(c.isspace() or c in ",*" for c in name))


@dataclass(frozen=True)
class MagpieProvider(plugins.Provider):
    package: str
    remote: str
    models: tuple
    concurrency: int
    integrity: str
    custom_url: bool

    def accepts(self, base):
        return self.custom_url or not self.base_url or self.base_url == base

    def state(self, db):
        state = super().state(db)
        state["missing"] = not self.host.script.is_file()
        state["enabled"] = state["enabled"] and not state["missing"]
        return state

    def change(self, db, action):
        if action in ("install", "upgrade"):
            raise PackageError("请在喜鹊目录中核对 npm 包及版本后安装")
        if action == "enable":
            packages.node()
        super().change(db, action)

    def describe(self, db):
        return {**super().describe(db), "package": self.package, "remote": self.remote,
                "models": self.models, "concurrency": self.concurrency, "integrity": self.integrity}


def mounted(db, existing, restart):
    result = {}
    for package, record in (db.get_setting(_MANIFEST) or {}).items():
        if not re.fullmatch("[a-f0-9]{32}", record["bundle"]):
            continue
        root = _store(db) / record["bundle"]
        for uid, row in record["providers"].items():
            if uid != _id(package, row["remote"]):
                continue
            old = existing.get(uid)
            if not restart and old and old.host.script.parent.parent == root:
                result[uid] = old
                continue
            result[uid] = MagpieProvider(
                uid, row["name"], record["version"], row["base_url"], "/chat/completions",
                "通过喜鹊兼容层调用 " + row["name"] + "，使用渠道的 API Key。",
                _host(root, row["remote"]), package, row["remote"], tuple(row["models"]),
                row["concurrency"], record["integrity"], row.get("custom_url", False))
    return result


def preview(db, package, version=None):
    global _previewed
    packages.node()
    release = packages.release(package, version)
    prior = magpie_pages.record(db) if release.page else (db.get_setting(_MANIFEST) or {}).get(package, {})
    if release.page and prior.get("enabled"):
        raise PackageError("请先停用模型指纹检测，再重新安装")
    if release.dependencies and not packages.bun():
        raise PackageError("该插件有运行依赖，需要在服务端安装 Bun")
    # Only reuse the exact immutable release the admin just reviewed. State checks
    # below and digest verification against the downloaded bytes are never skipped.
    _previewed = (time.monotonic() + 120, release, db.path)
    return {"package": package, "version": release.version, "integrity": release.integrity,
            "kind": "page" if release.page else "provider",
            "dependencies": [f"{name}@{spec}" for name, spec in release.dependencies],
            "previous": prior.get("integrity"),
            "previous_version": prior.get("version")}


def _check_previous(db, manifest, package, previous):
    prior = manifest.get(package) or {}
    if prior.get("integrity") != previous:
        raise PackageError("安装版本已变化，请重新核对")
    old = set(prior.get("providers", {}))
    if any(plugins.PROVIDERS[uid].state(db)["enabled"] for uid in old):
        raise PackageError("请先停用这个包的所有供应商，再更新版本")
    return old


def _publish(db, release, previous, providers, root):
    with model_catalog.write_lock:
        manifest = db.get_setting(_MANIFEST) or {}
        old = _check_previous(db, manifest, release.package, previous)
        bound = [row for row in db.list_channels() if row["type"] in old] if old else []
        for channel in bound:
            uid, base = channel["type"], channel["base_url"]
            if uid not in providers or (not providers[uid]["custom_url"] and providers[uid]["base_url"]
                                        and providers[uid]["base_url"] != base):
                raise PackageError("新版本变更了已绑定的供应商或上游地址，已保留原版本")
        # Always publish the freshly verified files, even for same-version repairs.
        # A retiring process can finish its requests against its original directory.
        store = _store(db)
        destination = store / uuid4().hex
        if (root.resolve().parent.parent != store or destination.resolve().parent != store
                or destination.exists() or destination.is_symlink()):
            raise PackageError("插件安装目录无效")
        root.rename(destination)
        manifest[release.package] = {"version": release.version, "integrity": release.integrity,
                                     "providers": providers, "bundle": destination.name}
        with db._conn() as conn:
            db.set_setting(_MANIFEST, manifest, transaction=conn)
            for uid in old - providers.keys():
                conn.execute("DELETE FROM settings WHERE key=?", (plugins.PROVIDERS[uid].setting,))
            for uid in providers:
                db.set_setting("provider_plugin." + uid, {"version": release.version, "enabled": False},
                               transaction=conn)
        plugins.restore(db, sync=True)
        if bound:
            from core import channels
            channels.reload(db)
        return [plugins.PROVIDERS[uid].describe(db) for uid in providers]


def install(db, package, version, integrity, previous, *, user_id=None, mirror=False):
    global _active
    if not _INSTALLING.acquire(blocking=False):
        raise PackageError("已有插件正在安装，请稍后再试")
    try:
        progress = packages.InstallProgress(package, version, mirror)
        _active = (db.path, user_id, progress)
        if package != packages.FINGERPRINT:
            with model_catalog.write_lock:
                _check_previous(db, db.get_setting(_MANIFEST) or {}, package, previous)
        packages.node()
        cached = _previewed
        if (cached and cached[0] > time.monotonic() and cached[2] == db.path and cached[1].package == package
                and cached[1].version == version and cached[1].integrity == integrity):
            release = cached[1]
        else:
            release = packages.release(package, version)
        if integrity != release.integrity:
            raise PackageError("安装包与确认的校验值不一致，请重新核对")
        store = _store(db)
        if store.resolve() != store:
            raise PackageError("插件目录不能是符号链接")
        store.mkdir(mode=0o700, parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=store, prefix="install-") as temp:
            root = Path(temp) / "runtime"
            root.mkdir()
            packages.prepare(release, root, progress)
            if release.page:
                progress.stage("publish")
                return [magpie_pages.publish(db, release, previous, root)]
            progress.stage("inspect")
            providers = _metadata(package, _inspect(root))
            progress.stage("publish")
            return _publish(db, release, previous, providers, root)
    except OSError as exc:
        raise PackageError("无法读取或保存插件，请检查插件目录权限和可用空间") from exc
    finally:
        _active = None
        _INSTALLING.release()
