"""Bridge inspected npm and GitHub packages to the installed-provider lifecycle."""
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
from core import adapter, magpie_packages as packages, magpie_pages, model_catalog, provider_plugins as plugins
from core.magpie_packages import PackageError
from core import magpie_extensions as extensions
from core.provider_host import ProviderHost

_RUNNER = Path(__file__).with_name("magpie_worker.mjs")
_LOGIN = _RUNNER.with_name("magpie_login.mjs")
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


def _launch(root, remote, profile, script):
    if root.resolve() != root or not script.is_file() or not _RUNNER.is_file():
        raise UpstreamError(503, "喜鹊插件文件缺失，请重新安装")
    try:
        node = packages.node()
    except PackageError as exc:
        raise UpstreamError(503, str(exc)) from exc
    flags, home = [], []
    if profile:
        cache = root / ("profile-" + hashlib.sha256(remote.encode()).hexdigest()[:24])
        if cache.is_symlink() or cache.resolve() != cache:
            raise UpstreamError(503, "插件缓存目录无效")
        cache.mkdir(mode=0o700, exist_ok=True)
        flags = ["--allow-fs-write=" + str(cache)]
        home = [str(cache)]
    return [node, "--permission", "--no-warnings", "--experimental-transform-types", "--max-old-space-size=256",
            "--allow-fs-read=" + str(root), "--allow-fs-read=" + str(_RUNNER),
            "--allow-fs-read=" + str(_LOGIN), *flags, str(_RUNNER), str(root), remote, *home]


def _host(root, remote="", profile=False):
    return ProviderHost(root / "package" / "package.json", launch=partial(_launch, root, remote, profile))


