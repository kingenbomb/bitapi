#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""
数据渠道 —— 按 channels.type 实例化适配器，注册进 core/adapter。

管理台「渠道」页建一条(base_url / 模型 / 映射 / 额外头),存库即生效,不写代码、
不重启。代码渠道(adapters/*.py)照旧 import 即注册;两类在注册表里平级,网关、
号池、巡检、渠道开关都不区分来源。

reload() 构建下一份数据渠道清单，再一次性替换旧清单。代码渠道不受影响。
插件渠道使用商城开关，保留每个渠道自己的上线状态。

校验在写库之前(validate),口径:
  - name 是 [a-z0-9_-]{2,32},不能撞代码渠道(那会把 import 注册的顶掉),
    不能撞别的数据渠道
  - 模型名可以与别的渠道重名(一模型多渠道,按 priority / weight 路由、失败换渠道),
    但不能撞任何渠道名 —— 渠道名本身也可作为 model 路由
  - base_url 必须 http(s),不带 query
"""
import re
import threading
import urllib.parse

from adapters.openai_compat import OpenAICompatAdapter, SharedKeyAdapter
from core.adapter import all_adapters, configured_models, register_adapter, replace_data_adapters
from core import provider_plugins as plugins
from core.model_catalog import write_lock

from adapters.media import ImageAdapter, VideoAdapter, SpeechAdapter

CHANNEL_TYPES = {"openai": OpenAICompatAdapter, "image": ImageAdapter,
                 "video": VideoAdapter, "speech": SpeechAdapter}
MEDIA_PATHS = {"image": "/images/generations", "video": "/videos/generations", "speech": "/audio/speech"}
_NAME_RE = re.compile(r"^[a-z0-9][a-z0-9_-]{1,31}$")

# 本模块注册过的渠道名。reload 时据此摘旧的。
_LOADED = set()
_REGISTRATION_LOCK = threading.Lock()


class ChannelError(ValueError):
    pass


def loaded():
    return set(_LOADED)


def is_data_channel(name):
    return name in _LOADED


def validate_name(name):
    if not _NAME_RE.fullmatch(name):
        raise ChannelError("渠道名只能用小写字母、数字、- 和 _,2~32 位")


def build(row):
    kind = row.get("type") or "openai"
    if kind in plugins.PROVIDERS:
        cls = plugins.ProviderAdapter
    else:
        cls = SharedKeyAdapter if row.get("shared_key") else CHANNEL_TYPES[kind]
    ad = cls(
        **({"provider_id": kind} if kind in plugins.PROVIDERS else {}),
        name=row["name"], base_url=row["base_url"],
        chat_path=row.get("chat_path") or "/chat/completions",
        models=row.get("models") or [], model_map=row.get("model_map") or {},
        headers=row.get("headers") or {}, timeout=row.get("timeout") or 0,
        key_concurrency=row.get("key_concurrency") or 0,
        source="data", notes=row.get("notes") or "")
    if isinstance(ad, VideoAdapter):
        ad.video_specs = row.get("video_specs") or []
    return ad


def _register_row(row):
    register_adapter(build(row))
    _LOADED.add(row["name"])


def sync_channel(db, name):
    """Publish one newly created channel without interrupting other active adapters."""
    with _REGISTRATION_LOCK:
        row = db.get_channel(name)
        if row and name not in _LOADED:
            _register_row(row)


def reload(db):
    """按表重放注册。返回当前生效的数据渠道名列表。"""
    with write_lock, _REGISTRATION_LOCK:
        plugins.restore(db)
        current = all_adapters()
        adapters = {}
        for row in db.list_channels():
            if row.get("type", "openai") not in CHANNEL_TYPES and row["type"] not in plugins.PROVIDERS:
                print(f"[channels] 跳过未知类型 {row['name']}: {row.get('type')}", flush=True)
                continue
            ad = build(row)
            old = current.get(ad.name)
            if (isinstance(ad, plugins.ProviderAdapter) and isinstance(old, plugins.ProviderAdapter)
                    and old.provider_id == ad.provider_id and old.key_concurrency == ad.key_concurrency):
                # In-flight slots remain occupied across unrelated channel edits.
                ad._gate = old._gate
            adapters[ad.name] = ad
        replace_data_adapters(_LOADED, adapters)
        _LOADED.clear()
        _LOADED.update(adapters)
        return sorted(_LOADED)


# ---- 写入侧校验 ----

def _as_list(v, label):
    if v is None:
        return []
    if isinstance(v, str):
        v = [x.strip() for chunk in v.split("\n") for x in chunk.split(",")]
    if not isinstance(v, (list, tuple)):
        raise ChannelError(f"{label} 需是列表")
    out = {}
    for x in v:
        s = str(x).strip()
        if s:
            out[s] = None
    return list(out)


def _as_dict(v, label):
    if v is None or v == "":
        return {}
    if isinstance(v, str):
        # 允许「对外名=上游名」逐行写
        out = {}
        for line in v.splitlines():
            line = line.strip()
            if not line:
                continue
            if "=" not in line and ":" not in line:
                raise ChannelError(f"{label} 每行要写成 a=b")
            sep = "=" if "=" in line else ":"
            k, val = line.split(sep, 1)
            out[k.strip()] = val.strip()
        return out
    if not isinstance(v, dict):
        raise ChannelError(f"{label} 需是对象")
    return {str(k).strip(): str(val).strip() for k, val in v.items()
            if str(k).strip() and str(val).strip()}


def parse_headers(value):
    headers = _as_dict(value, "额外请求头")
    for k in headers:
        if k.lower() in ("authorization", "content-type"):
            raise ChannelError(f"请求头 {k} 由渠道自己生成,不能覆盖")
    return headers


def validate(data, db, editing=None):
    """返回规范化后的字段字典。editing = 正在编辑的渠道名(允许与自己同名/同模型)。"""
    out = {}
    name = str(data.get("name") or editing or "").strip().lower()
    validate_name(name)
    others = {n: ad for n, ad in all_adapters().items() if n != editing}
    if name != editing:
        if name in configured_models() or any(name in ad.models for ad in others.values()):
            raise ChannelError(f"渠道名 {name} 与已有模型冲突")
        if name in others and not is_data_channel(name):
            raise ChannelError(f"{name} 是代码里定义的渠道,不能覆盖")
        if name in others or (db.get_channel(name) is not None):
            raise ChannelError(f"渠道 {name} 已存在")
    out["name"] = name

    ctype = str(data.get("type") or "openai").strip().lower()
    plugin = plugins.PROVIDERS.get(ctype)
    previous = db.get_channel(editing) if editing else None
    if previous and (plugin or previous["type"] in plugins.PROVIDERS) and previous["type"] != ctype:
        raise ChannelError("反代渠道不能切换协议，请单独新建渠道并导入对应的 Key")
    if plugin and not plugin.state(db)["enabled"]:
        raise ChannelError("请先在插件商城安装并启用反代插件")
    if not plugin and ctype not in CHANNEL_TYPES:
        raise ChannelError(f"类型只支持 {'/'.join(CHANNEL_TYPES)}")
    out["type"] = ctype
    if ctype == "video":
        specs = data.get("video_specs") or []
        if not isinstance(specs, list) or any(not isinstance(s, str) or not re.fullmatch(
                r"[1-9]\d{1,4}x[1-9]\d{1,4}@[1-9]\d{0,3}", s) for s in specs):
            raise ChannelError("视频规格请填写 宽x高@秒数，例如 1280x720@5")
        out["video_specs"] = list(dict.fromkeys(specs))
    else:
        out["video_specs"] = []

    base = str(data.get("base_url") or "").strip().rstrip("/")
    try:
        if plugin:
            base = plugins.endpoint(base)
            if getattr(plugin, "package", None) and not plugin.accepts(base):
                raise ChannelError("该喜鹊插件的上游地址由供应商声明，不能改写")
            if previous and previous["base_url"] != base:
                raise ChannelError("更换反代地址请新建渠道，避免向其他上游发送已入库的 Key")
        parts = urllib.parse.urlsplit(base)
    except ValueError as exc:
        raise ChannelError(str(exc)) from exc
    if parts.scheme not in ("http", "https") or not parts.netloc or parts.query:
        raise ChannelError("base_url 需要带 http:// 或 https:// 的完整地址,不带 query")
    out["base_url"] = base

    path = str(MEDIA_PATHS.get(ctype) or data.get("chat_path") or "/chat/completions").strip()
    if not path.startswith("/"):
        path = "/" + path
    out["chat_path"] = plugin.path if plugin else path

    models = _as_list(data.get("models"), "模型清单")
    if not models:
        raise ChannelError("至少填一个模型名")
    # 与别的渠道同名的模型是允许的 —— 那正是「一模型多渠道」:按 priority / weight
    # 路由,失败换渠道(core/adapter.model_routes)。但模型名不能撞渠道名:渠道名本身
    # 也可作为 model 路由(model_to_channel 里 name → name),撞了会把那条路顶掉。
    for m in models:
        if len(m) > 256 or "*" in m or any(ch.isspace() or not ch.isprintable() for ch in m):
            raise ChannelError("模型名最长 256 个字符，不能包含通配符、空白或控制字符")
        if m in others or m == name:
            raise ChannelError(f"模型名 {m} 与渠道名冲突")
    out["models"] = models

    mm = _as_dict(data.get("model_map"), "模型映射")
    unknown = [k for k in mm if k not in models]
    if unknown:
        raise ChannelError(f"模型映射里的 {unknown[0]} 不在模型清单里")
    out["model_map"] = mm

    headers = parse_headers(data.get("headers"))
    if plugin and headers:
        raise ChannelError("反代插件统一生成请求头，凭据请从号池导入")
    out["headers"] = headers

    t = data.get("timeout")
    try:
        t = int(t or 0)
    except (TypeError, ValueError) as e:
        raise ChannelError("超时需是整数秒") from e
    if t < 0 or t > 3600:
        raise ChannelError("超时需在 0~3600 秒之间,0 = 用默认")
    out["timeout"] = t

    kc = data.get("key_concurrency")
    try:
        kc = int(kc or 0)
    except (TypeError, ValueError) as e:
        raise ChannelError("每号并发需是整数") from e
    if kc < 0 or kc > 1000:
        raise ChannelError("每号并发需在 0~1000 之间,0 = 不限")
    out["key_concurrency"] = kc
    if plugin and getattr(plugin, "concurrency", 0) and "key_concurrency" not in data:
        out["key_concurrency"] = plugin.concurrency
    out["notes"] = str(data.get("notes") or "").strip()[:500]
    return out
