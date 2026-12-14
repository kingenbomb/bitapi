#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""
Adapter 抽象基类 + 注册表。

每个网站号池实现一个 Adapter,声明 capabilities(需要哪些维护)+ 实现方法。
调度器和面板读 capabilities/columns 动态适配,加新网站零改动主程序。
"""
import random
import threading
from abc import ABC
from functools import lru_cache

from core.routing import RouteIndex

# 能力标记
CAP_REFRESH = "refresh_token"   # token 会过期,需要刷新
CAP_BALANCE = "balance"         # 有余额/额度概念
CAP_HEALTH = "health"           # 支持存活检测
CAP_REGISTER = "auto_register"  # 支持自动注册补号
CAP_CHAT = "chat"               # 支持对话(网关转发)

# 计量模式(billing_mode)—— 决定该渠道的用量/token 从哪来,供计量层归一。
#   upstream    = 上游返回标准 usage(官方正版反代、inceptionlabs 等),直接采信
#   estimate    = 上游不返回 usage(自建中转、逆向接口),用 tiktoken 估算 in/out
#   per_request = 无 token 概念(图/视频生成 oreate),按次计量,tokens 恒 0
BILL_UPSTREAM = "upstream"
BILL_ESTIMATE = "estimate"
BILL_PER_REQUEST = "per_request"


class GenerationSubmittedError(RuntimeError):
    """生成任务已被上游受理，但最终结果未知；网关不得换号重复提交。"""

    def __init__(self, task_id, channel, message):
        self.task_id = task_id
        self.channel = channel
        super().__init__(message)


class Adapter(ABC):
    # --- 子类必须覆盖 ---
    name = "base"                 # channel 名(唯一)
    capabilities = []             # 见 CAP_*
    models = []                   # 对外暴露的 OpenAI 模型名
    columns = []                  # 面板列: [{"key","label","type"}]
    refresh_interval = 0          # token 刷新周期(秒),0=不刷
    proxy = False                 # True=转发型(自带号池,请求原样透传给上游引擎)
    streaming = False             # True=取号后自产 OpenAI SSE(navos),实现 stream_chat
    plugin_enabled = True         # 插件开关与管理员手动下线相互独立
    exhausted_is_dead = False     # 额度耗尽是否视为永久失效(由渠道声明)
    billing_mode = BILL_ESTIMATE  # 计量模式(见 BILL_* 常量);逆向渠道默认估算
    # True = 透传型 key 池:key 长期有效,没有 token/余额/配额这些我们能判的本地状态。
    # 这种渠道里「上游此刻不好」和「这把 key 坏了」是两件事,而我们只看得见前者 ——
    # 所以除了上游明说的凭据失效(401/402/403 与 terminal 标记),一律不改状态,只轮换。
    # 见 core/pool.mark_failure / mark_exhausted。
    stateless_keys = False

    def has(self, cap):
        return cap in self.capabilities

    def supports_chat(self, model):
        """模型是否可进入对话体验；混合协议渠道按模型覆盖。"""
        return self.has(CAP_CHAT)

    # --- 账号生命周期(按 capabilities 选择实现) ---

    def register(self):
        """注册一个新账号。返回 {identity, secret, meta} 或 None。"""
        raise NotImplementedError

    def login(self, acct):
        """用凭证登录换 token。返回 {token, token_exp, ...} 或抛异常。"""
        raise NotImplementedError

    def refresh_token(self, acct):
        """确保 token 有效(过期则重登)。返回 {token, token_exp}。默认走 login。"""
        return self.login(acct)

    def balance(self, acct):
        """查余额。返回 float 或 None。"""
        return None

    def health(self, acct):
        """存活检测。返回 True/False。"""
        return True

    # --- 网关对话 ---

    def chat(self, acct, messages, stream=False, model=None, on_token=None, body=None):
        """
        普通型 adapter:用某账号发起一次 OpenAI 对话。
          body = 完整 OpenAI 请求(含 tools/tool_choice 等);需要透传 tools 的 adapter 用它。
          返回: str 或 {"content": str, "reasoning": str|None, "raw": dict}
            raw = 完整 OpenAI 响应(含 tool_calls);server 优先用 raw 原样返回。
          stream=True 时逐段调 on_token(text, kind),kind ∈ {"content","reasoning"}
        """
        raise NotImplementedError

    def proxy_chat(self, body, stream=False, on_sse=None):
        """
        转发型 adapter(proxy=True):把完整 OpenAI 请求 body 原样透传给上游引擎。
          非流式: 返回上游的完整 OpenAI JSON dict(含 tool_calls 等,不做任何改写)
          stream=True: 逐条 SSE 行调 on_sse(line_str),原样转发
        """
        raise NotImplementedError


# ---- 注册表 ----

_REGISTRY = {}
_ROUTE_LOCK = threading.Lock()
# 被下线的渠道名。注册表本身不读库 —— 值由 core/portal_state.apply_channel_switches()
# 从 settings 推进来(启动一次 + 每次管理台改设置),免得把 settings/DB 那条链
# 拉进这个纯模块。
_DISABLED = set()
_MODEL_POLICIES = {}


def set_model_policies(policies):
    global _MODEL_POLICIES
    with _ROUTE_LOCK:
        _MODEL_POLICIES = policies
        _compile_routes.cache_clear()


def configured_models():
    return tuple(_MODEL_POLICIES)


def model_policy(model):
    return _MODEL_POLICIES.get(model, {})


def route_enabled(channel, model):
    """检查单模型开关。共享渠道名是首个模型的别名，也要受同样限制。"""
    def allowed(name):
        policy = model_policy(name)
        return policy.get("published", True) and channel not in policy.get("disabled_channels", ())

    if not allowed(model):
        return False
    ad = _REGISTRY.get(channel)
    if model == channel and (getattr(ad, "shared_key", False) or getattr(ad, "provider_id", None)) and ad.models:
        return allowed(ad.models[0])
    return True


def listed_models(ad, group_id, *, discovered_only=False):
    names = ad.models
    if hasattr(ad, "public_models"):
        entries = ad.public_models(group_id)
        # 空号池仍可在控制台配置预置型号。有发现结果时严格按账号分组过滤。
        if entries or discovered_only or ad.public_models(None):
            names = [entry["slug"] for entry in entries]
    return [m for m in names if route_enabled(ad.name, m)]


def media_kind(ad, name, price):
    """广场和体验页共用能力判定，不能由展示渠道推测媒体能力。"""
    from core import openai_images
    kind = getattr(ad, "kind", "")
    if ad.name == "gpt":
        from core.gpt_web import MODEL
        if name == MODEL:
            return "image"
    if openai_images.supports(ad, name):
        return "image"
    if kind == "generation":
        kind = ad.model_kind(name)
    elif callable(getattr(ad, "speech", None)):
        kind = "speech"
    if kind in ("video", "speech") and price.get("billing_mode") == "token":
        return None
    return kind if kind in ("image", "video", "speech") else None


def register_adapter(adapter):
    with _ROUTE_LOCK:
        _REGISTRY[adapter.name] = adapter
        _compile_routes.cache_clear()


def replace_data_adapters(previous, adapters):
    """Publish a complete channel snapshot so unrelated routes never disappear on reload."""
    global _REGISTRY
    with _ROUTE_LOCK:
        _REGISTRY = {n: ad for n, ad in _REGISTRY.items() if n not in previous} | adapters
        _compile_routes.cache_clear()


def unregister_adapter(name):
    """数据渠道被删或改名时摘掉。代码渠道不会走这里 —— 它们 import 即注册,
    进程活着就一直在。返回是否真的摘掉了什么。"""
    with _ROUTE_LOCK:
        _compile_routes.cache_clear()
        return _REGISTRY.pop(name, None) is not None


def get_adapter(name):
    return _REGISTRY.get(name)


def all_adapters():
    """注册表全量,含已下线的渠道。号池维护(巡检 / 面板 / 导号)用这个 ——
    「下线」是对用户下线,不是把这批账号从管理面板上藏起来。"""
    return dict(_REGISTRY)


def set_disabled_channels(names):
    """设置下线渠道,返回规范化后的列表。名字的存在性由写入侧
    (site_settings.validate)校验;这里认不出的名字留着也只是没有效果。"""
    global _DISABLED
    with _ROUTE_LOCK:
        _DISABLED = {str(n).strip() for n in (names or []) if str(n).strip()}
        _compile_routes.cache_clear()
        return sorted(_DISABLED)


def disabled_channels():
    return sorted(_DISABLED)


def enabled_adapters():
    """用户侧看得到、调得通的渠道。模型清单与模型广场用这个。"""
    with _ROUTE_LOCK:
        return {n: ad for n, ad in _REGISTRY.items() if n not in _DISABLED and getattr(ad, "plugin_enabled", True)}


# ---- 路由:一个模型可以挂多个渠道 ----
#
# 渠道级 priority / weight 由 core/portal_state.apply_channel_routing() 从 settings
# 推进来(与下线开关同一条路),注册表本身不读库。
#   priority 高的先试,失败(没号 / 换遍号仍失败 / 上游限流)再降到下一档;
#   同一档内按 weight 随机分流;weight 0 的排到该档末尾只当兜底。
# 缺省 priority 0、weight 1 —— 什么都不配就是「挂在同一模型上的渠道均分」。

_ROUTING = {}
_RNG = random.Random()
DEFAULT_PRIORITY, DEFAULT_WEIGHT = 0, 1


def set_channel_routing(mapping):
    """设置各渠道的 {priority, weight}。认不出的渠道名留着也只是没有效果。"""
    global _ROUTING
    out = {}
    for name, cfg in (mapping or {}).items():
        if not isinstance(cfg, dict):
            continue
        try:
            pr = int(cfg.get("priority", DEFAULT_PRIORITY))
            wt = int(cfg.get("weight", DEFAULT_WEIGHT))
        except (TypeError, ValueError):
            continue
        out[str(name).strip()] = {"priority": pr, "weight": max(0, wt)}
    with _ROUTE_LOCK:
        _ROUTING = out
        _compile_routes.cache_clear()
        return channel_routing()


def channel_routing():
    return {k: dict(v) for k, v in _ROUTING.items()}


def routing_of(name):
    """(priority, weight),没配就是默认。"""
    cfg = _ROUTING.get(name) or {}
    return (int(cfg.get("priority", DEFAULT_PRIORITY)),
            int(cfg.get("weight", DEFAULT_WEIGHT)))


@lru_cache(maxsize=1)
def _compile_routes(channels):
    return RouteIndex(channels, route_enabled, routing_of)


def _routes():
    # GPT 发现和第三方适配器可直接替换或修改 models，不能只按渠道名缓存。
    # 配置写入与编译互斥，发布后无需持锁抽签，也不缓存本次请求抽中的渠道。
    with _ROUTE_LOCK:
        return _compile_routes(tuple((n, tuple(ad.models)) for n, ad in _REGISTRY.items()
                                     if n not in _DISABLED and getattr(ad, "plugin_enabled", True)))


def model_routes(model, rng=None):
    """按优先级降序，同档按权重不放回抽签，零权重渠道只兜底。"""
    return _routes().order(model, rng or _RNG)


def primary_channel(model):
    """确定性目录归属，不能代替实际请求调度。"""
    return _routes().primary.get(model)


def model_to_channel():
    """保持原有独立字典契约，调用者改动不会污染调度索引。"""
    return _routes().primary.copy()
