"""Administrator-managed extensions. Only opted-in middleware enters the gateway."""
from functools import partial
import hashlib
import json
from pathlib import Path
import re
import threading
from urllib.parse import urlsplit
from uuid import uuid4

from adapters.openai_compat import UpstreamError
from core import magpie_packages as packages, magpie_documents
from core.magpie_packages import PackageError
from core.provider_host import ProviderHost

_SETTING = "magpie_extensions"
_RUNNER = Path(__file__).with_name("magpie_extension.mjs").resolve()
_LOCK = threading.RLock()
_hosts = {}
_live = ()


def records(db):
    return db.get_setting(_SETTING) or {}


def _store(db):
    from core.magpie import _store as store
    return store(db)


def _root(db, item):
    if not re.fullmatch("[0-9a-f]{32}", item["bundle"]):
        raise PackageError("安装目录无效")
    root = _store(db) / item["bundle"]
    if root.resolve() != root or (root / "package").resolve() != root / "package":
        raise PackageError("扩展不能使用链接目录")
    return root


def _describe(db, item):
    missing = not (_root(db, item) / "package" / "package.json").is_file()
    return {k:v for k,v in item.items() if k != "bundle"} | {
        "id":"ext-"+hashlib.sha256(item["package"].encode()).hexdigest()[:24],
        "extension":True, "installed":True, "missing":missing}


def describe(db):
    return [_describe(db, item) for item in records(db).values()]


def _launch(root, kind, script):
    if not script.is_file() or script.resolve()!=script:
        raise UpstreamError(503, "缺少扩展入口清单")
    return [packages.node(), "--permission", "--no-warnings", "--experimental-transform-types",
            "--max-old-space-size=128", "--allow-fs-read="+str(root),
            "--allow-fs-read="+str(_RUNNER), str(_RUNNER), str(root), kind]


def _worker(root, kind):
    host = ProviderHost(root/"package"/"package.json", launch=partial(_launch, root, kind))
    host.configure(True)
    return host


def _invoke(host, **params):
    try:
        return host.call(params)
    except UpstreamError as exc:
        raise PackageError("扩展未响应，请核对入口、参数类型及依赖") from exc


def _inspect(root, kind, meta):
    if kind == "page":
        file = meta["page"]["file"]
        magpie_documents.document(root/"package", file)
        return {"file":file}
    host = _worker(root, kind)
    try:
        result = _invoke(host, operation="inspect", timeout=10)
        if not isinstance(result,dict) or len(json.dumps(result)) > 256*1024:
            raise PackageError("扩展声明无效或过大")
        return result
    finally:
        host.configure(False)


def _reload(table):
    global _live
    _live = tuple(r for r in table.values() if r.get("gateway") and r["enabled"] and r["kind"]=="middleware")


def shutdown():
    global _live
    with _LOCK:
        _live = ()
        old = list(_hosts.values())
        _hosts.clear()
    for host in old:
        host.configure(False)


def restore(db):
    shutdown()
    _reload(records(db))


def publish(db, release, previous, root, *, pending=""):
    package = release.package
    manifest = json.loads((root/"package"/"package.json").read_bytes())
    meta = manifest.get("magpie") or {}
    detail = {} if pending else _inspect(root, release.kind, meta)
    with _LOCK:
        table = records(db)
        prior = table.get(package, {})
        if prior.get("integrity") != previous or prior.get("enabled"):
            raise PackageError("已安装版本或启用状态已变化，请重新确认")
        if package in (db.get_setting("magpie_packages") or {}):
            raise PackageError("不能用扩展覆盖供应商插件")
        dest = _store(db)/uuid4().hex
        if root.resolve().parent.parent != dest.parent or dest.resolve()!=dest or dest.exists():
            raise PackageError("安装目录无效")
        item = {**release.origin, "package":package, "kind":release.kind, "version":release.version,
                "pending":pending,
                "integrity":release.integrity, "bundle":dest.name, "enabled":False, "gateway":False,
                "name":packages._label(meta.get("name"),96) or package.split("/")[-1],
                "summary":packages._label(manifest.get("description"),240),
                "permissions":list(release.permissions), "details":detail,
                "options":prior.get("options",{}),
                "example":meta.get("options") if isinstance(meta.get("options"),dict) else {}}
        root.rename(dest)
        table[package] = item
        db.set_setting(_SETTING, table)
        return _describe(db, item)


def change(db, package, integrity, action, options=None, gateway=False):
    old = None
    with _LOCK:
        table = records(db)
        item = table.get(package)
        if not item or item["integrity"] != integrity:
            raise PackageError("扩展版本已变化，请刷新页面")
        if item.get("pending") and action != "uninstall":
            raise PackageError(item["pending"])
        if action == "uninstall":
            if item["enabled"]:
                raise PackageError("请先停用扩展")
            del table[package]
        elif action == "options":
            if not isinstance(options,dict) or len(json.dumps(options))>65536:
                raise PackageError("请填写不超过 64 KiB 的 JSON 对象")
            if gateway and (item["kind"]!="middleware" or "onRequest" not in item["details"]["hooks"]):
                raise PackageError("仅请求中间件可接入对话网关")
            item.update(options=options, gateway=gateway)
        elif action == "enable":
            if _describe(db,item)["missing"]:
                raise PackageError("扩展缺失，请先重新安装")
            item["enabled"] = True
        elif action == "disable":
            item.update(enabled=False, gateway=False)
        else:
            raise PackageError("未知扩展操作")
        db.set_setting(_SETTING, table)
        _reload(table)
        if not item["enabled"]:
            old = _hosts.pop(item["bundle"], None)
        result = _describe(db, item) if package in table else None
    if old:
        old.configure(False)
    return result