class UnsupportedProvider(PackageError):
    """A recognized provider needs a different login or transport."""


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
        reasons = {"login": "没有可用的 OAuth 登录入口或 API Key 方式，请核对插件的授权声明",
                   "protocol": "此插件使用专用协议或原始透传，目前支持 Chat Completions 和 Messages",
                   "load": "插件初始化失败，请检查宿主依赖及 Node.js 兼容性"}
        if info.get("reason") in ("login", "protocol"):
            raise UnsupportedProvider(reasons[info["reason"]])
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
        lead = data.get("refresh_lead")
        result[_id(package, remote)] = {
            "remote": remote, "name": str(data.get("name") or remote)[:80], "base_url": url,
            "methods": data.get("methods") or [], "messages": bool(data.get("messages")),
            "refresh_lead": min(max(lead, 0), 3600000) if type(lead) is int else None,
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
    revision: str = ""
    npm_name: str = ""
    methods: tuple = ()
    refresh_lead: int | None = None

    @property
    def profile(self):
        return any(method["type"] == "oauth" for method in self.methods)

    def accepts(self, base):
        return self.custom_url or not self.base_url or self.base_url == base

    def state(self, db):
        state = super().state(db)
        state["missing"] = not self.host.script.is_file()
        state["enabled"] = state["enabled"] and not state["missing"]
        return state

    def change(self, db, action):
        if action in ("install", "upgrade"):
            raise PackageError("请在插件目录中核对来源与版本后安装")
        if action == "enable":
            packages.node()
        elif action in ("disable", "uninstall"):
            from core import magpie_accounts
            magpie_accounts.cancel_all(self.id)
        super().change(db, action)

    def describe(self, db):
        origin = {"repository": "https://github.com/" + self.package.removeprefix("github:"),
                  "revision": self.revision, "npm_name": self.npm_name} if self.revision else {}
        data = super().describe(db)
        from core import pool_state
        for channel in data["channels"]:
            ad = adapter.get_adapter(channel["name"])
            channel["model_ids"] = list(ad.models) if ad else []
            with pool_state.DB._conn() as conn:
                rows = conn.execute("SELECT CASE WHEN json_valid(meta) THEN json_extract(meta, '$.magpie') END FROM accounts "
                                    "WHERE channel=? LIMIT 2", (channel["name"],)).fetchall()
            channel["connection"] = len(rows) == 1 and rows[0][0] == 1
        return {**data, **origin, "package": self.package, "remote": self.remote,
                "methods": self.methods, "custom_url": self.custom_url,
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
            methods = tuple(row.get("methods") or [{"id":0, "label":"API Key", "type":"api", "fields":[]}])
            profile = any(m["type"] == "oauth" for m in methods)
            protocol = "/messages" if row.get("messages") else "/chat/completions"
            result[uid] = MagpieProvider(
                uid, row["name"], record["version"], row["base_url"], protocol,
                " · ".join(m["label"] for m in methods) + " · " + ("Messages" if row.get("messages") else "Chat Completions"),
                _host(root, row["remote"], profile), package, row["remote"], tuple(row["models"]),
                row["concurrency"], record["integrity"], row.get("custom_url", False),
                record.get("revision", ""), record.get("npm_name", ""), methods, row.get("refresh_lead"))
    return result


def _resolve(db, package, version, revision):
    if package.startswith("github:"):
        from core import magpie_github
        release = magpie_github.release(package, revision)
        if version and release.version != version:
            raise PackageError("GitHub 版本已发生变化，请重新核对")
        return release
    if revision:
        raise PackageError("仅 GitHub 插件可以指定提交")
    return packages.release(package, version, db)


def recheck(db, package, integrity):
    """Promote an explicitly rechecked, previously pending GitHub bundle in place."""
    if not _INSTALLING.acquire(blocking=False):
        raise PackageError("已有插件正在安装，请稍后重试")
    try:
        item = extensions.records(db).get(package) or {}
        if not item.get("pending") or item.get("integrity") != integrity or not item.get("revision"):
            raise PackageError("插件状态已变化，请刷新列表")
        providers = _metadata(package, _inspect(extensions._root(db, item)))
        with model_catalog.write_lock, extensions._LOCK:
            table = extensions.records(db)
            manifest = db.get_setting(_MANIFEST) or {}
            if table.get(package) != item or package in manifest:
                raise PackageError("插件状态已变化，请刷新列表")
            del table[package]
            manifest[package] = {key:item[key] for key in
                                 ("version","bundle","integrity","revision","npm_name","repository")}
            manifest[package]["providers"] = providers
            with db._conn() as conn:
                db.set_setting(_MANIFEST, manifest, transaction=conn)
                db.set_setting(extensions._SETTING, table, transaction=conn)
                for uid in providers:
                    db.set_setting("provider_plugin." + uid, {"version":item["version"], "enabled":False},
                                   transaction=conn)
            plugins.restore(db, sync=True)
            return [plugins.PROVIDERS[uid].describe(db) for uid in providers]
    finally:
        _INSTALLING.release()


def preview(db, package, version=None, revision=None):
    global _previewed
    packages.node()
    release = _resolve(db, package, version, revision)
    if release.revision and extensions.records(db).get(package, {}).get("pending"):
        raise PackageError("请先在已安装插件中重新识别登录方式，或卸载后再更新")
    if release.kind != "provider":
        prior = extensions.records(db).get(package, {})
        if prior.get("enabled"):
            raise PackageError("请先停用该扩展，再核对版本")
    else:
        prior = magpie_pages.record(db) if release.page else (db.get_setting(_MANIFEST) or {}).get(package, {})
    if release.page and prior.get("enabled"):
        raise PackageError("请先停用模型指纹检测，再重新安装")
    if release.dependencies and not packages.bun():
        raise PackageError("该插件有运行依赖，需要在服务端安装 Bun")
    # Only reuse the exact immutable release the admin just reviewed. State checks
    # below and digest verification against the downloaded bytes are never skipped.
    _previewed = (time.monotonic() + 120, release, db.path)
    return {"package": package, "version": release.version, "integrity": release.integrity,
            "kind": "page" if release.page else release.kind,
            "extension": release.kind != "provider", "permissions": release.permissions,
            **release.origin, "source": "github" if release.revision else "community" if release.community else "npm",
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
        manifest[release.package] = {**release.origin, "version": release.version, "integrity": release.integrity,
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


def install(db, package, version, integrity, previous, *, user_id=None, mirror=False, revision=None):
    global _active
    if not _INSTALLING.acquire(blocking=False):
        raise PackageError("已有插件正在安装，请稍后再试")
    try:
        if package.startswith("github:") and (not revision or mirror):
            raise PackageError("请确认 GitHub 提交版本，GitHub 插件不使用 npm 镜像")
        progress = packages.InstallProgress(package, version, mirror)
        _active = (db.path, user_id, progress)
        packages.node()
        cached = _previewed
        if (cached and cached[0] > time.monotonic() and cached[2] == db.path and cached[1].package == package
                and cached[1].version == version and cached[1].integrity == integrity
                and cached[1].revision == (revision or "")):
            release = cached[1]
            if package != packages.FINGERPRINT and not release.revision:
                packages._validate_name(package, db)
        else:
            release = _resolve(db, package, version, revision)
        if release.kind != "provider":
            prior = extensions.records(db).get(package, {})
            if prior.get("enabled") or prior.get("integrity") != previous:
                raise PackageError("扩展已启用或版本有变化，请重新确认")
        elif not release.page:
            if package in extensions.records(db):
                raise PackageError("不能覆盖已安装的扩展")
            with model_catalog.write_lock:
                _check_previous(db, db.get_setting(_MANIFEST) or {}, package, previous)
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
            if release.kind != "provider":
                return [extensions.publish(db, release, previous, root)]
            try:
                providers = _metadata(package, _inspect(root))
            except UnsupportedProvider as exc:
                if not release.revision or previous is not None:
                    raise
                # No routes, account bindings or worker for an incompatible GitHub package.
                progress.stage("publish")
                return [extensions.publish(db, release, previous, root, pending=str(exc))]
            progress.stage("publish")
            return _publish(db, release, previous, providers, root)
    except OSError as exc:
        raise PackageError("无法读取或保存插件，请检查插件目录权限和可用空间") from exc
    finally:
        _active = None
        _INSTALLING.release()
