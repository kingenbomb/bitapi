#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""共享上游 Key。先验活，再将账号、渠道及适用的奖励一起提交。"""
import http.client
import json
import re
import sqlite3
import time
import urllib.request
from contextlib import nullcontext
from urllib.parse import urlsplit

from core import adapter as adapter_mod
from core import channels
from core import db as dbmod
from core import pool_state
from core import site_settings as S
from core.adapter import CAP_CHAT
from core.credit import credit, publish_balance_change
from core.hooks import emit

# 流水 reason(与 core/credit.py 里那组约定并列)
REASON_SHARE = "share_key"

# key 形状的粗筛。真正的判据是上游答不答,这里只挡明显不是 key 的输入
# (空串、超长、带空白的复制粘贴),免得把一次网络往返浪费在显然的垃圾上。
KEY_MIN_LEN, KEY_MAX_LEN = 8, 512


class ShareError(ValueError):
    """可预期的失败:开关关着、渠道不收、key 重复、key 验不过。

    调用方(portal 路由)把它翻成 400 —— 这类都是「用户这次没成」,不是服务端故障。
    """


# ---- 规则 ----

def settings():
    """当前生效的共享规则 {enabled, amount, channels, max_per_user}。"""
    return S.share_rewards()


def plugin_state(conn):
    """在同一份快照中读取安装标记与规则。兼容已经配置过共享的站点。"""
    saved = {r["key"]: json.loads(r["value"]) for r in conn.execute(
        "SELECT key,value FROM settings WHERE key IN ('share_rewards','plugin_shared_key')")}
    policy = S.share_rewards(stored=saved.get("share_rewards", S.share_reward_defaults()))
    installed = saved.get("plugin_shared_key", "share_rewards" in saved or policy["enabled"])
    if not installed:
        policy["enabled"] = False
    return {"id": "shared-key", "installed": installed, "policy": policy}


def update_plugin(db, action, policy=None, known_channels=(), *, transaction=None):
    """安装及卸载只变更规则，不移除号池、贡献记录或奖励。"""
    with (nullcontext(transaction) if transaction is not None else db._conn()) as conn:
        if transaction is None:
            conn.execute("BEGIN IMMEDIATE")
        state = plugin_state(conn)
        rules = state["policy"]
        if action == "legacy":
            # 老版管理 API 初次配置等同安装。显式卸载后必须先通过商城重新安装。
            if not state["installed"] and conn.execute(
                    "SELECT 1 FROM settings WHERE key='plugin_shared_key'").fetchone():
                raise ShareError("请先在插件商城安装共享 Key")
            rules = policy
        else:
            if (action == "install") == state["installed"]:
                raise ShareError("插件安装状态已变化，请刷新后重试")
            if action == "configure":
                rules = S.validate("share_rewards", policy, known_channels=known_channels)
                if rules["enabled"] != state["policy"]["enabled"]:
                    raise ShareError("请通过插件开关启用或停用共享 Key")
            elif action == "enable":
                if policy != rules:
                    raise ShareError("共享规则已变化，请刷新后确认")
                rules = S.validate("share_rewards", dict(rules, enabled=True),
                                   known_channels=known_channels)
            elif action in ("install", "disable", "uninstall"):
                rules["enabled"] = False
            else:
                raise ShareError("不支持的插件操作")
            conn.execute("INSERT OR REPLACE INTO settings(key,value) VALUES('plugin_shared_key',?)",
                         (json.dumps(action != "uninstall"),))
        conn.execute("INSERT OR REPLACE INTO settings(key,value) VALUES('share_rewards',?)",
                     (json.dumps(rules),))
        return plugin_state(conn)


def _shareable(ad):
    """这个渠道收不收共享 key。

    只要「key 池型 + 支持对话」的渠道:proxy=True 的是上游自带号池的转发型,
    往里塞 key 没有意义;不支持对话的(纯向量 / 账号管理型)同理。
    """
    if ad is None or getattr(ad, "proxy", False) or getattr(ad, "provider_id", None):
        return False
    if not ad.has(CAP_CHAT):
        return False
    return callable(getattr(ad, "key_identity", None))


def reward_channels():
    """管理台可选的站点奖励渠道，与提交入口共用可接收 Key 的判断。"""
    return sorted(n for n, ad in adapter_mod.enabled_adapters().items()
                  if _shareable(ad) and not getattr(ad, "shared_key", False))


def allowed_channels(cfg=None):
    """允许共享的渠道名。设置里填了就用填的(顺带滤掉已不存在的),
    留空 = 所有 key 池型对话渠道。"""
    cfg = cfg or settings()
    return sorted(n for n, ad in adapter_mod.enabled_adapters().items()
                  if _shareable(ad) and (not cfg["channels"] or n in cfg["channels"]
                                        or getattr(ad, "shared_key", False)))


def reward_count(user_db, user_id):
    """该用户已拿到奖励的 key 把数(数流水,不是另存计数)。"""
    return user_db.count_ledger(user_id, reason=REASON_SHARE)


