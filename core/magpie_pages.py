"""Isolated host for the reviewed Fingerprint Lab page, separate from chat providers."""
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import logging
import os
from pathlib import Path
import posixpath
import re
import subprocess
import threading
from uuid import uuid4

from core import magpie_packages as packages
from core.magpie_packages import PackageError

_SETTING = "magpie_fingerprint_page"
_WORKER = Path(__file__).with_name("magpie_page.mjs").resolve()
_LOCK = threading.RLock()
_running = None
_REQUIRED = ("lib/server.mjs", "lib/engine/index.mjs", "ui/index.html", "ui/app.js", "ui/style.css", "page/index.html")


def _store(db):
    from core.magpie import _store as location
    return location(db)


def record(db):
    return db.get_setting(_SETTING) or {}


def _root(db, item):
    bundle = item.get("bundle", "")
    if not re.fullmatch("[a-f0-9]{32}", bundle):
        raise PackageError("页面插件安装记录无效，请重新安装")
    path = _store(db) / bundle / "package"
    if path.resolve() != path:
        raise PackageError("页面插件目录不能是链接")
    return path


def _digest(root):
    result = hashlib.sha256()
    for file in sorted(root.rglob("*")):
        if file.is_symlink() or file.resolve() != file:
            raise PackageError("页面插件不能加载链接文件")
        if file.is_file():
            result.update(file.relative_to(root).as_posix().encode() + b"\0")
            result.update(hashlib.sha256(file.read_bytes()).digest())
    return result.hexdigest()


def describe(db):
    item = record(db)
    if not item:
        return None
    root = _root(db, item)
    host = _running
    running = host is not None and host.root == root and host.process.poll() is None
    return {"id": packages.FINGERPRINT, "package": packages.FINGERPRINT, "kind": "page",
            "page_supported": True, "name": packages.FINGERPRINT_TITLE, "version": item["version"],
            "summary": packages.FINGERPRINT_DESCRIPTION,
            "integrity": item["integrity"], "installed": True, "enabled": item["enabled"],
            "missing": not all((root / name).is_file() for name in _REQUIRED), "running": running}


def publish(db, release, previous, root):
    with _LOCK:
        old = record(db)
        if previous != old.get("integrity") or old.get("enabled"):
            raise PackageError("安装状态已变化，请先停用再核对版本")
        if not all((root / "package" / name).is_file() for name in _REQUIRED):
            raise PackageError("页面服务或前端文件缺失")
        store = _store(db)
        target = store / uuid4().hex
        if root.resolve().parent.parent != store or target.resolve() != target or target.exists():
            raise PackageError("插件安装目录无效")
        item = {"version": release.version, "integrity": release.integrity, "bundle": target.name,
                "digest": _digest(root / "package"), "enabled": False}
        root.rename(target)
        db.set_setting(_SETTING, item)
        return describe(db)