def _call(db, item, data, timeout):
    with _LOCK:
        host = _hosts.get(item["bundle"])
        if not host:
            current = records(db).get(item["package"])
            if not current or current["bundle"]!=item["bundle"] or not current["enabled"]:
                raise PackageError("扩展已经停用")
            host = _hosts[item["bundle"]] = _worker(_root(db,item),item["kind"])
    return _invoke(host, operation="run", timeout=timeout, input=data, options=item["options"])


def run(db, package, integrity, data):
    item = records(db).get(package)
    if not item or item["integrity"]!=integrity or not item["enabled"] or item.get("pending"):
        raise PackageError("请先启用当前版本的扩展")
    if len(json.dumps(data))>1<<20:
        raise PackageError("输入超过 1 MiB")
    kind = item["kind"]
    if kind=="page":
        return {"document":magpie_documents.document(_root(db,item)/"package",item["details"]["file"],
            db=db, options=item["options"], permissions=item["permissions"], dark=data.get("dark"))}
    if kind=="agent":
        url, model = data.get("url"), data.get("model")
        if not isinstance(url,str) or not isinstance(model,str) or not model.strip():
            raise PackageError("请填写网关地址和模型")
        try:
            parts=urlsplit(url)
            if parts.scheme not in ("https","http") or not parts.hostname or parts.username or parts.query or parts.fragment:
                raise ValueError()
        except ValueError:
            raise PackageError("请输入完整网关地址") from None
        base = url.rstrip("/").removesuffix("/v1")
        selected = {"id":model.strip(),"name":model.strip()}
        data = {"model":selected,"models":[selected],"gateway":{"url":base,"v1":base+"/v1","key":"$"+"{BITAPI_API_KEY}"}}
    if kind=="tools" and (not isinstance(data.get("arguments",{}),dict)
                          or data.get("name") not in {t["name"] for t in item["details"]["tools"]}):
        raise PackageError("请选择工具并填写 JSON 参数")
    if kind=="middleware" and not isinstance(data.get("body"),dict):
        raise PackageError("中间件输入必须是 JSON 对象")
    return _call(db, item, data, 25)


def before_chat(body):
    """Run after authentication, before pricing, limits and the final model access check."""
    if not _live:
        return ()
    from fastapi import HTTPException
    chain = []
    stream = bool(body.get("stream"))
    from core import portal_state
    db = portal_state.USER_DB
    for item in _live:
        try:
            out = _call(db,item,{"hook":"onRequest","body":body},3)
            if not isinstance(out,dict):
                raise PackageError("中间件返回无效")
            reject = out.get("rejection")
            if reject:
                raise HTTPException(int(reject["status"]),str(reject["message"]))
            changed = out.get("body")
            if (not isinstance(changed,dict) or not isinstance(changed.get("model"),str)
                    or not changed["model"].strip() or bool(changed.get("stream"))!=stream):
                raise PackageError("请求中间件返回了无效模型或改变了流模式")
            body.clear()
            body.update(changed)
            chain.append((db,item,out.get("state",{})))
        except (PackageError,TypeError,KeyError,ValueError):
            raise HTTPException(503,"请求中间件处理失败") from None
    return tuple(reversed(chain))


def after_chat(chain, body, hook="onResponse"):
    for db,item,state in chain:
        if hook not in item["details"]["hooks"]:
            continue
        try:
            result = _call(db,item,{"hook":hook, "body":body, "state":state},3)
            updated = result["body"]
            if updated is None and hook=="onEvent":
                return None
            if isinstance(updated,dict):
                body = updated
            state.update(result.get("state") or {})
        except (PackageError,TypeError,KeyError,ValueError):
            continue
    return body


def events(source, chain):
    try:
        for chunk in source:
            binary = isinstance(chunk,bytes)
            lines = (chunk.decode("utf8") if binary else chunk).splitlines(keepends=True)
            out = []
            for line in lines:
                if line.startswith("data:"):
                    try:
                        value=json.loads(line[5:])
                    except ValueError:
                        pass
                    else:
                        if isinstance(value,dict):
                            data=after_chat(chain,value,"onEvent")
                            if data is None:
                                continue
                            line="data: "+json.dumps(data,ensure_ascii=False)+"\n"
                out.append(line)
            merged = "".join(out)
            if merged:
                yield merged.encode("utf8") if binary else merged
    finally:
        if hasattr(source,"close"):
            source.close()