# ---- 验活 ----

def probe(ad, key, model=None):
    """用这把 key 发一次最小请求,确认上游认它。返回验活用的模型名。

    走的是 adapter.chat —— 与网关取号后转发完全同一条路,能验出「格式对但上游
    拒收」(401/402/403)与「模型名不对」(400)这些只有真发一次才看得见的问题。
    失败把上游原话包进 ShareError,让用户知道是 key 的问题还是模型的问题。
    """
    model = (model or "").strip() or (ad.models[0] if ad.models else "")
    if not model:
        raise ShareError("该渠道没有可用于验活的模型,请先在管理台配模型清单")
    acct = {"secret": {"api_key": key}}
    try:
        if getattr(ad, "shared_key", False):
            ad.verify_key(key, model)
        else:
            ad.chat(acct, [{"role": "user", "content": "ping"}], stream=False,
                    model=model, body={"max_tokens": 1, "temperature": 0})
    except Exception as e:
        if getattr(ad, "shared_key", False):
            status = getattr(e, "code", None)
            detail = f"HTTP {status}" if isinstance(status, int) else "请核对端点和允许的对话模型"
        else:
            detail = str(e).replace(key, "***")[:200]
        raise ShareError(f"key 验活失败：{detail}") from None
    return model


# ---- 主流程 ----

def _endpoint(value):
    base = str(value or "").strip().rstrip("/")
    if not base:
        return ""
    try:
        url = urlsplit(base)
        if (url.scheme != "https" or not url.hostname or url.username is not None
                or url.password is not None or url.port == 0 or any(ch in base for ch in "?#\\")
                or any(ord(ch) < 33 or ord(ch) == 127 for ch in base)):
            raise ValueError
    except ValueError:
        raise ShareError("端点需为公网 HTTPS 地址，不可包含账号、密码、查询参数或片段") from None
    return base.removesuffix("/chat/completions")


_MODEL_ID = re.compile(r"[a-zA-Z0-9][a-zA-Z0-9._:/+@-]{0,159}")


def _discover_model(ad, key):
    req = urllib.request.Request(ad.api_base + "/models",
                                 headers={"Authorization": "Bearer " + key, "Accept": "application/json"})
    try:
        with ad._open(req, 12) as response:
            data = response.read(256 * 1024 + 1)
        if len(data) <= 256 * 1024:
            for item in json.loads(data)["data"]:
                model = item.get("id") if isinstance(item, dict) else None
                if isinstance(model, str) and _MODEL_ID.fullmatch(model):
                    return model
    except (OSError, ValueError, TypeError, KeyError, RuntimeError, http.client.HTTPException):
        pass
    raise ShareError("无法读取此 Key 的模型列表，请填写它允许的对话模型")


def _new_channel(name, base, key, model):
    if not base:
        raise ShareError("未知渠道，请填写端点地址")
    try:
        channels.validate_name(name)
    except channels.ChannelError as e:
        raise ShareError(str(e)) from e
    existing = {m.casefold() for n, ad in adapter_mod.all_adapters().items()
                if n != name for m in ad.models}
    if name in existing:
        raise ShareError("该名称已被模型使用，请更换渠道名")
    if not model:
        model = _discover_model(channels.build({"name": name, "base_url": base, "shared_key": True}), key)
    if not _MODEL_ID.fullmatch(model):
        raise ShareError("请输入有效的上游模型 ID")
    alias = f"shared/{name}/{model}"
    if alias.casefold() in existing:
        raise ShareError("此模型标识已被占用，请更换渠道名")
    return {"name": name, "base_url": base, "models": [alias],
            "model_map": {alias: model}, "shared_key": True}


def _check_policy(cfg, ad):
    if not cfg["enabled"]:
        raise ShareError("共享功能未开启")
    if ad.name in adapter_mod.disabled_channels():
        raise ShareError("该渠道已下线")
    if not _shareable(ad):
        raise ShareError(f"{ad.name} 不支持共享 key")
    if not getattr(ad, "shared_key", False) and cfg["channels"] and ad.name not in cfg["channels"]:
        raise ShareError(f"{ad.name} 不在允许共享的渠道里")


