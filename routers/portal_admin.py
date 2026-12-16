#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""portal 的管理端路由(/api/admin/* 与随管理端一起暴露的几组端点)。

从 routers/portal.py 拆出来的:这一块只服务 require_admin,和用户侧的路由没有
调用关系,单独放一个文件最省心。router 来自 portal_shared(同一个 /api 实例),
所以 prefix 与 SessionRoute 的会话鉴权照旧。
"""
import os
import json
import secrets
import time
from datetime import date as _date

import config
from fastapi import Body, Depends, HTTPException, Query, Request
from pydantic import BaseModel, ConfigDict, Field, ValidationError

from core import adapter as adapter_mod
from core import channels as channels_mod
from core import channel_setup
from core import mailer
from core import model_catalog as catalog
from core import model_status
from core import orders as orders_mod
from core import pool_state
from core import magpie, provider_plugins
from adapters.openai_compat import UpstreamError
from core import portal_state, wallet, site_release
from typing import Literal
from core import pricing_catalog
from core import site_settings as S
from core import operations_report
from core.credit import REASON_ADMIN, credit
from core.hooks import emit
from core.payments import get_provider
from core.portal_state import (USER_DB,
                               apply_channel_switches, ensure_default_group)
from core.redeem import (TYPE_BALANCE, TYPE_INVITATION, RedeemError,
                         generate_codes, redeem)
from routers.portal_shared import (AdminResetPwReq, GroupReq, GroupUpdateReq,
                                   InviteRewardsReq, ShareRewardsReq, SettingsReq,
                                   UserAdminReq, _ANN_LEVELS, _ANN_MODES,
                                   _CSV_MAX, _ann_all, _ann_find, _ann_lock,
                                   _ann_sorted, _channel_names, _live_usage_snapshot,
                                   _usage_csv, _usage_filters, require_admin, router)


def _db():
    """当前 UserDB —— 从 portal_state 现取,不在本模块缓存(换库时不会漏)。"""
    return portal_state.USER_DB


class AnnouncementReq(BaseModel):
    title: str = Field(min_length=1, max_length=120)
    body: str = Field(min_length=1, max_length=4000)
    level: str = "info"
    pinned: bool = False
    active: bool = True
    # silent=只进铃铛;popup=登录后弹一次(弹过即已读,不再弹)
    audience: Literal["members","public","group"] = "members"
    group_id: int | None = Field(None,gt=0,lt=2**63)
    link: str = Field("",max_length=500)
    priority: int = Field(0,ge=0,le=99)
    notify_mode: str = "silent"
    starts_at: int = 0      # 0=立即生效
    ends_at: int = 0        # 0=永久


class AnnouncementUpdateReq(BaseModel):
    title: str | None = Field(default=None, min_length=1, max_length=120)
    body: str | None = Field(default=None, min_length=1, max_length=4000)
    level: str | None = None
    pinned: bool | None = None
    active: bool | None = None
    audience: Literal["members","public","group"] | None = None
    group_id: int | None = Field(None,gt=0,lt=2**63)
    link: str | None = Field(None,max_length=500)
    priority: int | None = Field(None,ge=0,le=99)
    notify_mode: str | None = None
    starts_at: int | None = None
    ends_at: int | None = None


def _ann_check_window(starts, ends):
    if starts and ends and ends <= starts:
        raise HTTPException(status_code=400,
                            detail="ends_at must be later than starts_at")


@router.get("/admin/announcements")
def admin_list_announcements(user=Depends(require_admin)):
    """管理端看全部,含草稿与已过期的,并带每条的已读人数。

    read_count 是站长发完公告后第一个想知道的数,所以在列表里就给,
    不另开一个 read-status 端点。
    """
    items = []
    for a in _ann_sorted(_ann_all()):
        row = dict(a)
        row["user_count"],row["read_count"] = site_release.counts(_db()._conn(),a,int(time.time()))
        items.append(row)
    return {"announcements": items}


@router.post("/admin/announcements")
def admin_create_announcement(req: AnnouncementReq, user=Depends(require_admin)):
    if req.level not in _ANN_LEVELS:
        raise HTTPException(status_code=400,
                            detail="level must be " + "|".join(_ANN_LEVELS))
    if req.notify_mode not in _ANN_MODES:
        raise HTTPException(status_code=400,
                            detail="notify_mode must be " + "|".join(_ANN_MODES))
    _ann_check_window(req.starts_at, req.ends_at)
    now = int(time.time())
    with _ann_lock:
        items = _ann_all()
        if len(items) >= 50:
            raise HTTPException(status_code=400,
                                detail="too many announcements, delete some first")
        row = {"id": secrets.token_hex(6), "title": req.title.strip(),
               "body": req.body.strip(), "level": req.level,
               "pinned": bool(req.pinned), "active": bool(req.active),
               "audience": req.audience, "group_id": req.group_id if req.audience=="group" else None,
               "link":req.link.strip(),"priority":req.priority,
               "notify_mode": req.notify_mode,
               "starts_at": int(req.starts_at or 0),
               "ends_at": int(req.ends_at or 0),
               "created_at": now, "updated_at": now, "by": user["email"]}
        items.append(row)
        site_release.notice_record(_db(),items,row,user["id"],"create")
    return {"ok": True, "announcement": row}


@router.patch("/admin/announcements/{ann_id}")
def admin_update_announcement(ann_id: str, req: AnnouncementUpdateReq,
                              user=Depends(require_admin)):
    fields = {k: v for k, v in req.model_dump().items() if v is not None}
    if fields.get("level") not in (None,) + _ANN_LEVELS:
        raise HTTPException(status_code=400,
                            detail="level must be " + "|".join(_ANN_LEVELS))
    if fields.get("notify_mode") not in (None,) + _ANN_MODES:
        raise HTTPException(status_code=400,
                            detail="notify_mode must be " + "|".join(_ANN_MODES))
    with _ann_lock:
        items = _ann_all()
        i = _ann_find(items, ann_id)
        if i < 0:
            raise HTTPException(status_code=404, detail="announcement not found")
        for k in ("title", "body"):
            if k in fields:
                fields[k] = fields[k].strip()
        previous = items[i]
        merged = dict(previous)
        merged.update(fields)
        if merged.get("audience")!="group":
            merged["group_id"]=None
        _ann_check_window(merged.get("starts_at") or 0, merged.get("ends_at") or 0)
        items[i] = merged
        # 改了内容就抬 updated_at:read_at 落在它之前的人重新算未读。
        if fields:
            last_read = _db()._conn().execute(
                "SELECT MAX(read_at) FROM announcement_reads WHERE announcement_id=?", (ann_id,)
            ).fetchone()[0]
            items[i]["updated_at"] = max(int(time.time()), (last_read or 0) + 1)
        site_release.notice_record(_db(),items,items[i],user["id"],"update",previous)
        return {"ok": True, "announcement": items[i]}


@router.delete("/admin/announcements/{ann_id}")
def admin_delete_announcement(ann_id: str, user=Depends(require_admin)):
    with _ann_lock:
        items = _ann_all()
        i = _ann_find(items, ann_id)
        if i < 0:
            raise HTTPException(status_code=404, detail="announcement not found")
        removed=items.pop(i)
        site_release.notice_record(_db(),items,removed,user["id"],"remove",removed)
    return {"ok": True}


def _common_prefix(items):
    """一组字符串的公共前缀。min/max 那两个就够 —— 字典序最小与最大的公共前缀
    就是全体的公共前缀。"""
    if not items:
        return ""
    a, b = min(items), max(items)
    i = 0
    while i < len(a) and i < len(b) and a[i] == b[i]:
        i += 1
    return a[:i]


def _channel_wildcard(models):
    """整个渠道的通配写法,从模型名算出来,不猜。

    kogo 暴露一个裸 `kg` 模型,手写 `kg-*` 会漏掉它 —— 公共前缀给的是 `kg`,
    正好躲开这个坑。模型是 vendor/model 形状、没有公共前缀的渠道返回 None:
    那种渠道只能逐个选,给一个错的通配比不给更糟。
    """
    if len(models) < 2:
        return None
    pre = _common_prefix(models)
    return pre + "*" if len(pre) >= 2 else None


class ModelConfigReq(BaseModel):
    model_config = ConfigDict(extra="forbid", str_strip_whitespace=True)
    model: str = Field(min_length=1, max_length=256)
    title: str = Field(default="", max_length=100)
    provider: str = Field(default="", max_length=60)
    description: str = Field(default="", max_length=500)
    featured: bool = False
    display_order: int = Field(default=0, ge=0, le=99999)
    replacement: str | None = Field(default=None, min_length=1, max_length=256)
    published: bool
    disabled_channels: list[str] = Field(default_factory=list)
    revision: int = Field(ge=0)


@router.get("/admin/models")
def admin_models(group_id: int = None, user=Depends(require_admin)):
    group = _db().get_group(group_id) if group_id is not None else ensure_default_group()
    if not group:
        raise HTTPException(404, "分组不存在")
    return catalog.inventory(_db(), portal_state.BILLING, group)


@router.put("/admin/models")
def admin_publish_model(req: ModelConfigReq, user=Depends(require_admin)):
    if "*" in req.model or any(c.isspace() or not c.isprintable() for c in req.model):
        raise HTTPException(400, "模型 ID 不能包含空白、控制字符或通配符")
    try:
        revision = catalog.publish(_db(), portal_state.PRICING, user["id"], req.model,
                                   req.revision, req.model_dump(exclude={"model", "revision"}))
    except catalog.StaleRevision as e:
        raise HTTPException(409, str(e)) from e
    except ValueError as e:
        raise HTTPException(400, str(e)) from e
    return {"ok": True, "revision": revision}


@router.get("/admin/catalog/history")
def admin_catalog_history(kind: str, target: str = None, before: int = None,
                          limit: int = Query(25, ge=1, le=100), user=Depends(require_admin)):
    if kind not in ("model", "price"):
        raise HTTPException(400, "未知的记录类型")
    return {"changes": catalog.history(_db(), kind, target, before, limit)}


class ProviderAction(BaseModel):
    model_config = ConfigDict(extra="forbid")
    action: Literal["install", "enable", "disable", "uninstall", "upgrade"]


class DiscoverModels(BaseModel):
    model_config = ConfigDict(extra="forbid")
    base_url: str = Field(min_length=1, max_length=2048)
    api_key: str = Field(min_length=1, max_length=4096)


def _provider(provider_id):
    plugin = provider_plugins.PROVIDERS.get(provider_id)
    if not plugin:
        raise HTTPException(404, "反代插件不存在")
    return plugin


@router.post("/admin/plugins/providers/{provider_id}")
def admin_provider_action(provider_id: str, req: ProviderAction, user=Depends(require_admin)):
    with catalog.write_lock:
        plugin = _provider(provider_id)
        try:
            plugin.change(_db(), req.action)
        except ValueError as exc:
            raise HTTPException(409, str(exc)) from exc
        portal_state.PRICING.invalidate()
        portal_state.BILLING.invalidate()
        return plugin.describe(_db())


@router.post("/admin/plugins/providers/{provider_id}/models")
def admin_provider_models(provider_id: str, req: DiscoverModels, user=Depends(require_admin)):
    plugin = _provider(provider_id)
    if not plugin.host.enabled:
        raise HTTPException(409, "请先启用反代插件")
    try:
        base = provider_plugins.endpoint(req.base_url)
        if isinstance(plugin, magpie.MagpieProvider) and not plugin.accepts(base):
            raise ValueError("请使用喜鹊插件声明的上游地址")
        key = req.api_key.strip()
        if not key or not key.isascii() or not key.isprintable():
            raise ValueError("请填写一把有效的上游 Key")
        models = plugin.host.call({"operation": "models", "base_url": base, "key": key, "timeout": 15})
    except ValueError as exc:
        raise HTTPException(400, str(exc)) from exc
    except UpstreamError as exc:
        bad_input = isinstance(plugin, magpie.MagpieProvider) and exc.code == 400
        raise HTTPException(400 if bad_input else 502, str(exc)) from exc
    return {"models": [m for m in models if magpie.valid_model(m)]}


@router.get("/admin/channels")
def admin_list_channels(user=Depends(require_admin)):
    """渠道目录:每个渠道的模型清单 + 上下线状态 + 来源 + 号池计数。

    给三处界面用:分组编辑里的「可用模型」下拉(要真实模型名,不能让管理员靠手打)、
    站点设置里的渠道开关、以及「渠道」页。列全量含已下线的 —— 已下线的渠道也要能
    出现在开关里,否则关了就再也开不回来。
    """
    manually_off = set(adapter_mod.disabled_channels())
    registry = adapter_mod.all_adapters()
    blocked = {n for n, ad in registry.items() if not getattr(ad, "plugin_enabled", True)}
    off = manually_off | blocked
    pool = pool_state.DB.stats()
    # 每个模型挂了几个渠道:>1 的在界面上标出来,站长才知道哪些模型有备胎
    owners = {}
    for n, ad in registry.items():
        for m in ad.models:
            owners.setdefault(m, []).append(n)
    out = []
    for name, ad in sorted(registry.items()):
        models = sorted(ad.models)
        st = pool.get(name) or {"total": 0, "by_status": {}}
        priority, weight = adapter_mod.routing_of(name)
        item = {"name": name, "kind": getattr(ad, "kind", "chat"),
                "type": ad.kind if getattr(ad, "kind", None) in channels_mod.MEDIA_PATHS else "openai",
                "disabled": name in off, "models": models,
                "paused_models": [m for m in models if not adapter_mod.route_enabled(name, m)],
                "last_route": [m for m in models if name not in off
                               and adapter_mod.route_enabled(name, m)
                               and not any(n != name and n not in off and adapter_mod.route_enabled(n, m)
                                           for n in owners[m])],
                "wildcard": _channel_wildcard(models),
                "priority": priority, "weight": weight,
                "shared_models": sorted(m for m in models if len(owners.get(m, [])) > 1),
                "source": "data" if channels_mod.is_data_channel(name) else "code",
                "shared_key": bool(getattr(ad, "shared_key", False)),
                "billing_mode": getattr(ad, "billing_mode", None),
                "stateless_keys": bool(getattr(ad, "stateless_keys", False)),
                "streaming": bool(getattr(ad, "streaming", False)),
                "proxy": bool(getattr(ad, "proxy", False)),
                "capabilities": list(getattr(ad, "capabilities", [])),
                "pool": {"total": st["total"], **(st.get("by_status") or {})}}
        if provider_id := getattr(ad, "provider_id", None):
            item.update(type=provider_id, plugin_blocked=name in blocked, offline=name in manually_off)
        if hasattr(ad, "describe"):
            item["config"] = ad.describe()
            if item["type"] == "video":
                item["config"]["video_specs"] = getattr(ad, "video_specs", [])
        out.append(item)
    return {"channels": out, "providers": [
        {"id": p.id, "name": p.name, "base_url": p.base_url, "path": p.path, "enabled": p.host.enabled,
         "package": getattr(p, "package", None), "models": getattr(p, "models", []),
         "concurrency": getattr(p, "concurrency", 0), "custom_url": getattr(p, "custom_url", False)}
        for p in provider_plugins.PROVIDERS.values() if not isinstance(p, magpie.MagpieProvider) or
        p.state(_db())["installed"] or any(getattr(a, "provider_id", None) == p.id for a in registry.values())]}


class ChannelDiscoveryReq(BaseModel):
    model_config = ConfigDict(extra="forbid")
    base_url: str = Field(default="", max_length=2048)
    api_key: str = Field(default="", max_length=4096, repr=False)
    headers: dict | str | None = None
    channel: str = ""
    try_v1: bool = False


@router.post("/admin/channels/discover")
def admin_discover_channel_models(req: ChannelDiscoveryReq, user=Depends(require_admin)):
    try:
        return channel_setup.discover(_db(), **req.model_dump())
    except channels_mod.ChannelError as exc:
        raise HTTPException(400, str(exc)) from exc


class ChannelReq(BaseModel):
    """数据渠道。models / model_map / headers 既收结构化值也收文本(多行 / a=b)。"""
    name: str | None = None
    type: str = "openai"
    video_specs: list[str] | None = None
    base_url: str
    chat_path: str | None = "/chat/completions"
    models: list | str | None = None
    model_map: dict | str | None = None
    headers: dict | str | None = None
    timeout: int | None = 0
    key_concurrency: int | None = 0
    notes: str | None = None


class CreateChannelReq(ChannelReq):
    api_key: str = Field(default="", max_length=4096, repr=False)


def _channel_row(name):
    row = _db().get_channel(name)
    if row is None:
        raise HTTPException(status_code=404, detail="channel not found")
    return row


def _reload_channels():
    """增删改之后重放注册表并重推开关。渠道开关存的是名字,删了的渠道留在里面无害。"""
    from core.portal_state import load_data_channels
    load_data_channels()
    apply_channel_switches()
    portal_state.BILLING.invalidate()


@router.post("/admin/channels")
def admin_create_channel(req: CreateChannelReq, user=Depends(require_admin)):
    """反代渠道先下线建档，导入 Key 和测试完成后由管理员单独上线。"""
    with catalog.write_lock:
        db = _db()
        try:
            data = channels_mod.validate(req.model_dump(exclude_unset=True, exclude={"api_key"}), db)
        except channels_mod.ChannelError as e:
            raise HTTPException(status_code=400, detail=str(e)) from e
        name = data.pop("name")
        if req.api_key:
            try:
                channel_setup.create_with_key(db, name, data, req.api_key)
            except channels_mod.ChannelError as exc:
                raise HTTPException(400, str(exc)) from exc
        elif data["type"] in provider_plugins.PROVIDERS:
            offline = sorted(set(adapter_mod.disabled_channels()) | {name})
            with db._conn() as conn:
                db.create_channel(name, transaction=conn, **data)
                db.set_setting("disabled_channels", offline, transaction=conn)
            apply_channel_switches()
        else:
            db.create_channel(name, **data)
        _reload_channels()
    return {"ok": True, "name": name, "channel": _db().get_channel(name)}


@router.patch("/admin/channels/{name}")
def admin_update_channel(name: str, req: ChannelReq, user=Depends(require_admin)):
    row = _channel_row(name)
    if not channels_mod.is_data_channel(name):
        raise HTTPException(status_code=400, detail="代码渠道不能在管理台修改")
    body = req.model_dump()
    if "type" not in req.model_fields_set:
        body["type"] = row["type"]
    if "video_specs" not in req.model_fields_set:
        body["video_specs"] = row.get("video_specs")
    if row.get("shared_key") and body["type"] != "openai":
        raise HTTPException(400, "共享渠道不能改成媒体渠道")
    body["name"] = name       # 不支持改名:accounts.channel 挂在名字上,改名等于丢号池
    try:
        data = channels_mod.validate(body, _db(), editing=name)
    except channels_mod.ChannelError as e:
        raise HTTPException(status_code=400, detail=str(e)) from e
    data.pop("name")
    _db().update_channel(name, **data)
    _reload_channels()
    return {"ok": True, "channel": _db().get_channel(name)}


@router.delete("/admin/channels/{name}")
def admin_delete_channel(name: str, user=Depends(require_admin)):
    """删渠道连同它的号池。号挂在渠道名上,渠道没了号就没有任何路径能用到,
    留着只会让号池面板上多一堆无主账号。"""
    _channel_row(name)
    if not channels_mod.is_data_channel(name):
        raise HTTPException(status_code=400, detail="代码渠道不能在管理台删除")
    deleted = pool_state.DB.delete_channel(name)
    _db().delete_channel_config(name)
    _reload_channels()
    return {"ok": True, "name": name, "accounts_deleted": deleted}


class ChannelSwitchReq(BaseModel):
    disabled: bool


@router.patch("/admin/channels/{name}/switch")
def admin_channel_switch(name: str, req: ChannelSwitchReq, user=Depends(require_admin)):
    with catalog.write_lock:
        ad = adapter_mod.get_adapter(name)
        if not ad:
            raise HTTPException(404, "渠道不存在")
        if not req.disabled and not getattr(ad, "plugin_enabled", True):
            raise HTTPException(409, "请先在插件商城启用对应的反代插件")
        off = set(adapter_mod.disabled_channels())
        if req.disabled:
            off.add(name)
        else:
            off.discard(name)
        _db().set_setting("disabled_channels", sorted(off))
        apply_channel_switches()
    return {"ok": True, "disabled": req.disabled}


class RoutingReq(BaseModel):
    priority: int = Field(default=0, ge=-1000, le=1000)
    weight: int = Field(default=1, ge=0, le=1000)


@router.patch("/admin/channels/{name}/routing")
def admin_set_channel_routing(name: str, req: RoutingReq, user=Depends(require_admin)):
    """改一个渠道的 priority / weight。存进 settings.channel_routing(全量映射的一项),
    立刻推进注册表 —— 同一模型挂多个渠道时,谁先谁后、同档怎么分流就看这两个数。"""
    if adapter_mod.get_adapter(name) is None:
        raise HTTPException(status_code=404, detail=f"unknown channel: {name}")
    routing = dict(S.channel_routing())
    routing[name] = {"priority": req.priority, "weight": req.weight}
    try:
        routing = S.validate("channel_routing", routing, known_channels=_channel_names())
    except S.SettingError as e:
        raise HTTPException(status_code=400, detail=str(e)) from e
    _db().set_setting("channel_routing", routing)
    apply_channel_switches()
    return {"ok": True, "name": name, "priority": req.priority, "weight": req.weight,
            "routing": adapter_mod.channel_routing()}


class KeysReq(BaseModel):
    keys: list | None = None
    key: str | None = None


@router.post("/admin/channels/{name}/keys")
def admin_import_channel_keys(name: str, req: KeysReq, user=Depends(require_admin)):
    """给任意 key 池型渠道(代码的或数据的)导 key。与 /admin/import-keys 同一份
    去重逻辑(core/pool_state.import_keys)。"""
    ad = adapter_mod.get_adapter(name)
    if ad is None:
        raise HTTPException(status_code=404, detail=f"unknown channel: {name}")
    if name == "gpt":
        raise HTTPException(status_code=400, detail="GPT OAuth 请使用导入账号入口")
    keys = pool_state.parse_keys(req.model_dump())
    if not keys:
        raise HTTPException(status_code=400, detail="keys required")
    imported, skipped = pool_state.import_keys(ad, keys)
    st = pool_state.DB.stats(name).get(name) or {"total": 0, "by_status": {}}
    return {"ok": True, "channel": name, "imported": imported, "skipped": skipped,
            "total": len(keys), "pool": {"total": st["total"], **(st.get("by_status") or {})}}


class ChannelTestReq(BaseModel):
    model: str | None = None
    stream: bool = False
    prompt: str = Field(default="Reply with the single word: pong", max_length=500)


@router.post("/admin/gpt/import")
def admin_import_gpt(body: dict | list = Body(...), user=Depends(require_admin)):
    """原生 GPT OAuth 导入：写入现有 accounts 号池。

    与 /admin/gpt/import(管理密钥)共用 adapters.gpt 的同一份解析与去重 ——
    两边口径一致，同一个号从两个入口导不会重复入池。
    """
    ad = adapter_mod.get_adapter("gpt")
    if ad is None:
        raise HTTPException(status_code=404, detail="gpt adapter not loaded")
    try:
        result = ad.import_body(pool_state.DB, body)
    except ValueError as e:
        raise HTTPException(status_code=400, detail=str(e)) from e
    st = pool_state.DB.stats("gpt").get("gpt") or {"total": 0, "by_status": {}}
    result["pool"] = {"total": st["total"], **(st.get("by_status") or {})}
    return {"ok": True, "channel": "gpt", **result}


@router.post("/admin/channels/{name}/test")
def admin_test_channel(name: str, req: ChannelTestReq, user=Depends(require_admin)):
    """取号测试并返回耗时、模型和回复片段，不写用户账单。
    默认非流式，反代插件还支持检查完整的 SSE 响应，失败时仅回传脱敏错误。"""
    ad = adapter_mod.get_adapter(name)
    if ad is None:
        raise HTTPException(status_code=404, detail=f"unknown channel: {name}")
    if not getattr(ad, "plugin_enabled", True):
        raise HTTPException(409, "请先在插件商城启用对应的反代插件")
    if req.stream and not getattr(ad, "provider_id", None):
        raise HTTPException(400, "该渠道不支持插件流式测试")
    if not ad.has(adapter_mod.CAP_CHAT) or getattr(ad, "proxy", False):
        raise HTTPException(status_code=400, detail="只有对话型 key 池渠道支持测试")
    model = (req.model or "").strip() or (ad.models[0] if ad.models else "")
    if model not in ad.models:
        raise HTTPException(status_code=400, detail=f"{model} 不是该渠道的模型")
    if not ad.supports_chat(model):
        raise HTTPException(status_code=400, detail=f"{model} 是结构化预测模型，不能做对话测试")
    acct = pool_state.POOL.get_valid_account(name, ad)
    if acct is None:
        raise HTTPException(status_code=503, detail="号池里没有可用账号,先导入 key")
    started = time.time()
    try:
        body = {"max_tokens": 32, "temperature": 0}
        messages = [{"role": "user", "content": req.prompt}]
        if req.stream:
            reply = _test_provider_stream(ad, acct, model, {**body, "messages": messages})
        else:
            reply = ad.chat(acct, messages, stream=False, model=model, body=body)
    except Exception as e:
        # 与网关同一套判定,让坏 key 在这里也退场;但不 raise 到 500
        pool_state.POOL.mark_failure(acct["id"], e, adapter=ad)
        return {"ok": False, "channel": name, "model": model,
                "identity": acct.get("identity"),
                "elapsed_ms": int((time.time() - started) * 1000),
                "error": str(e)[:800]}
    raw = (reply or {}).get("raw") if isinstance(reply, dict) else None
    content = ""
    if isinstance(raw, dict):
        msg = ((raw.get("choices") or [{}])[0].get("message") or {})
        content = msg.get("content") or ""
    return {"ok": True, "channel": name, "model": model,
            "identity": acct.get("identity"),
            "elapsed_ms": int((time.time() - started) * 1000),
            "reply": (content or "")[:200],
            "usage": (raw or {}).get("usage") if isinstance(raw, dict) else None}


def _test_provider_stream(ad, acct, model, body):
    parts, usage, complete = [], None, False

    def capture(line):
        nonlocal usage, complete
        data = line.removeprefix("data:").strip()
        if data == "[DONE]":
            complete = True
            return
        event = json.loads(data)
        usage = event.get("usage") or usage
        for choice in event["choices"]:
            parts.append(choice["delta"].get("content") or "")

    ad.stream_chat(acct, model, body, capture)
    if not complete:
        raise RuntimeError("上游流式响应未完整结束")
    return {"raw": {"choices": [{"message": {"content": "".join(parts)}}], "usage": usage}}


# ---- 模型状态(小时级巡检) ----


# ---- 管理端 · 库备份 ----

@router.get("/admin/backup")
def admin_backup_status(user=Depends(require_admin)):
    """最新一份在哪、多大、几份、下次几点。管理台据此显示「上次备份 N 小时前」——
    没有这个读数,自动备份挂了三个月也没人知道。"""
    from core import backup as backup_mod
    return backup_mod.current_status()


@router.post("/admin/backup")
def admin_backup_now(user=Depends(require_admin)):
    """立刻做一份。给「要动数据库之前先备一份」这个动作一个按钮。"""
    from core import backup as backup_mod
    try:
        done = backup_mod.backup_once(config.DB_PATH, backup_mod.resolve_dir(),
                                      keep=int(S.number("backup_keep")))
    except Exception as e:
        raise HTTPException(status_code=500, detail=f"backup failed: {e}") from e
    return {"ok": True, "name": os.path.basename(done["path"]),
            "size": done["size"], "pruned": done["pruned"],
            "status": backup_mod.current_status()}


# ---- 管理端 · 定价 ----


# ---- 管理端 · 定价 ----

from core.price_rules import Rules, Clock, Effort, Resolution


class PricingReq(BaseModel):
    model_config = ConfigDict(allow_inf_nan=False)
    model_pattern: str
    group_id: int | None = Field(default=None, gt=0, le=2**63 - 1)
    billing_mode: str = "token"
    input_price: float = Field(default=0, ge=0)
    output_price: float = Field(default=0, ge=0)
    cache_read_price: float = Field(default=0, ge=0)
    cache_write_price: float = Field(default=0, ge=0)
    per_request_price: float = Field(default=0, ge=0)
    long_threshold: int = Field(default=0, ge=0, le=2**63 - 1)
    long_input_price: float | None = Field(default=None, ge=0)
    long_output_price: float | None = Field(default=None, ge=0)
    long_cache_read_price: float | None = Field(default=None, ge=0)
    long_cache_write_price: float | None = Field(default=None, ge=0)
    price_rules: Rules = Field(default_factory=Rules)
    notes: str | None = None


class PricePreviewReq(BaseModel):
    rule: PricingReq
    size: Resolution | None = None
    effort: Effort | None = None
    clock: Clock | None = None
    removing: bool = False
    in_tok: int = Field(default=1000, ge=0, le=10**9)
    out_tok: int = Field(default=500, ge=0, le=10**9)
    cache_read: int = Field(default=0, ge=0, le=10**9)
    cache_write: int = Field(default=0, ge=0, le=10**9)
    units: int = Field(default=1, ge=1, le=10**6)


def _validate_price(req, *, partial=False):
    if req.billing_mode not in ("token", "per_request", "free"):
        raise HTTPException(400, "billing_mode must be token|per_request|free")
    if req.group_id is not None and not _db().get_group(req.group_id):
        raise HTTPException(400, "分组不存在")
    pattern = req.model_pattern.strip()
    if (not pattern or len(pattern) > 256 or "*" in pattern[:-1]
            or any(c.isspace() or not c.isprintable() for c in pattern)):
        raise HTTPException(400, "请使用模型 ID 或末尾带一个 * 的前缀")
    data = dict(req.model_dump(exclude_unset=partial), model_pattern=pattern, group_id=req.group_id)
    if "price_rules" not in req.model_fields_set:
        data.pop("price_rules", None)
    else:
        data["price_rules"] = req.price_rules.model_dump(exclude_defaults=True, exclude_none=True)
    return data


@router.post("/admin/pricing/preview")
def admin_price_preview(req: PricePreviewReq, user=Depends(require_admin)):
    try:
        return catalog.preview_change(_db(), portal_state.BILLING, _validate_price(req.rule), req.removing,
                                      req.model_dump(exclude={"rule", "removing"}))
    except ValueError as e:
        raise HTTPException(400, str(e)) from e


class PricingImportReq(BaseModel):
    pricing: list
    replace: bool = False


@router.get("/admin/pricing")
def admin_list_pricing(group_id: int = None, user=Depends(require_admin)):
    rows = _db().list_pricing()
    return {"pricing": [r for r in rows if group_id is None or r["group_id"] == group_id],
            "version": catalog.rule_version(rows), "catalog": pricing_catalog.status()}


def _write_price(actor_id, **kwargs):
    try:
        return catalog.change_price(_db(), portal_state.PRICING, actor_id, **kwargs)
    except catalog.StaleRevision as e:
        raise HTTPException(409, str(e)) from e
    except ValueError as e:
        raise HTTPException(400, str(e)) from e
    except LookupError as e:
        raise HTTPException(404, str(e)) from e


@router.post("/admin/pricing")
def admin_upsert_pricing(req: PricingReq, version: str = None, user=Depends(require_admin)):
    pid = _write_price(user["id"], data=_validate_price(req), version=version)
    return {"ok": True, "id": pid}


@router.delete("/admin/pricing/{pricing_id}")
def admin_delete_pricing(pricing_id: int, version: str = None, user=Depends(require_admin)):
    _write_price(user["id"], remove_id=pricing_id, version=version)
    return {"ok": True}


@router.post("/admin/pricing/import")
def admin_import_pricing(req: PricingImportReq, user=Depends(require_admin)):
    """跳过无效行，其他行在同一事务中合并，写入异常整批回滚。"""
    if req.replace:
        raise HTTPException(400, "仅支持合并导入")
    entries, skipped = [], []
    for index, row in enumerate(req.pricing, 1):
        try:
            data = _validate_price(PricingReq.model_validate(row), partial=True)
            entries.append((index, data))
        except (ValidationError, HTTPException) as e:
            skipped.append({"row": index, "error": e.detail if isinstance(e, HTTPException) else "无效的价格字段"})
    skipped.extend(catalog.import_prices(_db(), portal_state.PRICING, user["id"], entries))
    skipped.sort(key=lambda item: item["row"])
    return {"ok": True, "imported": len(req.pricing) - len(skipped), "skipped": skipped}


# ---- 管理端 · 兑换码 / 订单 / 余额 ----


# ---- 管理端 · 兑换码 / 订单 / 余额 ----

class CodeGenReq(BaseModel):
    count: int = Field(ge=1, le=1000)
    # 邀请码不入账,面额恒 0,所以 value 可以不填;余额码填 0 会被 generate_codes 拒。
    value: float = Field(default=0, allow_inf_nan=False)
    expires_at: int = 0
    notes: str | None = None
    type: str = TYPE_BALANCE     # balance=余额兑换码 | invitation=注册邀请码


@router.get("/admin/codes")
def admin_list_codes(status: str = None, type: str = None, limit: int = Query(100, ge=1),
                     offset: int = Query(0, ge=0, lt=2**63), q: str = Query("", max_length=160),
                     state: Literal["", "usable", "disabled", "used", "expired", "reserved"] = "",
                     source: Literal["", "manual", "order"] = "",
                     user_id: int | None = Query(None, gt=0, lt=2**63),
                     code_id: int | None = Query(None, gt=0, lt=2**63),
                     since: int = Query(0, ge=0, lt=2**63), until: int = Query(0, ge=0, lt=2**63),
                     user=Depends(require_admin)):
    """status 保留存储状态语义，state 与当前使用资格一致。"""
    return _db().code_records(status=status, kind=type, state=state, source=source, q=q.strip(),
                              user_id=user_id, code_id=code_id, since=since, until=until,
                              limit=min(limit, 500), offset=offset)


@router.post("/admin/codes")
def admin_generate_codes(req: CodeGenReq, user=Depends(require_admin)):
    if req.type not in (TYPE_BALANCE, TYPE_INVITATION):
        raise HTTPException(
            status_code=400, detail=f"type must be {TYPE_BALANCE}|{TYPE_INVITATION}")
    # 邀请码的面额一律抹成 0:留一个非零面额在库里,迟早有人照余额码去理解它
    value = 0 if req.type == TYPE_INVITATION else req.value
    try:
        codes = generate_codes(_db(), req.count, value, type=req.type,
                               expires_at=req.expires_at, notes=req.notes)
    except RedeemError as e:
        raise HTTPException(status_code=400,
                            detail={"code": e.code, "message": e.detail}) from e
    return {"ok": True, "codes": codes}


@router.delete("/admin/codes/{code}")
def admin_disable_code(code: str, user=Depends(require_admin)):
    if not _db().disable_code(code.strip().upper()):
        raise HTTPException(status_code=404, detail="code not found or already used")
    return {"ok": True}


@router.get("/admin/orders")
def admin_list_orders(status: str = None, limit: int = 100, offset: int = 0,
                      user=Depends(require_admin), recharge_only: bool = False):
    return {"orders": _db().list_orders(status=status, limit=min(limit, 500),
                                          offset=offset, recharge_only=recharge_only)}


@router.post("/admin/orders/{out_trade_no}/requery")
def admin_requery_order(out_trade_no: str, user=Depends(require_admin)):
    """人工触发一次查单 + 到账。

    自动对账每 600 秒一跳,这个入口给的是「用户在线催单」和「自动路径也没救回来」
    两种情况。它跟 /admin/users/{id}/balance 手工加钱的区别是可审计:
    到账走的还是订单自己的 recharge_code,流水 reason=recharge 且带订单号,
    手工调额那笔 reason=admin,事后对不上任何订单。
    """
    order = _db().get_order_by_trade_no(out_trade_no)
    if order is None:
        raise HTTPException(status_code=404, detail="order not found")
    provider = get_provider(order["provider"])
    if provider is None:
        raise HTTPException(status_code=400,
                            detail=f"provider not loaded: {order['provider']}")
    try:
        res = provider.query_order(out_trade_no)
    except Exception as e:
        raise HTTPException(status_code=502, detail=f"query failed: {e}") from e
    status = (res or {}).get("status")
    credited = False
    if status == "paid":
        credited = orders_mod.settle_query(_db(), order, res)
    return {"ok": True, "upstream_status": status or "unknown",
            "credited": credited,
            "order": _db().get_order_by_trade_no(out_trade_no)}


class BalanceAdjustReq(BaseModel):
    amount: float = Field(allow_inf_nan=False)           # 正=加,负=扣
    notes: str | None = None


@router.post("/admin/users/{user_id}/balance")
def admin_adjust_balance(user_id: int, req: BalanceAdjustReq,
                         user=Depends(require_admin)):
    """管理员调额。走 credit(),流水可查。amount 可正可负。"""
    target = _db().get_user(user_id)
    if not target:
        raise HTTPException(status_code=404, detail="user not found")
    if req.amount == 0:
        raise HTTPException(status_code=400, detail="amount must not be zero")
    idem = f"admin:{user['id']}:{user_id}:{int(time.time() * 1000)}"
    try:
        row, _ = credit(user_id, req.amount, REASON_ADMIN, idem,
                        meta={"by": user["id"], "notes": req.notes})
    except wallet.Conflict as exc:
        raise HTTPException(400, str(exc)) from exc
    portal_state.BILLING.invalidate()
    return {"ok": True, "balance": row.get("balance_after")}


@router.get("/admin/ledger/records")
def admin_ledger_records(user_id: int | None = Query(None, gt=-(2**63), lt=2**63),
                         entry_id: int | None = Query(None, gt=0, lt=2**63),
                         q: str = Query("", max_length=256), reason: str = Query("", max_length=64),
                         direction: Literal["", "in", "out", "zero"] = "",
                         since: int = Query(0, ge=0, lt=2**63), until: int = Query(0, ge=0, lt=2**63),
                         limit: int = Query(20, ge=1, le=100), offset: int = Query(0, ge=0, lt=2**63),
                         user=Depends(require_admin)):
    if user_id == 0:
        raise HTTPException(422, "主体编号不能为 0")
    return _db().ledger_records(user_id=user_id, entry_id=entry_id, reason=reason, direction=direction,
                                q=q.strip(), since=since, until=until, limit=limit, offset=offset)


@router.get("/admin/ledger")
def admin_user_ledger(user_id: int, limit: int = 100, offset: int = 0,
                      user=Depends(require_admin)):
    return {"entries": _db().list_ledger(user_id, limit=min(limit, 500),
                                           offset=offset)}


# ---- 管理端 · 全站用量日志 / 看板 ----


# ---- 管理端 · 全站用量日志 / 看板 ----

def _admin_usage_scope(email, user_id):
    """email 与 user_id 二选一定位用户。未命中邮箱时用 0 表示空集，负编号已用于企业。
    列表、统计与导出使用相同条件。"""
    if email:
        u = _db().get_user_by_email(email.lower().strip())
        return u["id"] if u else 0
    return user_id


class UsageSearch(BaseModel):
    mode: Literal["free","token","per_request"] | None = None
    policy: Literal["balance","subscription","free","quota"] | None = None
    group_id: int | None = Field(None, gt=0, lt=2**63)
    account_id: int | None = Field(None, gt=0, lt=2**63)
    stream: bool | None = None
    effort: Effort | None = None
    resolution: Resolution | None = None
    min_cost: float | None = Field(None, ge=0, le=10**12)
    max_cost: float | None = Field(None, ge=0, le=10**12)
    min_tokens: int | None = Field(None, ge=0, le=10**15)
    max_tokens: int | None = Field(None, ge=0, le=10**15)
    max_ms: int | None = Field(None, ge=0, le=2**31)
    max_first_ms: int | None = Field(None, ge=0, le=2**31)
    keyword: str | None = Field(None, max_length=150)
    client_ip: str | None = Field(None, max_length=64)


@router.get("/admin/usage/metrics")
def usage_metrics(light: bool = False, user=Depends(require_admin)):
    from core import usage_reports
    now = int(time.time())
    c = _db()._conn()
    data = usage_reports.pace(c, now)
    if not light:
        data.update(usage_reports.traffic(c, now))
    return data


@router.get("/admin/usage")
def admin_usage(limit: int = 50, offset: int = 0, user_id: int = None,
                email: str = None, api_key_id: int = None, model: str = None,
                channel: str = None, since: int = None, until: int = None,
                end_reason: str = None, request_id: str = None,
                slow_ms: int = Query(None, ge=0, le=2147483647),
                first_ms: int = Query(None, ge=0, le=2147483647), search: UsageSearch = Depends(), user=Depends(require_admin)):
    """全站用量日志,带邮箱与密钥名。这是「谁在半夜刷了 3000 次」「这个渠道
    今天是不是一直 eof」这类问题的唯一入口 —— 原先只有用户看自己那 50 条。"""
    limit = max(1, min(int(limit), 500))
    f = _usage_filters(model, channel, since, until, end_reason, api_key_id, request_id)
    f.update(user_id=_admin_usage_scope(email, user_id), slow_ms=slow_ms, first_ms=first_ms,
             **search.model_dump(exclude_none=True))
    offset = max(0, offset)
    rows, totals = _db().usage_page(limit=limit, offset=offset, with_user=True, **f)
    return {"logs": rows, "total": totals["requests"], "limit": limit,
            "offset": offset, "totals": totals}


@router.get("/admin/usage/live")
def admin_live_usage(user=Depends(require_admin)):
    """号池筛选区的全站读数，不受日志筛选影响。"""
    return _live_usage_snapshot()


@router.get("/admin/usage/export.csv")
def admin_usage_export(user_id: int = None, email: str = None, api_key_id: int = None,
                       model: str = None, channel: str = None, since: int = None,
                       until: int = None, end_reason: str = None,
                       request_id: str = None,
                       slow_ms: int = Query(None, ge=0, le=2147483647),
                       first_ms: int = Query(None, ge=0, le=2147483647), search: UsageSearch = Depends(), user=Depends(require_admin)):
    f = _usage_filters(model, channel, since, until, end_reason, api_key_id, request_id)
    f.update(user_id=_admin_usage_scope(email, user_id), slow_ms=slow_ms, first_ms=first_ms,
             **search.model_dump(exclude_none=True))
    rows = _db().export_usage(limit=_CSV_MAX, with_user=True, **f)
    return _usage_csv(rows, with_user=True,
                      filename=f"site-usage-{_date.today().isoformat()}.csv")


@router.get("/admin/stats")
def admin_stats(days: int = 14, user=Depends(require_admin)):
    """看板:今日 / 近 7 天 / 近 30 天三个窗口的经营读数、日序列、按渠道/模型/用户
    的消耗排行、用户增长与余额负债。全部来自 usage_logs / credit_ledger / orders /
    users 四张已有的表,没有新的写路径。"""
    return operations_report.dashboard(_db(), now=int(time.time()), days=max(1, min(int(days), 90)))