class _Service:
    def __init__(self, db, item):
        self.root = _root(db, item)
        data = _store(db) / "fingerprint-data"
        if (data.resolve() != data or item["integrity"] != packages.FINGERPRINT_INTEGRITY
                or _digest(self.root) != item["digest"]):
            raise PackageError("插件文件已变更或缺失，请停用后重新安装")
        data.mkdir(mode=0o700, exist_ok=True)
        env = {k: os.environ[k] for k in ("SYSTEMROOT", "WINDIR") if k in os.environ}
        env.update(HOME=str(data), USERPROFILE=str(data))
        self.process = subprocess.Popen(
            [packages.node(), "--permission", "--no-warnings", "--max-old-space-size=256",
             "--allow-fs-read=" + str(_WORKER), "--allow-fs-read=" + str(self.root),
             "--allow-fs-read=" + str(data), "--allow-fs-write=" + str(data),
             str(_WORKER), str(self.root), str(data)],
            cwd=self.root, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        with ThreadPoolExecutor(max_workers=1) as executor:
            try:
                line = executor.submit(self.process.stdout.readline, 2048).result(timeout=12)
                hello = json.loads(line)
                if not (0 < hello["port"] < 65536 and hello["secret"] and hello["key"]):
                    raise ValueError
                self.base = f"http://127.0.0.1:{hello['port']}/api/"
                self.headers = {"x-bitapi-page": hello["secret"], "x-fplab-key": hello["key"]}
            except (OSError, ValueError, KeyError, TypeError, TimeoutError):
                self.close()
                raise PackageError("模型指纹检测启动失败，请检查 Node.js 24、插件文件和数据目录") from None

    def close(self):
        self.process.stdin.close()
        try:
            self.process.wait(timeout=4)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait()
        self.process.stdout.close()


def shutdown():
    global _running
    with _LOCK:
        if _running:
            _running.close()
            _running = None


def _start(db, item):
    global _running
    if _running is None or _running.root != _root(db, item) or _running.process.poll() is not None:
        shutdown()
        _running = _Service(db, item)
    return _running


def restore(db):
    with _LOCK:
        shutdown()
        item = record(db)
        if item.get("enabled"):
            try:
                _start(db, item)
            except (OSError, PackageError):
                logging.getLogger(__name__).warning("模型指纹检测未启动，请在插件商城检查安装状态")


def change(db, action, previous):
    with _LOCK:
        item = record(db)
        if not item or item["integrity"] != previous:
            raise PackageError("安装状态已变化，请刷新后重试")
        if action == "enable":
            _start(db, item)
            try:
                db.set_setting(_SETTING, {**item, "enabled": True})
            except Exception:
                shutdown()
                raise
        elif action == "disable":
            db.set_setting(_SETTING, {**item, "enabled": False})
            shutdown()
        elif action == "uninstall":
            if item["enabled"]:
                raise PackageError("请先停用页面插件")
            db.delete_setting(_SETTING)
        else:
            raise PackageError("未知的页面插件操作")
        return describe(db)


def service(db):
    with _LOCK:
        item = record(db)
        if not item.get("enabled"):
            raise PackageError("请先安装并启用模型指纹检测")
        return _start(db, item)


def _standalone_ui(name, source):
    """Adapt the pinned UI to manual providers and the bundled SDK."""
    if name == "views/detect.js":
        return source.replace(", syncInfo, syncBtn)", ")")
    if name == "views/settings.js":
        source = re.sub(r'button\(t\("prov.syncNow"\).*?\} \}\),', '', source, count=1, flags=re.S)
        source = source.replace(', gateway),\n    auto, orderLine', '),\n    orderLine')
        return re.sub(r'toggle\(\{ label: t\("bank.sdkAuto"\).*?\}\)\),', 'null),', source)
    if name == "i18n.js":
        empty = ["还没有供应商，请手动添加。", "Add a provider to begin."]
        labels = {"detect.noProviders": empty, "prov.empty": empty,
                  "prov.order.follow": ["默认顺序", "Default order"],
                  "prov.order.restore": ["恢复默认顺序", "Restore default order"],
                  "prov.order.following": ["已恢复默认顺序", "Default order restored"],
                  "prov.order.hint": ["拖动供应商可调整顺序。", "Drag providers to change the order."],
                  "sched.onlyWhileOpen": ["定时检测仅在插件运行时执行，错过的任务不会补跑。",
                                          "Schedules only run while the plugin is running. Missed runs are skipped."],
                  "err.network": ["无法连接检测服务，请检查插件运行状态。", "Check that the plugin is running."]}
        return source + "\nObject.assign(S, " + json.dumps(labels, ensure_ascii=False) + ");"
    return source


def document(db):
    """Send local UI resources as data, never expose package files as same-origin scripts."""
    ui = service(db).root / "ui"
    modules = {}
    for path in ui.rglob("*.js"):
        name = path.relative_to(ui).as_posix()
        if path.resolve() != path:
            raise PackageError("页面资源路径无效")
        # Blob modules have no directory. Resolve the pinned release's relative ESM imports.
        def resolve(match):
            target = posixpath.normpath(posixpath.join(posixpath.dirname(name), match[2]))
            return match[1] + "fp/" + target + match[3]
        source = _standalone_ui(name, path.read_text("utf-8"))
        modules["fp/" + name] = re.sub(r"""(\bfrom\s+["'])(\.\.?/[^"']+\.js)(["'])""", resolve, source)
    return {"modules": modules, "style": (ui / "style.css").read_text("utf-8")}