def submit(user_db, user_id, channel, key, *, endpoint="", model=""):
    cfg = settings()
    if not cfg["enabled"]:
        raise ShareError("共享功能未开启")
    name = channel.strip().lower()
    key = str(key or "").strip()
    if not (KEY_MIN_LEN <= len(key) <= KEY_MAX_LEN) or not all(33 <= ord(c) <= 126 for c in key):
        raise ShareError(f"key 长度需在 {KEY_MIN_LEN}~{KEY_MAX_LEN} 之间且不含空白")
    base = _endpoint(endpoint)
    model = model.strip()
    stored = user_db.get_channel(name)
    ad = channels.build(stored) if stored else adapter_mod.get_adapter(name)
    new = None
    if ad is None:
        if name in adapter_mod.disabled_channels():
            raise ShareError("该渠道已下线")
        new = _new_channel(name, base, key, model)
        ad = channels.build(new)
    _check_policy(cfg, ad)
    shared = getattr(ad, "shared_key", False)
    if shared and not base:
        raise ShareError("请填写此共享渠道的端点地址")
    if base and base != getattr(ad, "api_base", "").rstrip("/"):
        raise ShareError("同名渠道的端点不同，请核对地址或更换渠道名")
    if shared and model and model != ad.upstream_model(ad.models[0]):
        raise ShareError("此渠道已绑定其他对话模型，请核对模型或更换渠道名")

    identity = ad.key_identity(key)
    if pool_state.DB.get_by_identity(name, identity):
        raise ShareError("这把 key 已经在号池里了")
    if not shared and cfg["max_per_user"] and reward_count(user_db, user_id) >= cfg["max_per_user"]:
        raise ShareError("已达每人奖励上限")
    verified = probe(ad, key)
    meta = {"shared_by": int(user_id), "shared_at": int(time.time()), "probe_model": verified,
            "source": "user_share", "shared_key": shared}
    ledger = None
    # 号池与用户库共用一个 SQLite 文件。网络请求完成后才取写锁。
    with user_db._conn() as conn:
        conn.execute("BEGIN IMMEDIATE")
        cfg = plugin_state(conn)["policy"]
        _check_policy(cfg, ad)
        amount = 0 if shared else cfg["amount"]
        current = user_db._row(conn.execute("SELECT * FROM channels WHERE name=?", (name,)).fetchone())
        if new and not current:
            if conn.execute("SELECT 1 FROM accounts WHERE channel=? LIMIT 1", (name,)).fetchone():
                raise ShareError("渠道已有号池，请更换名称")
            user_db.create_channel(**new, transaction=conn)
        elif new and current:
            if (not current["shared_key"] or current["models"] != ad.models
                    or channels.build(current).describe() != ad.describe()):
                raise ShareError("同名渠道已创建且配置不同，请核对渠道信息")
        elif current != stored:
            raise ShareError("验活期间渠道配置已更新，请重新提交")

        if amount and cfg["max_per_user"]:
            count = conn.execute("SELECT count(*) FROM credit_ledger WHERE user_id=? AND reason=?",
                                 (user_id, REASON_SHARE)).fetchone()[0]
            if count >= cfg["max_per_user"]:
                raise ShareError("已达每人奖励上限")
        try:
            pool_state.DB.insert_account(name, identity, {"api_key": key}, meta, dbmod.ST_ACTIVE,
                                         transaction=conn)
        except sqlite3.IntegrityError:
            raise ShareError("这把 key 已经在号池里了") from None
        if amount:
            ledger, created = credit(user_id, amount, reason=REASON_SHARE,
                                     idem_key=f"sharekey:{name}:{identity}",
                                     meta={"channel": name, "identity": identity}, transaction=conn)
            if not created:
                raise ShareError("这把 key 已经被收录过了")

    if new:
        channels.sync_channel(user_db, name)
    if ledger:
        publish_balance_change(ledger)
    emit("share.key_accepted", user_id=int(user_id), channel=name, identity=identity, amount=float(amount))
    return {"ok": True, "channel": name, "identity": identity, "reward": float(amount),
            "probe_model": verified, "shared_key": shared}


# ---- 视图 ----

def my_summary(user_db, user_id, limit=50):
    """用户侧「我的共享」:规则 + 我交过哪些 + 拿了多少。"""
    cfg = settings()
    rows = pool_state.DB.list_shared(user_id=user_id, limit=limit)
    items = []
    for r in rows:
        meta = r.get("meta") or {}
        items.append({
            "identity": r.get("identity"),
            "channel": r.get("channel"),
            "shared_key": bool(meta.get("shared_key")),
            "status": r.get("status"),
            "shared_at": (meta or {}).get("shared_at") or r.get("created_at"),
            "probe_model": (meta or {}).get("probe_model") or "",
        })
    allowed = allowed_channels(cfg)
    shared_endpoints = {n: adapter_mod.get_adapter(n).api_base for n in allowed
                        if getattr(adapter_mod.get_adapter(n), "shared_key", False)}
    return {"enabled": cfg["enabled"], "amount": cfg["amount"], "shared_endpoints": shared_endpoints,
            "channels": allowed, "max_per_user": cfg["max_per_user"],
            "rewarded_count": reward_count(user_db, user_id),
            "earned": user_db.ledger_sum(user_id, reason=REASON_SHARE),
            "items": items}


def contributions(limit=200):
    """管理侧:最近由用户共享进来的 key(不含 key 明文,只给脱敏 identity)。"""
    out = []
    for r in pool_state.DB.list_shared(limit=limit):
        meta = r.get("meta") or {}
        out.append({
            "channel": r.get("channel"), "identity": r.get("identity"),
            "status": r.get("status"), "shared_by": (meta or {}).get("shared_by"),
            "shared_at": (meta or {}).get("shared_at") or r.get("created_at"),
            "probe_model": (meta or {}).get("probe_model") or "",
        })
    return out
