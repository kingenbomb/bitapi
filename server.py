#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""
bit-api 统一网关 —— FastAPI:OpenAI 端点 + 管理 API + 上报。

  POST /v1/chat/completions   OpenAI 兼容(按 model 路由到 channel,取号+切号)
  POST /v1/messages           Anthropic Messages 兼容(内部归一到 OpenAI 执行层)
  GET  /v1/models             聚合所有 channel 的模型
  GET  /admin/stats           各渠道号池统计
  GET  /admin/accounts        账号列表
  POST /admin/accounts        本地注册 worker 上报入库
"""
import asyncio
import json
import copy
import queue
import random
import re
import secrets
import string
import os
import subprocess
import sys
import tempfile
import threading
import time
from contextlib import asynccontextmanager

from anyio import CancelScope
from fastapi import Depends, FastAPI, Header, HTTPException, Request, WebSocket
from fastapi.exceptions import RequestValidationError
from fastapi.responses import HTMLResponse
from starlette.concurrency import run_in_threadpool

import config
from core import auth
from core import db as dbmod
from core import metering, subscriptions, wallet
from core import scrub as scrubmod
from core import throttle
from core.adapter import (GenerationSubmittedError, all_adapters,
                          enabled_adapters, get_adapter, model_routes,
                          model_to_channel, listed_models)
from core.pool_state import DB, POOL, import_keys, parse_keys
from core.scheduler import scan_once, scanner_loop
from core import model_status
from core import sse
from core.stream_forwarding import (
    BilledStreamingResponse as _BilledStreamingResponse, billed_stream as _billed_stream,
    forward, relay_frame, sniff_usage as _sniff_usage)
from core import portal_state
# 协议翻译挪到 core/protocol/(纯函数,不依赖 FastAPI)。这里保留同名别名,
# 本文件里的调用点不用跟着改;新代码建议直接 from core.protocol import ...
from core.protocol.anthropic import (
    _anthropic_event, _anthropic_message_from_openai, _anthropic_stop,
    _anthropic_stream, _anthropic_to_openai, _anthropic_usage,
    _content_text, _extract_output_text, _image_part, _user_content)
from core.protocol.responses import (
    _flatten_parts, _openai_to_response, _part_to_chat, _response_shell,
    _responses_stream, _responses_to_openai, _responses_usage, _rid)
from core.portal_state import (BILLING, PRICING, apply_channel_switches,
                               ensure_default_group,
                               init_pricing_catalog, load_data_channels,
                               load_payment_providers, load_plugins,
                               refresh_pricing_catalog)
from core.billing import InsufficientBalanceError, KeyQuotaError, RateLimitError
from routers.web_assets import router as web_router
from routers.portal_shared import optional_user as portal_optional_user
from routers.portal import (current_user as portal_current_user,
                            router as portal_router)

# 触发 adapter 注册(import 即注册)
import adapters.gpt  # noqa: F401  (原生 GPT/Codex OAuth 号池与 Responses 转换)


@asynccontextmanager
async def lifespan(app):
    # 默认密钥 + 非回环监听 = 没有密码。main.py 已经查过一遍;这里再查是给
    # `uvicorn server:app --host 0.0.0.0` 这种绕开 main.py 的起法 —— README 里正是这么写的。
    from core import preflight
    ok, problems = preflight.check()
    if not ok:
        raise RuntimeError("拒绝启动:" + " ".join(problems))
    from core import privacy
    await asyncio.to_thread(wallet.startup, portal_state.USER_DB)
    await asyncio.to_thread(privacy.maintain, portal_state.USER_DB, True)
    # 确保默认套餐组存在(新用户注册分配)
    try:
        g = ensure_default_group()
        print(f"[bitapi] 默认套餐组: {g['name']}(id={g['id']})", flush=True)
    except Exception as e:
        print(f"[bitapi] 默认组初始化失败: {e}", flush=True)
    # 定价价目表(内置目录价 + LiteLLM 补充价)
    try:
        st = init_pricing_catalog()
        print(f"[bitapi] 定价目录: {st['entries']} 条(来源 {st['source']})", flush=True)
    except Exception as e:
        print(f"[bitapi] 定价目录初始化失败: {e}", flush=True)
    # 数据渠道(管理台建的 OpenAI 兼容上游)先进注册表,再套开关 —— 开关校验要认得
    # 这些名字。代码渠道在上面 import 时已经注册。
    try:
        loaded_ch = load_data_channels()
        if loaded_ch:
            print(f"[bitapi] 数据渠道: {', '.join(loaded_ch)}", flush=True)
    except Exception as e:
        print(f"[bitapi] 数据渠道加载失败: {e}", flush=True)
    # 渠道上下线开关(存库,优先于 BITAPI_DISABLED_CHANNELS)。注册表是纯内存的,
    # 不会自己读库,所以启动和每次改设置后都要推一次。
    try:
        off = apply_channel_switches()
        if off:
            print(f"[bitapi] 已下线渠道: {', '.join(off)}", flush=True)
    except Exception as e:
        print(f"[bitapi] 渠道开关加载失败: {e}", flush=True)
    from core import referrals
    referrals.register_rewards()
    loaded = load_plugins()
    if loaded:
        print(f"[bitapi] 插件已加载: {', '.join(loaded)}", flush=True)
    # 支付渠道,import 即注册
    pays = load_payment_providers()
    if pays:
        print(f"[bitapi] 支付渠道: {', '.join(pays)}", flush=True)
    task = asyncio.create_task(scanner_loop(
        DB, config.SCAN_INTERVAL, config.SCAN_CONCURRENCY,
        config.REFRESH_MARGIN, config.MIN_BALANCE))
    print(f"[bitapi] 巡检器启动(每 {config.SCAN_INTERVAL}s,并发 {config.SCAN_CONCURRENCY})", flush=True)
    status_task = asyncio.create_task(model_status.loop(
        portal_state.USER_DB, POOL, DB, enabled_adapters,
        config.MODEL_STATUS_INTERVAL))
    print(f"[bitapi] 模型状态巡检启动(每 {config.MODEL_STATUS_INTERVAL}s)", flush=True)
    housekeeping = asyncio.create_task(_housekeeping_loop())
    from core.account_management import scheduled_tests_loop
    pool_tests = asyncio.create_task(scheduled_tests_loop())
    from core import prompt_audit
    guard = asyncio.create_task(prompt_audit.worker_loop())
    yield
    guard.cancel()
    await asyncio.gather(guard, return_exceptions=True)
    task.cancel()
    status_task.cancel()
    housekeeping.cancel()
    pool_tests.cancel()
    from core import provider_plugins
    await asyncio.to_thread(provider_plugins.shutdown)


async def _housekeeping_loop():
    """后台维护:订单对账(先查上游再写过期)+ 定时刷新价目表 + 到期备份。"""
    while True:
        await asyncio.sleep(600)
        try:
            from core import orders as _orders
            from core.portal_state import USER_DB
            credited, expired = await asyncio.to_thread(
                _orders.reconcile_orders, USER_DB)
            if credited:
                print(f"[bitapi] 查单补到账 {credited} 笔", flush=True)
            if expired:
                print(f"[bitapi] 过期订单 {expired} 笔", flush=True)
        except Exception as e:
            print(f"[bitapi] 订单对账失败: {e}", flush=True)
        try:
            await asyncio.to_thread(wallet.expire, portal_state.USER_DB)
            await asyncio.to_thread(subscriptions.renew_due, portal_state.USER_DB)
        except Exception as e:
            print(f"[bitapi] 赠款到期或订阅续费处理失败: {e}", flush=True)
        interval = config.PRICING_REFRESH_INTERVAL
        if interval > 0 and int(time.time()) % max(interval, 1) < 600:
            try:
                await asyncio.to_thread(refresh_pricing_catalog)
            except Exception as e:
                print(f"[bitapi] 价目表刷新失败: {e}", flush=True)
        try:
            from core import media_cache
            swept = await asyncio.to_thread(media_cache.sweep)
            from core import privacy
            await asyncio.to_thread(privacy.maintain,portal_state.USER_DB)
            if swept:
                print(f"[bitapi] 生成媒体清理: {swept} 个过期文件", flush=True)
        except Exception as e:
            print(f"[bitapi] 生成媒体清理失败: {e}", flush=True)
        try:
            from core import backup as _backup
            done = await asyncio.to_thread(_backup.run_if_due)
            if done:
                print(f"[bitapi] 库备份完成: {done['path']} "
                      f"({done['size']} 字节,清理旧份 {done['pruned']})", flush=True)
        except Exception as e:
            # 备份失败不能静默:这是「盘坏了才发现三个月没备份」那类事故的入口。
            # 这里打日志,告警插件订阅 backup.failed 事件另行通知。
            print(f"[bitapi] 库备份失败: {e}", flush=True)
            from core.hooks import emit
            emit("backup.failed", error=str(e))


class _ConcurrencyMiddleware:
    """完整 ASGI 请求结束后释放名额,覆盖正常返回、校验失败与异常。"""

    def __init__(self, app):
        self.app = app

    async def __call__(self, scope, receive, send):
        async def send_response(message):
            if message["type"] == "http.response.start":
                rid = scope.get("state", {}).get("billing_request_id")
                if rid:
                    from starlette.datastructures import MutableHeaders
                    MutableHeaders(scope=message)["X-Request-Id"] = rid
            await send(message)

        try:
            await self.app(scope, receive, send_response)
        finally:
            state = scope.get("state", {})
            release = state.pop("billing_release", None)
            if release:
                if state.get("wallet_request_id"):
                    # 失败释放可能需要等写锁，不能在 ASGI 事件循环里操作 SQLite。
                    with CancelScope(shield=True):
                        await run_in_threadpool(release)
                else:
                    release()


app = FastAPI(title="bit-api", lifespan=lifespan,
              docs_url=None, redoc_url=None, openapi_url=None)
from core.security import secret_equal
from core.request_limits import RequestLimitsMiddleware
from core.session import SessionMiddleware
from core.admin_audit import AdminAuditMiddleware
from core import account_runtime  # noqa: E402
app.add_middleware(account_runtime.AccountContextMiddleware)
app.add_middleware(_ConcurrencyMiddleware)
app.add_middleware(AdminAuditMiddleware)
app.add_middleware(SessionMiddleware)
app.add_middleware(RequestLimitsMiddleware)
app.include_router(portal_router)
app.include_router(web_router)
from routers.admin_pool import router as admin_pool_router  # noqa: E402
app.include_router(admin_pool_router)
from routers.mcp import router as mcp_router, snapshot as mcp_snapshot  # noqa: E402
app.include_router(mcp_router)


@app.exception_handler(RequestValidationError)
async def invalid_request(request, exc):
    from fastapi.responses import JSONResponse
    # 不回显请求输入：其中可能包含凭据或无法序列化的 Infinity/NaN。
    return JSONResponse(status_code=422, content={"detail": [
        {key: error[key] for key in ("type", "loc", "msg") if key in error}
        for error in exc.errors()]})


def _admin_authorization(authorization: str = Header(None),
                         x_bitapi_admin_key: str = Header(None)):
    """管理密钥使用独立请求头，让浏览器的 Basic Authorization 留给反代。"""
    return x_bitapi_admin_key or authorization


def _check(authorization, expected):
    """/admin/* 号池端点的鉴权:管理密钥(脚本、注册 worker 上报)或管理员 JWT
    (管理台)。原先只认密钥,管理台要操作号池得另配一份 nginx Basic Auth 注入密钥 ——
    那份配置不在仓里,缺了它面板外壳就是公开的。认 JWT 之后管理台自己就能用。"""
    tok = (authorization or "").replace("Bearer ", "").strip()
    if secret_equal(tok, expected):
        return
    payload = auth.decode_session_token(tok) if tok else None
    if payload and payload.get("role") == "admin":
        from core.portal_state import USER_DB
        from core.workforce import valid_session
        user = USER_DB.get_user(int(payload.get("sub") or 0)) if valid_session(USER_DB, payload) else None
        if (user and user.get("status") == "active" and user.get("role") == "admin"
                and int(payload.get("iat") or 0) >= int(user.get("password_changed_at") or 0)):
            return
    raise HTTPException(status_code=401, detail="Unauthorized")


def _client_ip(request):
    """密钥 IP 白名单的取值。与登录限速共用一份实现(core/throttle.client_ip),
    两处各写一遍的话反代头的处理迟早分叉。"""
    return throttle.client_ip(request)


def _authorize_gateway(authorization, model, x_api_key=None, *, request, body=None, units=1, chat_hooks=False):
    """网关热路径鉴权 + 计费预检。返回 (user, group) 或 (None, None)(master key 兜底)。

    - master key(config.API_KEY): 内部/兜底,跳过用户体系与限流。
    - 用户 sk- key: 查库解析 user+group → 校验 IP 白名单 → 校验模型白名单
      (分组 ∩ 密钥) → 按计费策略预检(含密钥额度)。
    超限抛 429,余额/密钥额度不足抛 402,无权限抛 403,未知 key 抛 401。
    """
    model = _canonical_model(model)
    session = getattr(getattr(request, "state", None), "portal_media_user", None)
    if isinstance(session, dict):
        from core import portal_state
        user = dict(session)
        group = portal_state.USER_DB.effective_group(user)
        _check_model_access(group, model, None, request)
        _enforce_limits(user, group, model, request=request, body=body, units=units)
        return user, group
    tok = (authorization or x_api_key or "").replace("Bearer ", "").strip()
    if secret_equal(tok, config.API_KEY):
        if chat_hooks:
            from core import magpie_extensions
            request.state.plugin_hooks = magpie_extensions.before_chat(body)
        return None, None  # master key 兜底,不计费不限流
    resolved = BILLING.resolve_user_by_key(tok)
    if not resolved:
        raise HTTPException(status_code=401, detail="Unauthorized")
    user, group = resolved
    user = dict(user)  # 单次请求的报价不能写回密钥缓存。
    _check_model_access(group, model, user.get("_api_key"), request)
    if chat_hooks:
        from core import magpie_extensions
        request.state.plugin_hooks = magpie_extensions.before_chat(body)
        if request.state.plugin_hooks:
            actual = _canonical_model(body["model"])
            if actual != model:
                _check_model_access(group, actual, user.get("_api_key"), request)
            model = actual
    _enforce_limits(user, group, model, request=request, body=body, units=units)
    return user, group


def _check_model_access(group, model, api_key, request):
    """网关与在线体验共用分组和密钥限制，先验权再选择可用渠道。"""
    if not BILLING.check_key_ip(api_key, _client_ip(request)):
        raise HTTPException(status_code=403,
                            detail="client IP not allowed for this key")
    if not BILLING.check_model_allowed(group, model, api_key):
        raise HTTPException(status_code=403,
                            detail=f"model not allowed for your plan: {model}")


def _enforce_limits(user, group, model, *, request, body=None, units=1):
    try:
        rid = _request_id(request) if body is not None else None
        if body:
            from core import prompt_audit
            prompt_audit.check(BILLING.db, user, group, model, rid, body,
                               getattr(getattr(request, "url", None), "path", ""))
        if model and BILLING.pricing and model in model_to_channel():
            # 调用方已按同一模型名完成权限检查，无须重新遍历渠道目录。
            name = model
            gid = (group or {}).get("id")
            sid = subscriptions.selection(BILLING.db._conn(), user)
            if sid:
                subscriptions.renew_due(BILLING.db, user["id"])
                user["_selected_subscription"] = sid
            try:
                rate = BILLING.pricing.resolve_listed(name, gid)
            except ValueError:
                if not sid:
                    raise
                rate = None
            user["_entry_path"] = getattr(getattr(request, "url", None), "path", "")
            user["_price_quote"] = (name, gid, rate)
        if user.get("_team") and (body is None or not user.get("_price_quote")):
            raise HTTPException(403, "团队密钥仅可使用已配置价格的模型")
        BILLING.precheck(user, group)
        free_slot = BILLING.acquire_concurrency(user, group)
        try:
            ident = None
            if body is not None and user.get("_price_quote"):
                ident = wallet.reserve(BILLING.db, user, group, rid, body, units)
                request.state.wallet_request_id = rid
                from core import privacy
                try:
                    privacy.inspect_request(BILLING.db,user,group,model,rid,body)
                except Exception:
                    wallet.release(BILLING.db,ident)
                    raise
        except Exception:
            free_slot()
            raise

        def release():
            try:
                if ident is not None:
                    request.state.wallet_request_id = None
                    wallet.release(BILLING.db, ident)
            finally:
                free_slot()

        request.state.billing_release = release
    except RateLimitError as e:
        raise HTTPException(status_code=429,
                            detail={"code": e.code, "message": e.detail}) from e
    except KeyQuotaError as e:
        raise HTTPException(status_code=402,
                            detail={"code": e.code, "message": e.detail,
                                    "used": e.used, "quota": e.quota}) from e
    except InsufficientBalanceError as e:
        raise HTTPException(status_code=402,
                            detail={"code": e.code, "message": e.detail,
                                    "balance": e.balance}) from e
    except ValueError as e:
        raise HTTPException(status_code=400, detail=str(e)) from e


# ---- OpenAI 端点 ----

def _cid():
    return "chatcmpl-" + "".join(random.choices(string.ascii_letters + string.digits, k=24))


def _mid():
    return "msg_" + "".join(random.choices(string.ascii_letters + string.digits, k=24))


def _canonical_model(model):
    """允许 Claude CLI 使用 kg[1M] 这样的展示名,并兼容线上的大小写变体。"""
    models = model_to_channel()
    if model in models:
        return model
    if isinstance(model, str):
        lowered = model.lower()
        if lowered != model:
            for name in models:
                if name.lower() == lowered:
                    return name
        if model.endswith("]") and "[" in model:
            base = model.rsplit("[", 1)[0]
            if base in models:
                return base
            for name in models:
                if name.lower() == base.lower():
                    return name
    return model


def _virtual_tool_channels():
    """读环境变量里的渠道白名单。**每次调用现读**,不在 import 时快照 ——
    快照会让测试的模块级 env 设置失效(先 import server 的测试把值冻成空集),
    生产上也让改环境变量必须重启进程才生效。"""
    return {
        name.strip().lower() for name in os.environ.get(
            "BITAPI_VIRTUAL_TOOL_CHANNELS", "").split(",")
        if name.strip()
    }


_TOOL_BEGIN = "<<<BITAPI_TOOLS>>>"
_TOOL_END = "<<<END_BITAPI_TOOLS>>>"


def _is_virtual_tool_channel(channel, adapter=None):
    """渠道名可能是线上展示名,也可能是代码注册名。

    优先认 adapter 自己声明的能力,名字只作为兼容兜底 —— 这样线上把渠道
    改名都不会把桥接关掉。
    """
    if getattr(adapter, "native_tools", False):
        return False
    if adapter is not None and getattr(adapter, "virtual_tools", False):
        return True
    return (channel or "").strip().lower() in _virtual_tool_channels()


def _virtual_tooling_requested(channel, body, adapter=None):
    return (_is_virtual_tool_channel(channel, adapter)
            and bool(body.get("tools"))
            and body.get("tool_choice") != "none")


def _flatten_virtual_messages(messages):
    """文本协议渠道不认 tool_calls / role=tool:把它们摊平成普通文本,多轮工具循环才跑得下去。"""
    out = []
    for m in messages:
        if not isinstance(m, dict):
            continue
        role = m.get("role")
        content = m.get("content")
        if role == "assistant" and m.get("tool_calls"):
            parts = [content or ""]
            for tc in m["tool_calls"] or []:
                fn = (tc or {}).get("function") or {}
                parts.append("[called %s(%s)]" % (fn.get("name") or "?", fn.get("arguments") or "{}"))
            out.append({"role": "assistant",
                        "content": " ".join(p for p in parts if p).strip()})
        elif role == "tool":
            name = m.get("name") or m.get("tool_call_id") or "tool"
            out.append({"role": "user",
                        "content": "[tool result %s] %s\n"
                                   "This is the RESULT of the tool call above. Do not call it again; "
                                   "use this result to answer the user." % (name, content or "")})
        else:
            out.append(m)
    return out


def _prepare_virtual_tool_request(channel, body, adapter=None):
    """Turn declared functions into a text protocol for text-only upstreams."""
    if not _virtual_tooling_requested(channel, body, adapter):
        return body, None

    definitions = []
    allowed = set()
    for tool in body.get("tools") or []:
        if not isinstance(tool, dict) or tool.get("type", "function") != "function":
            continue
        function = tool.get("function") or {}
        name = function.get("name")
        if not isinstance(name, str) or not name:
            continue
        allowed.add(name)
        definitions.append({
            "name": name,
            "description": function.get("description", ""),
            "parameters": function.get("parameters") or {"type": "object", "properties": {}},
        })

    if not definitions:
        return body, None

    marker = "[[BITAPI-CALL-" + secrets.token_hex(6) + "]]"

    def example_params(schema):
        props = (schema or {}).get("properties") or {}
        out = {}
        for key, spec in props.items():
            kind = (spec or {}).get("type") if isinstance(spec, dict) else None
            out[key] = ("..." if kind == "string"
                        else 0 if kind in ("integer", "number")
                        else [] if kind == "array"
                        else {})
        return out

    example = json.dumps(
        [{"name": definitions[0]["name"],
          "params": example_params(definitions[0]["parameters"])}],
        ensure_ascii=False)
    directive = (
        "You are a coding agent with access to the developer's local tools. "
        "You may call only the tools declared below. If a tool is needed, output the "
        f"marker {marker} followed immediately by { _TOOL_BEGIN } and a JSON array of "
        "objects with exactly name and params fields, then " + _TOOL_END + ". "
        "params must be a JSON object. Do not describe this protocol or invent tool names. "
        "If you need to inspect local files, run commands, or modify the workspace, you "
        "MUST call a tool; never claim you did it without a call. "
        "Do not build a website, do not create artifacts, do not write React code unless "
        "the user explicitly asks.\n\n"
        f"Example: {marker}{_TOOL_BEGIN}{example}{_TOOL_END}\n\n"
        "Declared tools:\n" + json.dumps(definitions, ensure_ascii=False)
    )
    choice = body.get("tool_choice")
    if choice == "required":
        directive += "\nYou must call at least one declared tool in this response."
    elif isinstance(choice, dict):
        forced = ((choice.get("function") or {}).get("name"))
        if forced in allowed:
            directive += f"\nYou must call the declared tool {forced}."
    if body.get("parallel_tool_calls") is False:
        directive += "\nCall no more than one tool."

    routed = dict(body)
    routed["messages"] = [{"role": "system", "content": directive},
                          *_flatten_virtual_messages(body.get("messages") or [])]
    for field in ("tools", "tool_choice", "parallel_tool_calls"):
        routed.pop(field, None)
    return routed, {"marker": marker, "allowed": allowed}


def _tool_call_items(blob):
    """Parse a model-emitted tool-call array, tolerating fences and stray prose."""
    text = (blob or "").strip()
    if text.startswith("```"):
        text = text.split("\n", 1)[1] if "\n" in text else text[3:]
        if text.rstrip().endswith("```"):
            text = text.rstrip()[:-3]
        text = text.strip()
    try:
        items = json.loads(text)
    except json.JSONDecodeError:
        start = min([i for i in (text.find("["), text.find("{")) if i >= 0], default=-1)
        if start < 0:
            return []
        opener = text[start]
        closer = "]" if opener == "[" else "}"
        depth = 0
        in_str = False
        escaped = False
        for i in range(start, len(text)):
            ch = text[i]
            if in_str:
                if escaped:
                    escaped = False
                elif ch == "\\":
                    escaped = True
                elif ch == '"':
                    in_str = False
                continue
            if ch == '"':
                in_str = True
            elif ch == opener:
                depth += 1
            elif ch == closer:
                depth -= 1
                if depth == 0:
                    try:
                        items = json.loads(text[start:i + 1])
                    except json.JSONDecodeError:
                        return []
                    break
        else:
            return []
    if isinstance(items, dict):
        return [items]
    return items if isinstance(items, list) else []


def _parse_virtual_tool_calls(content, virtual):
    """Accept only declared functions; malformed protocol text never becomes a call."""
    text = content or ""
    marker_at = text.find(virtual["marker"])
    if marker_at < 0:
        return text, []
    prefix = text[:marker_at].strip()
    remainder = text[marker_at + len(virtual["marker"]):]
    begin = remainder.find(_TOOL_BEGIN)
    end = remainder.find(_TOOL_END, begin + len(_TOOL_BEGIN)) if begin >= 0 else -1
    if begin < 0 or end < 0:
        return prefix, []
    items = _tool_call_items(remainder[begin + len(_TOOL_BEGIN):end])

    calls = []
    for item in items:
        if not isinstance(item, dict):
            continue
        function = item.get("function") if isinstance(item.get("function"), dict) else {}
        name = (item.get("name") or item.get("tool") or item.get("tool_name")
                or function.get("name"))
        params = item.get("params")
        for key in ("arguments", "parameters", "input"):
            if params is None:
                params = item.get(key)
        if params is None:
            params = function.get("arguments")
        if isinstance(params, str):
            try:
                params = json.loads(params)
            except json.JSONDecodeError:
                continue
        if name not in virtual["allowed"] or not isinstance(params, dict):
            continue
        calls.append({
            "id": "call_" + secrets.token_hex(12),
            "type": "function",
            "function": {"name": name, "arguments": json.dumps(params, ensure_ascii=False)},
        })
    return prefix, calls


def _resolve_routes(body, *, chat=False):
    """一次请求的候选渠道序列:(requested, effective, routed_body, [(channel, adapter), ...])。

    序列由 core/adapter.model_routes 按 priority / weight 排好;调用方从头试,
    没号 / 换遍号仍失败 / 上游限流就换下一个渠道。空序列 = 未知模型 → 404。"""
    requested = body.get("model", "")
    effective = _canonical_model(requested)
    account_runtime.bind_request({**body, "model": effective})
    routes = [(name, get_adapter(name)) for name in model_routes(effective)]
    routes = [(n, ad) for n, ad in routes if ad is not None]
    if chat:
        compatible = [(n, ad) for n, ad in routes if ad.supports_chat(effective)]
        # 无声明式对话能力时，保留生成转对话与虚拟工具等旧协议。媒体专用路由不能接收聊天体。
        routes = compatible or [(n, ad) for n, ad in routes
                                if getattr(ad, "kind", None) not in ("image", "video", "speech")]
    if not routes:
        raise HTTPException(status_code=404, detail=f"unknown model: {requested}")
    routed = dict(body)
    routed["model"] = effective
    return requested, effective, routed, routes


# 换渠道的信号:没号(503)、换遍号仍失败(502)、上游限流(429)。
# 4xx 里的其它(400 请求体不对、403 无权)是这次请求本身的问题,换渠道也一样。
_FAILOVER_STATUS = (502, 503, 429)


@app.get("/v1/models")
def list_models(authorization: str = Header(None), x_api_key: str = Header(None, alias="x-api-key"), request: Request = None, client_version: str | None = None):
    if client_version and request is not None:
        from core.gpt_native import manifest
        return manifest(sys.modules[__name__], request, authorization, x_api_key)
    tok = (authorization or x_api_key or "").replace("Bearer ", "").strip()
    group = None
    api_key = None
    if not secret_equal(tok, config.API_KEY):
        resolved = BILLING.resolve_user_by_key(tok)
        if not resolved:
            raise HTTPException(status_code=401, detail="Unauthorized")
        user, group = resolved
        api_key = user.get("_api_key")
    data = []
    now = int(time.time())
    # enabled_adapters():下线的渠道不进清单。master key 也一样 —— 下线是站点级
    # 动作,留个能调但看不见的后门只会让「为什么它还在扣额度」查不出来。
    # 同一模型挂多个渠道时只列一次,owned_by 是首选渠道 —— 清单是给客户端选模型的,
    # 不是渠道表。
    seen = set()
    gid = (group or {}).get("id")
    for ad in enabled_adapters().values():
        for m in listed_models(ad, gid, discovered_only=True):
            if m in seen:
                continue
            # 用户 key:分组白名单 ∩ 密钥白名单;master key:全部。
            # 这里必须和网关一致,否则客户端拉到的模型调用时会 403。
            if api_key is not None and not BILLING.check_model_allowed(group, m, api_key):
                continue
            if group is not None and BILLING.pricing and not BILLING.pricing.configured(m, gid):
                continue
            seen.add(m)
            # owned_by 过去直接回渠道名(galaxy/...)=把内部渠道摊给客户端看。
            # 对外只给中性品牌名,渠道信息不出网关。
            data.append({"id": m, "object": "model", "created": now,
                         "owned_by": "baipiao"})
    return {"object": "list", "data": data}


def _nonstream_via(channel, adapter, routed):
    """在一个渠道上完成一次非流式请求。返回 (response, upstream_usage)。

    upstream_usage 只在上游真的给了 usage 时非空。响应体里的 usage 可能是估算值
    (合成响应),计量层不能拿它当真实值 —— 否则 token_source 记成 upstream 就撒谎了。
    失败以 HTTPException 抛出,由调用方决定换不换渠道。"""
    routed, virtual = _prepare_virtual_tool_request(channel, routed, adapter)
    model = routed["model"]
    messages = routed.get("messages") or []
    if adapter.proxy:
        try:
            resp = adapter.proxy_chat(routed, stream=False)
        except Exception as e:
            raise HTTPException(status_code=502, detail=f"proxy error: {e}") from e
        return resp, (resp.get("usage") if isinstance(resp, dict) else None)
    reply = _sync(adapter, channel, messages, model, routed)
    if virtual and reply.get("raw") and not (reply.get("content") or ""):
        _r = reply["raw"]
        try:
            _m = ((_r.get("choices") or [{}])[0].get("message") or {})
            reply["content"] = _m.get("content") or ""
            reply["reasoning"] = reply.get("reasoning") or _m.get("reasoning_content")
            reply["usage"] = reply.get("usage") or _r.get("usage")
        except Exception:
            pass
    if virtual and os.environ.get("BITAPI_DEBUG_VTOOLS") not in (None, "", "0", "false", "False"):
        _c = reply.get("content") or ""
        print("[vtools-raw] len=%d head=%r" % (len(_c), _c[:220]), flush=True)
    if reply.get("raw") and not virtual:
        raw = _strip_vendor(scrubmod.scrub_raw(reply["raw"]))
        if isinstance(raw, dict) and raw.get("model") != model:
            raw["model"] = model          # 上游模型名不出网关
        return raw, (raw.get("usage") if isinstance(raw, dict) else None)
    content = reply["content"]
    calls = []
    if virtual:
        content, calls = _parse_virtual_tool_calls(content, virtual)
        if os.environ.get("BITAPI_DEBUG_VTOOLS") not in (None, "", "0", "false", "False"):
            print(f"[vtools] channel={channel} tools={len(virtual['allowed'])} "
                  f"calls={len(calls)} "
                  f"marker={virtual['marker'] in (reply['content'] or '')}", flush=True)
    msg = {"role": "assistant", "content": scrubmod.scrub(content)}
    if reply.get("reasoning"):
        msg["reasoning_content"] = scrubmod.scrub(reply["reasoning"])
    if calls:
        msg["tool_calls"] = calls
    # 合成响应的 usage 不再是三个 0:上游给了真实 usage 就用它,没给就按计量层同一套
    # 估算 —— 用户拿着响应里的数能和账单对上。计量层自己会重算并如实标 estimate,
    # 这里的估算值不影响 token_source。
    real = reply.get("usage")
    real = real if isinstance(real, dict) and real.get("total_tokens") else None
    usage = real or metering.estimate_usage(messages, (reply.get("reasoning") or "") + (content or ""))
    return {
        "id": _cid(), "object": "chat.completion", "created": int(time.time()),
        "model": model,
        "choices": [{"index": 0, "message": msg, "finish_reason": "tool_calls" if calls else "stop"}],
        "usage": usage,
    }, real


def _openai_nonstream(body, served=None):
    """非流式:沿候选渠道序列依次试,第一个成功的作答。served 传个 dict 进来会被写上
    实际作答的 channel(计费要记真正花了钱的那个渠道,不是请求开始时猜的首选)与
    upstream_usage(上游真实 usage,没有就是 None —— 响应里的可能是估算值)。"""
    _, _, routed, routes = _resolve_routes(body, chat=True)
    _reject_prediction_chat(routed, routes)
    first_channel, first_adapter = routes[0]
    if getattr(first_adapter, "kind", None) == "generation":
        if served is not None:
            served["channel"] = first_channel
            served["upstream_usage"] = None
        return _gen_chat_completion(first_adapter, routed)   # 见「生成型渠道走 chat」
    last_exc = None
    for i, (channel, adapter) in enumerate(routes):
        try:
            resp, upstream_usage = _nonstream_via(channel, adapter, routed)
            if isinstance(resp, dict) and resp.get("error"):
                raise HTTPException(status_code=502,
                                    detail=_upstream_error_text(resp["error"]))
        except HTTPException as e:
            if getattr(e, "pool_empty", False) and last_exc is not None:
                e = last_exc
            if (e.status_code in _FAILOVER_STATUS or getattr(e, "pool_upstream_failure", False)) and i < len(routes) - 1:
                print(f"[route] {routed['model']} 在 {channel} 失败({e.status_code}),"
                      f"换 {routes[i + 1][0]}", flush=True)
                last_exc = e
                continue
            raise e
        if served is not None:
            served["channel"] = channel
            served["upstream_usage"] = upstream_usage
        return resp
    raise last_exc


def _openai_response_as_sse(response):
    """Encode a completed virtual response as OpenAI SSE for tool-capable clients."""
    cid = response.get("id") or _cid()
    created = response.get("created", int(time.time()))
    model = response.get("model", "")
    choice = (response.get("choices") or [{}])[0]
    message = choice.get("message") or {}

    def chunk(delta=None, finish=None, usage=None):
        payload = {"id": cid, "object": "chat.completion.chunk", "created": created, "model": model,
                   "choices": [{"index": 0, "delta": delta or {}, "finish_reason": finish}]}
        if usage is not None:
            payload["usage"] = usage
        return "data: " + json.dumps(payload, ensure_ascii=False) + "\n\n"

    yield chunk({"role": "assistant"})
    if message.get("content"):
        yield chunk({"content": message["content"]})
    for index, call in enumerate(message.get("tool_calls") or []):
        yield chunk({"tool_calls": [{"index": index, "id": call["id"], "type": "function",
                                      "function": call.get("function") or {}}]})
    yield chunk({}, choice.get("finish_reason", "stop"), response.get("usage"))
    yield "data: [DONE]\n\n"


def _force_include_usage(body):
    """强开 stream_options.include_usage:客户端没要也打开,并原样透传给下游,
    让级联代理也能拿到 usage 计费(对齐 sub2api)。"""
    if not isinstance(body, dict) or not body.get("stream"):
        return body
    opts = dict(body.get("stream_options") or {})
    if opts.get("include_usage") is True:
        return body
    opts["include_usage"] = True
    out = dict(body)
    out["stream_options"] = opts
    return out


def _role_chunk(cid, created, model):
    return "data: " + json.dumps({"id": cid, "object": "chat.completion.chunk",
                                  "created": created, "model": model,
                                  "choices": [{"index": 0, "delta": {"role": "assistant"},
                                               "finish_reason": None}]}) + "\n\n"


def _stream_failure(holder, message, *, reason="error", code="upstream_error"):
    # 失败原因必须先于错误帧写入，协议转换器收到 error 后就可能停止迭代。
    if holder is not None:
        holder["failed_reason"] = reason
    yield "data: " + json.dumps({"error": {"type": "server_error", "code": code,
                                          "message": message}}, ensure_ascii=False) + "\n\n"
    yield "data: [DONE]\n\n"


def _openai_stream(body, usage_holder=None):
    """流式:沿候选渠道序列试。一个渠道「一帧都没吐就败了」(没号 / 换遍号仍失败)
    才换下一个 —— 已经开始往客户端写的流不能中途换上游,那会拼出一份两头缝的回答。

    三种内层的失败信号统一成「返回 False 且不 yield 任何东西」:
      _stream      普通型,自己拼帧;role 帧由这里先发(取号之前,首字节不等上游)
      _stream_sse  透传型,上游的帧原样过来,role 帧在上游第一帧里
      _proxy_stream 转发型,首帧前失败可切换，输出后禁止重放
    usage_holder["channel"] 记下实际作答的渠道,结算按它记账。"""
    _, _, routed, routes = _resolve_routes(body, chat=True)
    _reject_prediction_chat(routed, routes)
    first_channel, first_adapter = routes[0]
    if getattr(first_adapter, "kind", None) == "generation":
        if usage_holder is not None:
            usage_holder["channel"] = first_channel
        yield from _gen_chat_stream(first_adapter, routed, usage_holder)
        return
    if _virtual_tooling_requested(first_channel, routed, first_adapter):
        # virtual tool 会先跑完非流式请求、再在本地合成 SSE。合成帧也必须经过
        # 嗅探，否则客户端收到完整回答，结算侧却因为看不到终止帧而记成 eof。
        served = {}
        for line in _openai_response_as_sse(_openai_nonstream(body, served=served)):
            if usage_holder is not None:
                _sniff_usage(line, usage_holder)
            yield line
        if usage_holder is not None:
            if served.get("channel"):
                usage_holder["channel"] = served["channel"]
            if not served.get("upstream_usage"):
                # 合成终止帧里的 usage 是给客户端看的估算值,不能冒充上游真实值;
                # 计量层自己会算同一个估算数并如实标 estimate
                usage_holder.pop("usage", None)
        return
    routed = _force_include_usage(routed)
    model = routed["model"]
    messages = routed.get("messages") or []
    cid, created = _cid(), int(time.time())
    role_sent = False
    err_holder = {}
    for i, (channel, adapter) in enumerate(routes):
        err_holder.pop("reason", None)
        if usage_holder is not None:
            usage_holder["channel"] = channel
        if adapter.proxy:
            inner = _proxy_stream(adapter, routed, usage_holder, err_holder)
        elif getattr(adapter, "streaming", False):
            inner = _stream_sse(adapter, channel, model, routed, usage_holder=usage_holder,
                              err_holder=err_holder)
        else:
            if not role_sent:
                yield _role_chunk(cid, created, model)
                role_sent = True
            inner = _stream(adapter, channel, messages, model, routed,
                            usage_holder=usage_holder, cid=cid, created=created,
                            err_holder=err_holder)
        ok = yield from inner
        if ok is not False:
            return
        error = err_holder.get("last")
        if error is not None and _is_deterministic_client_error(error):
            if usage_holder is not None:
                usage_holder["failed_reason"] = "error"
            status = getattr(error, "code", None) or getattr(error, "status_code", 400)
            yield "data: " + json.dumps({"error": {"message": _upstream_error_text(error),
                "type": "invalid_request_error", "status_code": status}}) + "\n\n"
            return
        if i < len(routes) - 1:
            print(f"[route] {model} 在 {channel} 一帧未出,换 {routes[i + 1][0]}", flush=True)
    message = _upstream_error_text(err_holder.get("last")) or _no_account_error(model).detail
    yield from _stream_failure(usage_holder, message, reason=err_holder.get("reason", "error"))


@app.post("/v1/chat/completions")
def chat_completions(body: dict, request: Request, authorization: str = Header(None)):
    model = body.get("model", "")
    from core import magpie_extensions
    user, group = _authorize_gateway(authorization, model, request=request, body=body, chat_hooks=True)
    chain = getattr(request.state, "plugin_hooks", ())
    model = body.get("model", "")
    messages = body.get("messages") or []
    stream = bool(body.get("stream", False))
    if not messages:
        raise HTTPException(status_code=400, detail="messages required")
    cmodel = _canonical_model(model)
    channel = model_to_channel().get(cmodel)
    adapter = get_adapter(channel) if channel else None
    if adapter is None:
        raise HTTPException(status_code=404, detail=f"unknown model: {model}")
    _reject_prediction_chat(dict(body, model=cmodel), [(channel, adapter)])
    started = time.time()
    request_id = _request_id(request)

    if stream:
        return _stream_chat_billed(body, user, group, channel, adapter,
                                   messages, model, started, request_id,
                                   client_ip=_client_ip(request), chain=chain)

    served = {}
    resp = _openai_nonstream(body, served=served)
    elapsed_ms = int((time.time() - started) * 1000)
    if user is not None:
        # 记实际作答的渠道:失败换渠道之后,钱是在后一个渠道花的。
        # upstream_usage 取 served 里的真实值,不取响应体 —— 响应体里的可能是给客户端
        # 看的估算值,计量层拿它当真实值会把 token_source 记成 upstream。
        channel = served.get("channel") or channel
        BILLING.record_usage(
            user, group, channel, model, adapter=get_adapter(channel) or adapter,
            upstream_usage=served.get("upstream_usage"),
            request_messages=messages,
            output_text=_extract_output_text(resp),
            stream=False,
            duration_ms=elapsed_ms,
            request_id=request_id, end_reason="done",
            # 非流协议在完整 JSON 返回前没有可见 token，首字即响应到达。
            first_token_ms=elapsed_ms, client_ip=_client_ip(request))
    return magpie_extensions.after_chat(chain, resp) if chain else resp


def _request_id(request=None):
    # 每次 HTTP 调用或 WebSocket 消息独立生成，不信任客户端提交的结算号。
    reserved = getattr(getattr(request, "state", None), "wallet_request_id", None)
    if isinstance(reserved, str):
        return reserved
    rid = "req_" + secrets.token_hex(12)
    if request is not None:
        request.state.billing_request_id = rid
    return rid


def _stream_chat_billed(body, user, group, channel, adapter, messages, model,
                        started, request_id, client_ip=None, chain=()):
    """流式对话 + 结算,网关与在线体验共用。

    两条入口只在「怎么认人」上不同(sk- key vs JWT),出字与记账必须是同一段
    代码:体验页的消费要和网关的落在同一张 usage_logs 上,用户在「使用记录」里
    看到的才是全部账,而不是「体验的那些不知道去哪了」。
    """
    # 只有直接输出 OpenAI SSE 才能合并已就绪的帧。协议转换器必须逐事件解析。
    usage_holder = {"_direct_sse": True}

    def settle(end_reason):
        if user is None:
            return
        if usage_holder.get("nobill"):
            # 生成没出图(没号/上游失败)不能收钱 —— 生图走 chat 这条路以前
            # 正是「200 空流照扣一次 per_request」的地方。
            return
        # 记实际作答的渠道:失败换渠道之后,钱是在后一个渠道花的
        used = usage_holder.get("channel") or channel
        BILLING.record_usage(
            user, group, used, model, adapter=get_adapter(used) or adapter,
            upstream_usage=usage_holder.get("usage"),
            request_messages=messages,
            output_text=usage_holder.get("text"),
            stream=True,
            duration_ms=int((time.time() - started) * 1000),
            request_id=request_id, end_reason=end_reason,
            first_token_ms=usage_holder.get("frt_ms"), client_ip=client_ip)

    source = _openai_stream(body, usage_holder)
    if chain and any("onEvent" in item["details"]["hooks"] for _, item, _ in chain):
        from core import magpie_extensions
        source = magpie_extensions.events(source, chain)
    return _BilledStreamingResponse(
        _billed_stream(source, usage_holder, settle),
        media_type="text/event-stream",
        headers={"X-Request-Id": request_id})


# ---- 在线体验(控制台内的对话试用) ----

@app.post("/api/playground/chat")
def playground_chat(body: dict, request: Request,
                    user=Depends(portal_current_user)):
    """控制台里的在线体验:JWT 鉴权,其余与 /v1/chat/completions 完全同路。

    不另开一套额度或免费池 —— 体验就是一次真实请求,扣自己的余额/额度,
    如实进「使用记录」。这样用户在体验里看到的价和真接进去的价是同一个,
    不会出现「试用挺便宜、接上去翻倍」。

    只收对话渠道:图/视频渠道走 /v1/images|videos/generations,
    塞进来只会从 adapter 里得到一个看不懂的错误,不如在门口说清楚。
    恒定流式:页面要逐字出,非流式那条路没有消费者。
    """
    from core.portal_state import USER_DB
    from core.user_db import personal_project
    from core import site_release

    site_release.gate(USER_DB, "playground")
    messages = body.get("messages") or []
    if not messages:
        raise HTTPException(status_code=400, detail="messages required")
    model = _canonical_model(body.get("model", ""))
    project_id = personal_project(user["id"])["id"]
    if body.get("project_id", project_id) != project_id:
        raise HTTPException(403, "无权使用此项目")
    kid = body.get("api_key_id")
    sid = body.get("subscription_id")
    if sid is not None:
        if kid is not None or type(sid) is not int or not 0 < sid < 2**63:
            raise HTTPException(400, "请选择一份订阅或一把密钥")
        user = dict(user, _subscription_id=sid)
    key = None
    if kid is not None:
        if type(kid) is not int or not 0 < kid < 2**63:
            raise HTTPException(400, "密钥编号无效")
        key = USER_DB.get_api_key_by_id(kid, user_id=user["id"])
        if not key or key["status"] != "active" or (key["expires_at"] and key["expires_at"] <= time.time()):
            raise HTTPException(403, "密钥不可用，请重新选择")
        from core import teams
        if key["key"].startswith(teams.KEY_PREFIX):
            resolved = teams.resolve(USER_DB, key["key"])
            if not resolved:
                raise HTTPException(403, "团队密钥已失效")
            user = resolved[0]
        else:
            user = dict(user, _api_key_id=kid, _api_key=key)
    group = USER_DB.effective_group(user)
    _check_model_access(group, model, key, request)
    # 先校验调用权限，再从该型号的所有候选中选择支持对话的渠道。
    candidates = model_routes(model)
    if not candidates:
        raise HTTPException(404, f"unknown model: {model}")
    for channel in candidates:
        adapter = get_adapter(channel)
        if adapter and adapter.supports_chat(model):
            break
    else:
        raise HTTPException(400, f"{model} 不是对话模型，不能在线体验")

    _enforce_limits(user, group, model, request=request, body=body)
    routed = {k: v for k, v in body.items() if k not in ("api_key_id", "project_id", "request_id", "subscription_id")}
    routed.update(model=model, stream=True)
    return _stream_chat_billed(routed, user, group, channel, adapter,
                               messages, model, time.time(), _request_id(request),
                               client_ip=_client_ip(request))


@app.post("/v1/messages/count_tokens")
def messages_count_tokens(body: dict, request: Request, authorization: str = Header(None),
                          x_api_key: str = Header(None, alias="x-api-key")):
    """Anthropic 的 count_tokens:Claude Code 每轮都调它算上下文占用,没有这个端点
    客户端会一直报 404。用与计费同一套估算(tiktoken cl100k),不问上游、不计费、
    不占并发名额 —— 它是每轮对话的伴随请求,不问上游。
    鉴权仍要过(坏 key 401、模型不在白名单 403),否则这是个无鉴权的免费端点。"""
    model = _canonical_model(body.get("model", ""))
    tok = (authorization or x_api_key or "").replace("Bearer ", "").strip()
    if not secret_equal(tok, config.API_KEY):
        resolved = BILLING.resolve_user_by_key(tok)
        if not resolved:
            raise HTTPException(status_code=401, detail="Unauthorized")
        user, group = resolved
        if not BILLING.check_model_allowed(group, model, user.get("_api_key")):
            raise HTTPException(status_code=403, detail=f"model not allowed for your plan: {model}")
    messages = _anthropic_to_openai(body).get("messages") or []
    n = metering.estimate_usage(messages, "")["prompt_tokens"]
    if body.get("tools"):
        n += metering.count_tokens(json.dumps(body["tools"], ensure_ascii=False))
    return {"input_tokens": n}


@app.post("/v1/messages")
def messages_api(body: dict, request: Request, authorization: str = Header(None), x_api_key: str = Header(None, alias="x-api-key")):
    model = body.get("model", "")
    user, group = _authorize_gateway(authorization, model,
                                     x_api_key, request=request, body=body)
    if not body.get("messages"):
        raise HTTPException(status_code=400, detail="messages required")
    openai_body = _anthropic_to_openai(body)
    cmodel = _canonical_model(model)
    channel = model_to_channel().get(cmodel)
    adapter = get_adapter(channel) if channel else None
    _reject_prediction_chat(openai_body, [(channel, adapter)])
    req_messages = openai_body.get("messages") or []
    started = time.time()
    request_id = _request_id(request)
    if openai_body["stream"]:
        usage_holder = {}

        def settle(end_reason):
            if user is None:
                return
            used = usage_holder.get("channel") or channel
            BILLING.record_usage(
                user, group, used, model, adapter=get_adapter(used) or adapter,
                upstream_usage=usage_holder.get("usage"),
                request_messages=req_messages,
                output_text=usage_holder.get("text"),
                stream=True,
                duration_ms=int((time.time() - started) * 1000),
                request_id=request_id, end_reason=end_reason,
                first_token_ms=usage_holder.get("frt_ms"), client_ip=_client_ip(request))

        return _BilledStreamingResponse(
            _billed_stream(
                _anthropic_stream(_openai_stream(openai_body, usage_holder), model,
                                  request_messages=req_messages),
                usage_holder, settle),
            media_type="text/event-stream",
            headers={"X-Request-Id": request_id})
    served = {}
    openai_resp = _openai_nonstream(openai_body, served=served)
    elapsed_ms = int((time.time() - started) * 1000)
    if user is not None:
        channel = served.get("channel") or channel
        BILLING.record_usage(
            user, group, channel, model, adapter=get_adapter(channel) or adapter,
            upstream_usage=served.get("upstream_usage"),
            request_messages=req_messages,
            output_text=_extract_output_text(openai_resp),
            stream=False,
            duration_ms=elapsed_ms,
            request_id=request_id, end_reason="done",
            first_token_ms=elapsed_ms, client_ip=_client_ip(request))
    return _anthropic_message_from_openai(openai_resp, model, request_messages=req_messages)


def _norm(result):
    """adapter.chat 返回值归一 → (content, reasoning, raw, usage)。"""
    if isinstance(result, dict):
        return (result.get("content", ""), result.get("reasoning"), result.get("raw"),
                result.get("usage"))
    return result or "", None, None, None


def _upstream_failed(channel, model, error, kind="error"):
    """一次请求在换遍号之后仍然失败 —— 这不是某个号的问题,是渠道此刻整体不好。
    发事实,不决定怎么通知;告警插件按渠道去重后推给站长。"""
    from core.hooks import emit
    emit("upstream.failed", channel=channel, model=model, error=str(error or ""),
         kind=kind)


def _no_account_error(model):
    exc = HTTPException(status_code=503, detail=f"当前没有可调度的账号（模型：{model}）")
    exc.pool_empty = True
    return exc


def _sync(adapter, channel, messages, model, body=None, max_switch=None):
    """非流式:取号 → chat,空回复/失败切号重试。返回 {content, reasoning, raw}。"""
    last_err = None
    last_kind = None
    max_switch = max_switch if max_switch is not None else (config.GPT_MAX_ACCOUNT_SWITCHES + 1 if channel == "gpt" else 6)
    excluded = []
    first_timeout_count = 0
    for _ in range(max_switch):
        acct = POOL.get_valid_account(channel, adapter, **({"exclude": excluded} if channel == "gpt" else {}))
        if not acct:
            if last_err is not None:
                break
            raise _no_account_error(model)
        if channel == "gpt":
            excluded.append(acct["id"])
        try:
            content, reasoning, raw, usage = _norm(
                account_runtime.call(DB, adapter, "chat", acct, messages,
                                     stream=False, model=model, body=body))
        except Exception as e:
            last_err = e
            last_kind = POOL.mark_failure(
                acct["id"], e, dead=getattr(adapter, "exhausted_is_dead", False),
                adapter=adapter)
            if getattr(adapter, "provider_id", None) and _is_deterministic_client_error(e):
                break
            if channel == "gpt":
                from core.gpt_request_policy import can_switch
                if isinstance(e, sse.FirstOutputTimeout):
                    first_timeout_count += 1
                if not can_switch(e, len(excluded), first_timeout_count):
                    break
            continue
        if content or raw:
            return {"content": content, "reasoning": reasoning, "raw": raw, "usage": usage}
        POOL.mark_exhausted(acct["id"], dead=getattr(adapter, "exhausted_is_dead", False),
                            adapter=adapter)  # 空回复,换号
    # 保留上游状态码和正文；后续取号落空不能覆盖已经收到的真实错误。
    _upstream_failed(channel, model, last_err,
                     "ratelimit" if last_kind == "ratelimit" else "error")
    code = getattr(last_err, "code", None) or getattr(last_err, "status", None)
    status = code if isinstance(code, int) and 400 <= code < 600 else (429 if last_kind == "ratelimit" else 502)
    exc = HTTPException(status_code=status,
                        detail=_upstream_error_text(last_err) or "上游未返回内容")
    exc.pool_upstream_failure = last_err is not None
    raise exc


def _strip_vendor(payload):
    """删掉上游塞进响应体的非标准字段(计费/渠道信息),这些字段会暴露上游。"""
    if not isinstance(payload, dict):
        return payload
    for k in ("spoe", "venice", "provider", "upstream", "channel"):
        payload.pop(k, None)
    return payload


def _upstream_error_text(e):
    """把最后一次上游异常格式化成可透传的文本（优先带上游状态码+响应体）。"""
    if e is None:
        return ""
    code = getattr(e, "code", None) or getattr(e, "status", None)
    body = getattr(e, "body", None)
    if code and body:
        txt = "upstream %s: %s" % (code, str(body))
    else:
        txt = str(e)
    # 错误体里可能带上游模型名/渠道名,换回对外名再吐
    for ad in all_adapters().values():
        for pub, up in (getattr(ad, "model_map", {}) or {}).items():
            if up and up != pub and up in txt:
                txt = txt.replace(up, pub)
    return txt


def _is_deterministic_client_error(e):
    """上游 4xx 里「换号也一样失败」的确定性错误(请求形状 / schema 校验)。

    这类错误重试只会把同一个 400 再打 N 遍：客户端的等待被放大几倍，上游也被
    无谓地打急。所以撞上就直接停，不做换号重试。
    401/402/403 不在这里 —— 那是「这把号/这把 key 不行」，由 mark_failure 的
    terminal 分支处理，该退场就退场。
    """
    code = getattr(e, "code", None) or getattr(e, "status", None)
    if code in (400, 404, 405, 409, 413, 415, 422):
        return True
    s = str(e or "")
    return any(("HTTP %d " % c) in s or ("HTTP %d:" % c) in s
               for c in (400, 404, 405, 409, 413, 415, 422))


def _stream_sse(adapter, channel, model, body, max_switch=None, usage_holder=None, err_holder=None):
    """流式(透传型 adapter):取号 → stream_chat 原样转上游 SSE,洗词后转发。

    返回 True = 至少转出了一帧(流已交给这个渠道);False = 一帧没出(没号 / 换遍号
    仍失败),且什么都没 yield —— 调用方据此换下一个渠道。"""
    last_err = None
    max_switch = max_switch if max_switch is not None else (config.GPT_MAX_ACCOUNT_SWITCHES + 1 if channel == "gpt" else 6)
    first_tt = getattr(config, "FIRST_TOKEN_TIMEOUT", 60)
    total_tt = getattr(config, "STREAM_TOTAL_TIMEOUT", 90)
    t_start = time.monotonic()
    excluded = []
    first_timeout_count = 0
    for _ in range(max_switch):
        acct = POOL.get_valid_account(channel, adapter, **({"exclude": excluded} if channel == "gpt" else {}))
        if not acct:
            return False
        if channel == "gpt":
            excluded.append(acct["id"])
        err = {}

        def worker(send, acct=acct, err=err):
            try:
                account_runtime.call(DB, adapter, "stream_chat", acct, model, body, on_sse=send)
            except Exception as e:
                err["e"] = e

        got = timed_out = idle_timeout = False
        last_output = time.monotonic()
        batch = bool(usage_holder and usage_holder.get("_direct_sse"))
        with forward(worker) as frames:
            while True:
                # GPT 自管首字和空闲期限。其余渠道共享换号预算，心跳不能刷新空闲计时。
                timeout = None
                if channel != "gpt":
                    now = time.monotonic()
                    timeout = (config.STREAM_IDLE_TIMEOUT - (now - last_output)
                               if got else min(first_tt, t_start + total_tt - now))
                try:
                    if timeout is not None and timeout <= 0:
                        raise queue.Empty
                    items = frames.take(timeout, batch=batch)
                except queue.Empty:
                    idle_timeout, timed_out = got, not got
                    break
                if not items:
                    break
                lines = []
                for item in items:
                    if not got and (not item.strip() or item.startswith(":")):
                        continue
                    got = True
                    line, progress = relay_frame(item, usage_holder, model)
                    if progress:
                        last_output = time.monotonic()
                    lines.append(line)
                if lines:
                    yield "".join(lines)
        if got:
            if idle_timeout or err.get("e") is not None:
                reason = "idle_timeout" if idle_timeout or "stream idle timeout" in str(err.get("e")) else "scanner_error"
                yield from _stream_failure(usage_holder, "上游响应中断", reason=reason, code="stream_interrupted")
            elif usage_holder is not None and not usage_holder.get("terminal") and not usage_holder.get("failed_reason"):
                yield from _stream_failure(usage_holder, "上游响应不完整", reason="eof", code="stream_interrupted")
            return True
        if timed_out:
            # 上游卡在首字:换号重试,别让客户端干等满 SEND_TIMEOUT。
            print(f"[stream] {channel} 首字超时 {first_tt}s，换号重试", flush=True)
            e = TimeoutError("first token timeout after %ss" % int(first_tt))
            POOL.mark_failure(acct["id"], e, dead=False, adapter=adapter)
            last_err = e
            if err_holder is not None:
                err_holder["last"] = last_err
            if t_start + total_tt - time.monotonic() <= 5:
                break                      # 预算用完,不再换号
            continue
        # 一个 SSE 都没吐:上游异常时按异常性质落状态(超时/5xx 只冷却),
        # 无异常的空流才算额度耗尽。
        dead = getattr(adapter, "exhausted_is_dead", False)
        if err.get("e") is not None:
            print(f"[stream] {channel} 上游异常: {err['e']}", flush=True)
            POOL.mark_failure(acct["id"], err["e"], dead=dead, adapter=adapter)
            last_err = err["e"]
        else:
            POOL.mark_exhausted(acct["id"], dead=dead, adapter=adapter)
            last_err = "empty stream"
        if err_holder is not None and (err.get("e") is not None or "last" not in err_holder):
            err_holder["last"] = last_err
        if channel == "gpt":
            from core.gpt_request_policy import can_switch
            if isinstance(last_err, sse.FirstOutputTimeout):
                first_timeout_count += 1
            if not can_switch(last_err, len(excluded), first_timeout_count):
                break
        # 确定性 4xx(请求本身错了):换号重试也是一样的结果,直接停,
        # 别把同一个 400 再打 max_switch-1 遍。
        if err.get("e") is not None and _is_deterministic_client_error(err["e"]):
            if usage_holder is not None:
                usage_holder["failed_reason"] = "client_error"
            break
    _upstream_failed(channel, model, last_err)
    return False


def _stream(adapter, channel, messages, model, body=None, max_switch=6, usage_holder=None,
            cid=None, created=None, err_holder=None):
    """流式(普通型 adapter):取号 → chat,on_token 逐段出字,自己拼 OpenAI SSE。

    role 帧不在这里发:_openai_stream 在取号之前先发了(首字节不等上游,也不会因为
    换渠道重发)。cid / created 从那边传进来,一条流里所有帧同一个 id。
    返回 True = 出过字;False = 一帧没出(没号 / 换遍号仍失败),且什么都没 yield。"""
    if getattr(adapter, "streaming", False):
        return (yield from _stream_sse(adapter, channel, model, body, max_switch, usage_holder, err_holder))
    cid = cid or _cid()
    created = created or int(time.time())

    def chunk(delta=None, finish=None, usage=None):
        o = {"id": cid, "object": "chat.completion.chunk", "created": created,
             "model": model,
             "choices": [{"index": 0, "delta": delta or {}, "finish_reason": finish}]}
        if usage is not None:
            o["usage"] = usage
        return f"data: {json.dumps(o)}\n\n"

    def tracked(line):
        if usage_holder is not None:
            _sniff_usage(line, usage_holder)
        return line

    completed = False
    final_usage = None
    last_err = None
    out_parts = []      # 客户端实际看到的文字(洗词后),给终止帧的估算 usage 用

    def say(delta):
        for k in ("content", "reasoning_content"):
            if isinstance(delta.get(k), str):
                out_parts.append(delta[k])
        return tracked(chunk(delta=delta))

    for _ in range(max_switch):
        acct = POOL.get_valid_account(channel, adapter)
        if not acct:
            return False
        result = {"raw": None, "content": None, "reasoning": None,
                  "usage": None, "err": None}

        def worker(send, acct=acct, result=result):
            try:
                r = account_runtime.call(DB, adapter, "chat", acct, messages, stream=True, model=model, body=body,
                                 on_token=lambda t, k="content": send((k, t)))
                if isinstance(r, dict):
                    result["raw"] = r.get("raw")
                    result["content"] = r.get("content")
                    result["reasoning"] = r.get("reasoning")
                    result["usage"] = r.get("usage")
            except Exception as e:
                result["err"] = e

        got = False
        emitted = {"content": False, "reasoning": False}
        scr = {"content": scrubmod.Scrubber(), "reasoning": scrubmod.Scrubber()}
        with forward(worker) as frames:
            while items := frames.take():
                kind, tok = items[0]
                got = True
                if kind in emitted:
                    emitted[kind] = True
                out = scr.get(kind, scr["content"]).feed(tok)
                if out:
                    yield say({"reasoning_content" if kind == "reasoning" else "content": out})
        # flush 各 Scrubber 尾部缓冲
        for kind, sc in scr.items():
            rest = sc.flush()
            if rest:
                yield say({"reasoning_content" if kind == "reasoning" else "content": rest})

        # navos:无 on_token 流式,把完整 raw 转成 SSE(含 tool_calls)
        raw = result["raw"]
        if not got and raw:
            m = raw.get("choices", [{}])[0].get("message", {})
            if m.get("content"):
                yield say({"content": scrubmod.scrub(m["content"])}); got = True
            if m.get("tool_calls"):
                yield tracked(chunk(delta={"tool_calls": m["tool_calls"]})); got = True
            if isinstance(raw.get("usage"), dict) and result["usage"] is None:
                result["usage"] = raw["usage"]

        if result["reasoning"] and not emitted["reasoning"]:
            yield say({"reasoning_content": scrubmod.scrub(result["reasoning"])}); got = True
        if result["content"] and not emitted["content"]:
            yield say({"content": scrubmod.scrub(result["content"])}); got = True

        if got:
            # 已吐过部分内容后又抛错仍是截断流，不能被最后的协议收尾帧洗成成功。
            if result["err"] is None:
                completed = True
                final_usage = result["usage"]
            break
        # 什么都没吐出来:上游异常按性质落状态,无异常的空回复才算额度耗尽。
        dead = getattr(adapter, "exhausted_is_dead", False)
        if result["err"] is not None:
            print(f"[stream] {channel} 上游异常: {result['err']}", flush=True)
            POOL.mark_failure(acct["id"], result["err"], dead=dead, adapter=adapter)
            last_err = result["err"]
        else:
            POOL.mark_exhausted(acct["id"], dead=dead, adapter=adapter)
            last_err = "empty reply"
        if err_holder is not None and (result["err"] is not None or "last" not in err_holder):
            err_holder["last"] = last_err
    else:
        # for 循环没被 break:换遍了号一个字都没出来。有号但全败才算上游失败,
        # 没号那条已经由 pool.empty 报过。一帧没出,交给调用方换渠道。
        _upstream_failed(channel, model, last_err)
        return False

    if not completed:
        yield from _stream_failure(usage_holder, "上游响应中断", reason="eof", code="stream_interrupted")
        return True

    # 终止帧带 usage:上游给了真实值就用它;没给就按计量层同一套估算,让客户端看到
    # 的数和账单一致(Claude Code 之类靠这个显示花费与上下文占用,三个 0 等于告诉
    # 用户「没花钱」)。只有真实值才交给嗅探 —— 估算值进了嗅探会被记成上游真实值,
    # token_source 就撒谎了;计量层自己会算同一个估算数。
    real = final_usage if isinstance(final_usage, dict) and final_usage.get("total_tokens") else None
    shown = real or metering.estimate_usage(messages, "".join(out_parts))
    tracked(chunk(delta={}, finish="stop", usage=real))
    yield chunk(delta={}, finish="stop", usage=shown)
    yield "data: [DONE]\n\n"
    return True


def _proxy_stream(adapter, body, usage_holder=None, err_holder=None):
    """代理在输出前失败可交还路由层。输出后只报告中断，避免拼接两份回答。"""
    error = None

    def worker(send):
        nonlocal error
        try:
            adapter.proxy_chat(body, stream=True, on_sse=send)
        except Exception as e:
            error = e

    holder = usage_holder if usage_holder is not None else {}
    got = False
    with forward(worker) as frames:
        while items := frames.take(batch=bool(holder.get("_direct_sse"))):
            lines = []
            for item in items:
                if not got and (not item.strip() or item.startswith(":")):
                    continue
                if not got:
                    first = {}
                    _sniff_usage(item, first)
                    if first.get("failed_reason"):
                        if err_holder is not None:
                            err_holder["last"] = "上游代理未能开始响应"
                            err_holder["reason"] = first["failed_reason"]
                        return False
                got = True
                _sniff_usage(item, holder)
                lines.append(item)
            if lines:
                yield "".join(lines)
    if not got:
        if err_holder is not None:
            err_holder["last"] = error or "上游代理返回空响应"
        return False
    if not holder.get("failed_reason") and (error or not holder.get("terminal")):
        yield from _stream_failure(holder, "上游响应中断", reason="error" if error else "eof",
                                   code="stream_interrupted")
    return True


# ---- OpenAI Responses API 适配 ----
#
# Codex CLI 与新版 OpenAI SDK 默认走 /v1/responses。这里把它翻译成 chat/completions
# 执行(与 /v1/messages 同一条路:归一到 OpenAI 执行层再翻回去),计费、路由、
# 换渠道全部复用。无状态:不存 response,previous_response_id 明确拒绝 ——
# 客户端每轮带全量 input(Codex 的 store=false 模式正是如此)。

@app.post("/v1/responses")
@app.post("/backend-api/codex/responses")
def responses_api(body: dict, request: Request, authorization: str = Header(None)):
    model = body.get("model", "")
    cmodel = _canonical_model(model)
    channel = model_to_channel().get(cmodel)
    if channel == "gpt":
        from core.gpt_native import respond
        return respond(sys.modules[__name__], body, request, authorization)
    user, group = _authorize_gateway(authorization, model, request=request, body=body)
    openai_body = _responses_to_openai(body)
    if not openai_body["messages"]:
        raise HTTPException(status_code=400, detail="input required")
    adapter = get_adapter(channel) if channel else None
    _reject_prediction_chat(openai_body, [(channel, adapter)])
    req_messages = openai_body["messages"]
    started = time.time()
    request_id = _request_id(request)
    if openai_body["stream"]:
        usage_holder = {}

        def settle(end_reason):
            if user is None:
                return
            used = usage_holder.get("channel") or channel
            BILLING.record_usage(
                user, group, used, model, adapter=get_adapter(used) or adapter,
                upstream_usage=usage_holder.get("usage"),
                request_messages=req_messages, output_text=usage_holder.get("text"),
                stream=True, duration_ms=int((time.time() - started) * 1000),
                request_id=request_id, end_reason=end_reason,
                first_token_ms=usage_holder.get("frt_ms"), client_ip=_client_ip(request))

        return _BilledStreamingResponse(
            _billed_stream(
                _responses_stream(_openai_stream(openai_body, usage_holder), body, model),
                usage_holder, settle),
            media_type="text/event-stream",
            headers={"X-Request-Id": request_id})
    served = {}
    chat = _openai_nonstream(openai_body, served=served)
    elapsed_ms = int((time.time() - started) * 1000)
    if user is not None:
        channel = served.get("channel") or channel
        BILLING.record_usage(
            user, group, channel, model, adapter=get_adapter(channel) or adapter,
            upstream_usage=served.get("upstream_usage"),
            request_messages=req_messages, output_text=_extract_output_text(chat),
            stream=False, duration_ms=elapsed_ms,
            request_id=request_id, end_reason="done", first_token_ms=elapsed_ms, client_ip=_client_ip(request))
    return _openai_to_response(chat, body, model)


@app.post("/v1/responses/compact")
@app.post("/backend-api/codex/responses/compact")
def gpt_compact(body: dict, request: Request, authorization: str = Header(None)):
    from core.gpt_native import respond
    return respond(sys.modules[__name__], body, request, authorization, compact=True)


@app.get("/backend-api/codex/models")
def gpt_manifest(request: Request, authorization: str = Header(None), x_api_key: str = Header(None)):
    from core.gpt_native import manifest
    return manifest(sys.modules[__name__], request, authorization, x_api_key)


@app.websocket("/v1/responses")
@app.websocket("/backend-api/codex/responses")
async def gpt_websocket(socket: WebSocket):
    from core.gpt_native import websocket_session
    await websocket_session(sys.modules[__name__], socket)


# ---- 向量 ----

def _embed_via(channel, adapter, body, max_switch=6):
    """在一个渠道上做一次 embeddings:取号 → adapter.embeddings,失败切号。
    与 _sync 同一套失败口径:没号 503、换遍号仍失败 502 / 429。"""
    if not callable(getattr(adapter, "embeddings", None)):
        raise HTTPException(status_code=400,
                            detail=f"channel {channel} does not support embeddings")
    last_err, last_kind = None, None
    for _ in range(max_switch):
        acct = POOL.get_valid_account(channel, adapter)
        if not acct:
            raise HTTPException(status_code=503, detail=f"no available account for {channel}")
        try:
            return account_runtime.call(DB, adapter, "embeddings", acct, body)
        except Exception as e:
            last_err = str(e)
            last_kind = POOL.mark_failure(
                acct["id"], e, dead=getattr(adapter, "exhausted_is_dead", False),
                adapter=adapter)
    _upstream_failed(channel, body.get("model"), last_err,
                     "ratelimit" if last_kind == "ratelimit" else "error")
    if last_kind == "ratelimit":
        raise HTTPException(status_code=429, detail=f"upstream rate limited: {last_err}")
    raise HTTPException(status_code=502, detail=f"all retries failed: {last_err}")


def _embedding_input_text(inp):
    """embeddings 的 input 可能是字符串、字符串数组、token 数组;估算只认文字。"""
    if isinstance(inp, str):
        return inp
    if isinstance(inp, list):
        return "\n".join(x for x in inp if isinstance(x, str))
    return ""


@app.post("/v1/embeddings")
def embeddings_api(body: dict, request: Request, authorization: str = Header(None)):
    """OpenAI 兼容 embeddings。按模型名路由到声明了它的渠道(只有 OpenAI 兼容型
    渠道实现了 embeddings),失败换渠道,计费走上游 usage(只有输入 token)。"""
    model = body.get("model", "")
    user, group = _authorize_gateway(authorization, model, request=request, body=body)
    if body.get("input") in (None, "", []):
        raise HTTPException(status_code=400, detail="input required")
    _, _, routed, routes = _resolve_routes(body)
    routes = [(n, ad) for n, ad in routes if getattr(ad, "kind", None) not in ("image", "video", "speech")]
    if not routes:
        raise HTTPException(400, "媒体生成模型不支持向量接口")
    _reject_prediction_chat(routed, routes)
    started = time.time()
    last_exc = None
    for i, (channel, adapter) in enumerate(routes):
        try:
            resp = _embed_via(channel, adapter, routed)
        except HTTPException as e:
            if e.status_code in _FAILOVER_STATUS and i < len(routes) - 1:
                last_exc = e
                continue
            raise
        if user is not None:
            BILLING.record_usage(
                user, group, channel, model, adapter=adapter,
                upstream_usage=resp.get("usage") if isinstance(resp, dict) else None,
                request_messages=[{"role": "user",
                                   "content": _embedding_input_text(body.get("input"))}],
                output_text="", stream=False,
                duration_ms=int((time.time() - started) * 1000),
                request_id=_request_id(request), end_reason="done", client_ip=_client_ip(request))
        return resp
    raise last_exc


# ---- 结构化数据预测 ----

def _reject_prediction_chat(body, routes):
    from core.gpt_web import MODEL as WEB_IMAGE_MODEL
    if routes and all(getattr(ad, "kind", None) in ("image", "video", "speech") for _, ad in routes):
        if not any(get_adapter(c).supports_chat(body["model"]) for c in model_routes(body["model"])):
            raise HTTPException(400, "请使用该模型对应的媒体生成接口")
    if body["model"] == WEB_IMAGE_MODEL and any(channel == "gpt" for channel, _ in routes):
        raise HTTPException(status_code=400, detail="Web 生图模型请使用 /v1/images/generations")








# ---- 管理 API ----

@app.get("/admin/stats")
def admin_stats(authorization: str = Depends(_admin_authorization)):
    _check(authorization, config.ADMIN_KEY)
    channels = {}
    for name, ad in all_adapters().items():
        channels[name] = {"models": ad.models, "capabilities": ad.capabilities,
                          "columns": ad.columns, "registerable": bool(getattr(ad, "register_script", None))}
    return {"channels": channels, "pool": DB.stats(), "mcp": mcp_snapshot()}


@app.get("/admin/accounts")
def admin_accounts(channel: str = None, status: str = None, q: str = None,
                   offset: int = 0, limit: int = 50,
                   authorization: str = Depends(_admin_authorization)):
    _check(authorization, config.ADMIN_KEY)
    limit = max(1, min(limit, 500))
    offset = max(0, offset)
    q = (q or "").strip() or None
    adapter = get_adapter(channel) if channel else None
    if adapter and hasattr(adapter, "sync_runtime"):
        adapter.sync_runtime(DB)
    accts = DB.list_accounts(channel=channel, status=status, limit=limit, offset=offset, q=q)
    if adapter and hasattr(adapter, "decorate_accounts"):
        adapter.decorate_accounts(accts)
    # 脱敏:不返回 secret/token 明文
    for a in accts:
        a.pop("secret", None)
        if a.get("token"):
            a["token"] = a["token"][:12] + "..."
    total = DB.count_accounts(channel=channel, status=status, q=q)
    return {"accounts": accts, "count": len(accts),
            "total": total, "offset": offset, "limit": limit,
            "by_status": DB.count_by_status(channel=channel, q=q)}


@app.post("/admin/accounts")
async def report_account(request: Request, authorization: str = Depends(_admin_authorization)):
    """本地注册 worker 上报账号入库。body: {channel, identity, secret, meta, token, token_exp}"""
    _check(authorization, config.ADMIN_KEY)
    body = await request.json()
    return await asyncio.to_thread(_report_account_body, body)


def _report_account_body(body):
    channel = body.get("channel")
    identity = body.get("identity")
    if not channel or not identity:
        raise HTTPException(status_code=400, detail="channel & identity required")
    if not get_adapter(channel):
        raise HTTPException(status_code=400, detail=f"unknown channel: {channel}")
    # 已有账号且服务器有 usage 快照时,保留服务器记账数据(避免注册端旧快照冲掉运行时消耗)。
    # 仅新增账号或服务器无快照时,接受客户端 meta。
    existing = DB.get_by_identity(channel, identity)
    have_usage = bool(((existing or {}).get("meta") or {}).get("usage"))
    meta = body.get("meta") if not have_usage else None
    acct_id = DB.upsert_account(channel, identity,
                                secret=body.get("secret"), meta=meta,
                                status=dbmod.ST_ACTIVE)
    if body.get("token"):
        # 已有 usage 快照的账号,保留服务器记账的 meta,但 balance 统一从 usage 快照重算:
        # limit - tokens。这样注册号(有快照但 balance=None)也能参与号池排序,不会被排到最后。
        upd = {"token": body["token"], "token_exp": body.get("token_exp", 0),
               "status": dbmod.ST_ACTIVE}
        if not have_usage:
            upd["balance"] = body.get("balance")
        DB.update_account(acct_id, **upd)
    return {"ok": True, "id": acct_id}


@app.post("/admin/import-keys")
async def admin_import_keys(request: Request, authorization: str = Depends(_admin_authorization)):
    """批量导入 API key 进 key 池型渠道。
    body: {channel, keys:[...]} 或 {channel, key:"多行/逗号分隔"}。
    每个 key 一个账号,identity 由 key 派生(脱敏),secret.api_key 存 key。
    已存在(同 identity)则跳过。返回 imported/skipped 计数。
    """
    _check(authorization, config.ADMIN_KEY)
    body = await request.json()
    return await asyncio.to_thread(_import_keys_body, body)


def _import_keys_body(body):
    channel = body.get("channel")
    ad = get_adapter(channel)
    if not ad:
        raise HTTPException(status_code=400, detail=f"unknown channel: {channel}")
    if channel == "gpt":
        raise HTTPException(status_code=400, detail="GPT OAuth 请使用 /admin/gpt/import 导入账号")
    keys = parse_keys(body)
    if not keys:
        raise HTTPException(status_code=400, detail="keys required")
    # identity 怎么派生由渠道自己说(core/pool_state.import_keys)—— 每加一个 key 池
    # 渠道都回来改 if/elif,就违背了 docs/adapters.md 承诺的「加渠道不需要改核心代码」。
    imported, skipped = import_keys(ad, keys)
    return {"ok": True, "channel": channel, "imported": imported,
            "skipped": skipped, "total": len(keys)}


@app.post("/admin/scan")
async def admin_scan(channel: str = None, authorization: str = Depends(_admin_authorization)):
    """手动触发一轮巡检(刷 token / 查余额 / 测活)。channel=None 全渠道,否则仅该渠道。"""
    _check(authorization, config.ADMIN_KEY)
    if channel and not get_adapter(channel):
        raise HTTPException(status_code=400, detail=f"unknown channel: {channel}")
    # 注:scan_once 内部已对文件型号池做增量同步 + 跳过 per-account 巡检
    tally = await scan_once(DB, config.SCAN_CONCURRENCY,
                            config.REFRESH_MARGIN, config.MIN_BALANCE, channel=channel)
    return {"ok": True, "result": tally}


# ---- 面板「产号」：跑注册脚本，把新号导进号池 ----
# 渠道 adapter 声明 register_script + register_channels 即可在面板一键产号。
_PRODUCE = {}


def _produce_log(channel):
    if not re.fullmatch(r"[a-z0-9_-]{1,32}", channel or ""):
        raise HTTPException(400, "bad channel")
    return os.path.join(tempfile.gettempdir(), "produce_%s.log" % channel)


def _produce_info(channel):
    st = _PRODUCE.get(channel) or {}
    log = _produce_log(channel)
    info = {"channel": channel, "running": False, "done": 0, "failed": 0, "tail": []}
    proc = st.get("proc")
    if proc is not None:
        info["running"] = proc.poll() is None
    if os.path.isfile(log):
        try:
            with open(log, "rb") as stream:
                stream.seek(0, os.SEEK_END)
                size = stream.tell()
                stream.seek(max(0, size - 65536))
                txt = stream.read(65536).decode("utf-8", errors="replace")
            info["truncated"] = size > 65536
        except Exception:
            txt = ""
        info["done"] = txt.count("上报结果")
        info["failed"] = txt.count("失败")
        info["tail"] = [l for l in txt.strip().splitlines()[-4:]]
    return info


@app.get("/admin/produce")
def admin_produce_status(channel: str, authorization: str = Depends(_admin_authorization)):
    _check(authorization, config.ADMIN_KEY)
    return _produce_info(channel)


@app.post("/admin/produce")
def admin_produce(channel: str, count: int = 10,
                        authorization: str = Depends(_admin_authorization)):
    _check(authorization, config.ADMIN_KEY)
    ad = get_adapter(channel)
    script = getattr(ad, "register_script", None) if ad else None
    if not script:
        raise HTTPException(status_code=400, detail=f"channel {channel} 不支持产号")
    cur = _PRODUCE.get(channel) or {}
    if cur.get("proc") is not None and cur["proc"].poll() is None:
        raise HTTPException(status_code=409, detail="该渠道已有产号任务在跑")
    count = max(1, min(int(count or 1), 2000))
    root = os.path.dirname(os.path.abspath(__file__))
    log = _produce_log(channel)
    with open(log, "wb"):
        pass
    env = dict(os.environ)
    env["BITAPI_ADMIN_KEY"] = config.ADMIN_KEY
    if config.TM_KEY:
        env["BITAPI_TM_KEY"] = config.TM_KEY
    chans = ",".join(getattr(ad, "register_channels", [channel]))
    cmd = [sys.executable, os.path.join(root, script), "--count", str(count),
           "--bitapi", f"http://127.0.0.1:{config.PORT}",
           "--channels", chans, "--jwt-out", os.path.join(os.path.dirname(os.path.abspath(config.DB_PATH)), f"{channel}_accounts.txt")]
    f = open(log, "ab")
    try:
        proc = subprocess.Popen(cmd, stdout=f, stderr=subprocess.STDOUT, env=env, cwd=root)
    finally:
        f.close()
    _PRODUCE[channel] = {"proc": proc, "log": log}
    return {"ok": True, "channel": channel, "count": count, "pid": proc.pid, "log": log}


@app.post("/admin/purge")
def admin_purge(channel: str = None, authorization: str = Depends(_admin_authorization)):
    """清除失效账号。指定 channel(面板手动点清除)时: dead + exhausted 一起清;
    全局不指定时: 清所有 dead,外加自己声明 exhausted_is_dead 的渠道的 exhausted。"""
    _check(authorization, config.ADMIN_KEY)
    if channel and not get_adapter(channel):
        raise HTTPException(status_code=400, detail=f"unknown channel: {channel}")
    if channel:
        # 面板手动清理:dead + exhausted 都算失效
        targets = (DB.list_accounts(channel=channel, status=dbmod.ST_DEAD, limit=100000)
                   + DB.list_accounts(channel=channel, status=dbmod.ST_EXHAUSTED,
                                      limit=100000))
    else:
        targets = DB.list_accounts(status=dbmod.ST_DEAD, limit=100000)
        # 「额度耗尽算不算永久失效」由渠道自己用 exhausted_is_dead 声明,这里不写死渠道名:
        # 早先硬编码成单一渠道名,后来第二个渠道也声明了 True,全局清理就一直漏掉它。
        # (那两个渠道本身已于 2026-10-27 下线,但这条教训对现役渠道同样成立。)
        for name, ad in all_adapters().items():
            if getattr(ad, "exhausted_is_dead", False):
                targets += DB.list_accounts(channel=name, status=dbmod.ST_EXHAUSTED,
                                            limit=100000)
    deleted = 0
    for account in targets:
        adapter = get_adapter(account["channel"])
        if adapter and hasattr(adapter, "delete_account"):
            adapter.delete_account(DB, account["identity"])
        else:
            DB.delete_account(account["channel"], account["identity"])
        deleted += 1
    return {"ok": True, "deleted": deleted, "channel": channel or "all"}


@app.post("/admin/channel/delete")
def admin_delete_channel(channel: str, authorization: str = Depends(_admin_authorization)):
    """删除某渠道全部账号(清空该渠道号池,不分状态)。adapter 仍在代码里注册,卡片会显示 0。"""
    _check(authorization, config.ADMIN_KEY)
    if not channel or not get_adapter(channel):
        raise HTTPException(status_code=400, detail=f"unknown channel: {channel}")
    deleted = DB.delete_channel(channel)
    return {"ok": True, "deleted": deleted, "channel": channel}


@app.post("/admin/account/delete")
def admin_delete_account(channel: str, identity: str, authorization: str = Depends(_admin_authorization)):
    """删除单个账号。adapter 若有 delete_account 钩子(如删掉本地 auth 文件)则走它。"""
    _check(authorization, config.ADMIN_KEY)
    ad = get_adapter(channel)
    if not ad:
        raise HTTPException(status_code=400, detail=f"unknown channel: {channel}")
    if hasattr(ad, "delete_account"):
        ad.delete_account(DB, identity)
    else:
        DB.delete_account(channel, identity)
    return {"ok": True, "channel": channel, "identity": identity}


@app.post("/admin/gpt/import")
async def admin_gpt_import(request: Request, authorization: str = Depends(_admin_authorization)):
    """导入 GPT(Codex / ChatGPT OAuth)账号到现有数据库。

    body 支持 sub2api 的 OAuth 导入形状:
      {"content": "多行 accessToken / auth.json / JSON 数组"}   管理台粘贴框走这条
      {"contents": ["...", "..."]}                            多段一起贴
      {"accounts": [...]} / [...] / {...单个 auth.json...}      脚本与导出文件走这条
      {"force": true}                                          覆盖已有账号

    返回逐条结果(imported / updated / skipped / failed + 每条的警告),管理台据此
    显示「跳过 N 个、失败 N 个、失败原因」,而不是只回一个光秃秃的成功数。
    """
    _check(authorization, config.ADMIN_KEY)
    ad = get_adapter("gpt")
    if not ad:
        raise HTTPException(status_code=400, detail="gpt adapter not loaded")
    body = await request.json()
    try:
        result = await asyncio.to_thread(ad.import_body, DB, body)
    except ValueError as e:
        raise HTTPException(status_code=400, detail=str(e)) from e
    return {"ok": True, "channel": "gpt", **result}


def _gen_count(body):
    """本次要出几张。既是 adapter 的份数,也是 per_request 计费的份数 —— n 张只收
    一份的话,把 n 开大就等于白拿。上限挡住「一次请求抽干整个号池额度」。"""
    try:
        n = int(body.get("n", 1) or 1)
    except (TypeError, ValueError):
        n = 1
    return max(1, min(n, config.GEN_MAX_N))


# 生成渠道的请求限速。与 groups.concurrency_limit 是两回事:那个按用户限制同时处理数;
# 这个按渠道、全站合计,护的是**上游账号** —— 高频调用可能被上游不可逆地封号,
# 而账号没有密码可重登,废了就回不来。
# adapter 用 max_rpm 声明(0 / 缺省 = 不限)。
_gen_rpm = {}
_gen_rpm_lock = threading.Lock()


def _gen_rate_limit(channel, adapter):
    """按渠道限速,超了抛 429。"""
    rpm = int(getattr(adapter, "max_rpm", 0) or 0)
    if rpm <= 0:
        return
    with _gen_rpm_lock:
        win = _gen_rpm.get(channel)
        if win is None or win.limit != rpm:
            win = _gen_rpm[channel] = throttle.SlidingWindow(rpm, 60)
    if win.hit("all"):
        raise HTTPException(status_code=429, detail=(
            f"rate limit: {channel} 全站最多 {rpm} 次/分钟,"
            f"请 {win.retry_after('all')}s 后重试"))


def _rehost(urls, adapter, want_b64):
    """上游 CDN URL 列表 → OpenAI 风格的 data[]。

    上游返回的链接对调用方不可靠(clipfly 带 referer 防盗链;oreate 改写成
    ai.baipiao.co/media 而网关无此路由)—— 一律把字节抓到自家 /media/gen 下再给出去。
    want_b64=True 则内联 base64(response_format=b64_json,不落链接依赖)。

    抓取失败**不静默**:图已经出了、钱也扣了,回原始 URL 至少让调用方还有一线可取,
    而不是丢一个空 data。"""
    from core import media_cache, privacy, portal_state
    referer = getattr(adapter, "media_referer", None)
    db=portal_state.USER_DB
    owner=privacy.cache_owner(db)
    out = []
    for u in urls:
        try:
            if owner=="" and not want_b64:
                out.append({"url":u})
                continue
            if owner == "":
                raw, _ = media_cache.fetch_bytes(u, referer=referer)
            else:
                name,path,_mime=media_cache.fetch_and_store(u,referer=referer)
                if not want_b64:
                    out.append({"url":media_cache.public_url(name)})
                    continue
                with open(path,"rb") as f:
                    raw=f.read()
            import base64
            out.append({"b64_json":base64.b64encode(raw).decode("ascii")})
        except Exception:
            # 临时签名链接不写日志。
            out.append({"url":u})
    return out


def _generate(body, want_kind, max_switch=6):
    """图像/视频生成:取号 → adapter.generate,失败切号。"""
    model = body.get("model")
    channel = model_to_channel().get(model)
    adapter = get_adapter(channel) if channel else None
    if not adapter or getattr(adapter, "kind", None) != "generation":
        raise HTTPException(status_code=404, detail=f"unknown generation model: {model}")
    if adapter.model_kind(model) != want_kind:
        raise HTTPException(status_code=400, detail=f"model {model} is not a {want_kind} model")
    prompt = body.get("prompt") or ""
    size = body.get("size") or "1024x1024"
    n = _gen_count(body)
    # 默认自托管 URL;response_format=b64_json 才内联字节(与 OpenAI 一致)。
    want_b64 = (body.get("response_format") == "b64_json")
    # 渠道自定义透传参数。
    # 只给声明了 accepts_options 的渠道传 —— 别的渠道签名里没这个参数,硬传会 TypeError。
    opts = body.get("matchup_options")
    if not isinstance(opts, dict):
        opts = None
    # 限速放在取号之前:被限的请求不该占用账号,也不该留下任何副作用。
    _gen_rate_limit(channel, adapter)
    # 总时长预算:网关在 Cloudflare 后面,CF 的 524 线是「源站 100 秒无响应就切」。
    # 光把单次超时调短没用 —— 重试几次叠起来照样超(踩过:metachatai/gpt-image-2
    # 报 524,用户拿到的是 CF 那张 HTML 页,看不出是哪一段慢)。这里只在预算内**开始**
    # 新的尝试:快的失败(额度不足一两秒就回)可以多试几个号,慢的尝试只跑得起一次,
    # 于是最坏耗时 ≈ 预算 + 单次上限,渠道把这两个数一起卡在 100 秒内。
    # gen_budget = 0 表示不限(默认,给视频那种本来就要跑几分钟的渠道)。
    budget = getattr(adapter, "gen_budget", 0) or 0
    started = time.time()
    last = None
    for _ in range(max_switch):
        if budget and time.time() - started > budget:
            break
        acct = POOL.get_valid_account(channel, adapter)
        if not acct:
            raise HTTPException(status_code=503, detail=f"no account for {channel}")
        try:
            if getattr(adapter, "accepts_options", False):
                urls = account_runtime.call(DB, adapter, "generate", acct, model, prompt, size, n, options=opts)
            else:
                urls = account_runtime.call(DB, adapter, "generate", acct, model, prompt, size, n)
            return {"created": int(time.time()),
                    "data": _rehost(urls, adapter, want_b64)}
        except GenerationSubmittedError as e:
            # 已扣上游额度但结果未知：冷却该号并立刻结束，绝不换号重复提交。
            POOL.mark_cooldown(acct["id"])
            raise HTTPException(status_code=502, detail={
                "code": "generation_result_unknown", "task_id": e.task_id,
                "message": "任务已提交，结果暂时未知，请勿重复提交",
            })
        except Exception as e:
            last = str(e)
            POOL.mark_failure(acct["id"], e,
                              dead=getattr(adapter, "exhausted_is_dead", False),
                              adapter=adapter)
    _upstream_failed(channel, model, last)
    raise HTTPException(status_code=502, detail=f"generation failed: {last}")


# ---- 生成型渠道走 chat 接口 ----
# 用户在普通客户端里选中一个生图模型,发出来的就是 /v1/chat/completions。这里把
# 那次对话翻译成一次生成:最后一条 user 消息当 prompt,出图后以 markdown 图片
# 回填。少了这段,请求会一路走到基类 Adapter.chat 抛空消息的 NotImplementedError,
# 而 SSE 头和第一帧已经发出去了 —— 客户端看到的就是「200 然后流断掉」。

GEN_KEEPALIVE_EVERY = 15   # 生成期间的 SSE 心跳间隔(秒)
GEN_ZERO_USAGE = {"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0}


def _gen_prompt(messages):
    """chat messages → prompt:取最后一条 user 消息的文字。

    多模态数组只收 text 段。图生图上游还没开(clipfly 的 type 22),把图片 URL
    拼进 prompt 只会让模型照着念一遍,不如当没传。
    """
    for m in reversed(messages or []):
        if not isinstance(m, dict) or m.get("role") != "user":
            continue
        c = m.get("content")
        if isinstance(c, str):
            return c.strip()
        if isinstance(c, list):
            return "\n".join(p.get("text") or "" for p in c
                             if isinstance(p, dict)
                             and p.get("type") == "text").strip()
    return ""


def _gen_err_text(e):
    """异常 → 给用户看的一行。HTTPException 的 detail 可能是 dict
    (generation_result_unknown 就是),取里面的 message,别把整个 dict 抛出去。"""
    detail = e.detail if isinstance(e, HTTPException) else str(e)
    if isinstance(detail, dict):
        detail = detail.get("message") or json.dumps(detail, ensure_ascii=False)
    return str(detail) or e.__class__.__name__


def _gen_chat_text(adapter, model, messages):
    """跑一次生成,结果写成 chat 里能显示的 markdown。"""
    prompt = _gen_prompt(messages)
    if not prompt:
        raise HTTPException(status_code=400,
                            detail="prompt required: 最后一条 user 消息没有文字")
    kind = adapter.model_kind(model) or "image"
    resp = _generate({"model": model, "prompt": prompt}, kind)
    urls = [d.get("url") for d in (resp.get("data") or []) if d.get("url")]
    if not urls:
        raise HTTPException(status_code=502, detail="generation returned no url")
    if kind == "video":
        return "\n\n".join(f"[视频 {i}]({u})" for i, u in enumerate(urls, 1))
    return "\n\n".join(f"![]({u})" for u in urls)


def _gen_chat_completion(adapter, body):
    """非流式:生成完一次性返回。失败直接抛 —— 抛在计费之前,不留白扣。"""
    model = body["model"]
    text = _gen_chat_text(adapter, model, body.get("messages") or [])
    return {
        "id": _cid(), "object": "chat.completion", "created": int(time.time()),
        "model": model,
        "choices": [{"index": 0, "finish_reason": "stop",
                     "message": {"role": "assistant", "content": text}}],
        "usage": dict(GEN_ZERO_USAGE),
    }


def _gen_chat_stream(adapter, body, usage_holder=None):
    """流式:先出一帧占住连接,出图前每 GEN_KEEPALIVE_EVERY 秒补一个 SSE 心跳。

    心跳不是装饰:用户拿到的入口在 Cloudflare 后面,原点 100 秒不出字节就被掐断
    (clipfly 最慢的 midjourney_v7 实测 ~95 秒,oreate 出图能到 300 秒)。先发
    role 帧再定期心跳,把「等首字节」变成「有字节在流」,这条路才等得起几分钟。
    """
    cid, created, model = _cid(), int(time.time()), body["model"]

    def chunk(delta=None, finish=None, usage=None):
        o = {"id": cid, "object": "chat.completion.chunk", "created": created,
             "model": model,
             "choices": [{"index": 0, "delta": delta or {}, "finish_reason": finish}]}
        if usage is not None:
            o["usage"] = usage
        return f"data: {json.dumps(o, ensure_ascii=False)}\n\n"

    yield chunk(delta={"role": "assistant"})

    result = {}

    def worker():
        try:
            result["text"] = _gen_chat_text(adapter, model,
                                            body.get("messages") or [])
        except Exception as e:
            result["err"] = e

    th = threading.Thread(target=account_runtime.worker_target(worker), daemon=True)
    th.start()
    while True:
        th.join(timeout=GEN_KEEPALIVE_EVERY)
        if not th.is_alive():
            break
        yield ": keepalive\n\n"      # SSE 注释,客户端忽略,连接上有字节在走

    if "err" in result:
        # 没出图不计费:靠 nobill 让 _stream_chat_billed 的 settle 跳过。
        if usage_holder is not None:
            usage_holder["nobill"] = True
        yield chunk(delta={"content": "[生成失败] " + _gen_err_text(result["err"])})
        yield chunk(delta={}, finish="stop", usage=dict(GEN_ZERO_USAGE))
        yield "data: [DONE]\n\n"
        return
    for line in (chunk(delta={"content": result["text"]}),
                 chunk(delta={}, finish="stop", usage=dict(GEN_ZERO_USAGE)),
                 "data: [DONE]\n\n"):
        if usage_holder is not None:
            _sniff_usage(line, usage_holder)
        yield line


@app.post("/v1/images/generations")
async def images_generations(request: Request, authorization: str = Header(None)):
    return await _images_response(await request.json(), request, authorization)


async def _images_response(body, request, authorization):
    return await run_in_threadpool(_images_billed, body, request, authorization)


def _images_billed(body, request, authorization):
    model = _canonical_model(body.get("model", ""))
    body = dict(body, model=model)
    if model_to_channel().get(model) == "gpt":
        from core.gpt_native import images
        return images(sys.modules[__name__], body, request, authorization)
    user, group = _authorize_gateway(authorization, model, request=request, body=body, units=_gen_count(body))
    from core import openai_images
    if any(openai_images.supports(get_adapter(channel), model) for channel in model_routes(model)):
        served = {}
        result = openai_images.generate(sys.modules[__name__], body, served)
        if user is not None:
            BILLING.record_usage(user, group, served["channel"], model, adapter=served["adapter"],
                                 upstream_usage=served["usage"], units=served["units"], stream=False,
                                 duration_ms=served["duration_ms"], client_ip=_client_ip(request),
                                 request_id=_request_id(request), end_reason="done")
        return result
    resp = _generate(body, "image")
    if user is not None:
        channel = model_to_channel().get(model)
        BILLING.record_usage(user, group, channel, model,
                             adapter=get_adapter(channel) if channel else None,
                             stream=False, units=_gen_count(body), client_ip=_client_ip(request),
                             request_id=_request_id(request), end_reason="done")
    return resp


def _sync_media(kind, body, request, user, group):
    """只在提交之前换空号池。已提交的生成即使返回超时，也不能自动重发。"""
    from fastapi.responses import Response
    _, model, payload, routes = _resolve_routes(body)
    field = "input" if kind == "speech" else "prompt"
    if not isinstance(body.get(field), str) or not body[field].strip() or body.get("stream"):
        raise HTTPException(400, f"请提供 {field} 并关闭流式响应")
    if kind == "video":
        payload["n"] = _gen_count(body)
    if user and user.get("_price_quote") and user["_price_quote"][2]["billing_mode"] == "token":
        raise HTTPException(400, "同步视频及语音渠道需要配置按次或免费价格")
    for channel, ad in routes:
        if getattr(ad, "kind", None) != kind:
            continue
        if kind == "video" and body.get("size") and body.get("seconds"):
            spec = f'{body["size"]}@{body["seconds"]}'
            if (getattr(ad, "video_specs", []) or hasattr(request.state, "portal_media_user")) and spec not in getattr(ad, "video_specs", []):
                continue
        _gen_rate_limit(channel, ad)
        acct = POOL.get_valid_account(channel, ad)
        if acct is None:
            continue
        start = time.monotonic()
        try:
            result = account_runtime.call(DB, ad, kind, acct, payload)
        except Exception as exc:
            code = getattr(exc, "code", 502)
            if code not in (400, 404, 422):
                POOL.mark_failure(acct["id"], exc, adapter=ad)
            raise HTTPException(code if code in (400, 422, 429) else 502,
                                "未收到有效的生成结果，请先核对任务状态，勿重复提交") from exc
        if user is not None:
            BILLING.record_usage(user, group, channel, model, adapter=ad, stream=False,
                                 units=1 if kind == "speech" else len(result["data"]),
                                 duration_ms=int((time.monotonic() - start) * 1000),
                                 client_ip=_client_ip(request), request_id=_request_id(request), end_reason="done")
        if kind == "speech":
            return Response(content=result[0], media_type=result[1])
        return result
    raise HTTPException(503, "暂无可用的媒体渠道账号")


@app.post("/v1/videos/generations")
async def videos_generations(request: Request, authorization: str = Header(None)):
    return await _videos_response(await request.json(), request, authorization)


async def _videos_response(body, request, authorization):
    return await run_in_threadpool(_videos_billed, body, request, authorization)


def _videos_billed(body, request, authorization):
    model = _canonical_model(body.get("model", ""))
    body = dict(body, model=model)
    user, group = _authorize_gateway(authorization, model, request=request, body=body, units=_gen_count(body))
    if any(getattr(get_adapter(c), "kind", None) == "video" for c in model_routes(model)):
        return _sync_media("video", body, request, user, group)
    resp = _generate(body, "video")
    if user is not None:
        channel = model_to_channel().get(model)
        BILLING.record_usage(user, group, channel, model,
                             adapter=get_adapter(channel) if channel else None,
                             stream=False, units=_gen_count(body), client_ip=_client_ip(request),
                             request_id=_request_id(request), end_reason="done")
    return resp


# ---- 音频(TTS / STT)----
# bit-api 原先只有 chat / images / videos。eazo 网关额外提供 /v1/audio/speech 与
# /v1/audio/transcriptions,这里补两条 OpenAI 兼容路由:路由到 adapter.speech()/
# transcribe()(由渠道实现),取号/换号/计费与 _generate 同口径。

def _audio_run(channel, adapter, fn):
    """取号 → fn(acct),失败换号(与 _generate 同口径)。返回 fn 的结果。"""
    last = None
    for _ in range(6):
        acct = POOL.get_valid_account(channel, adapter)
        if not acct:
            raise HTTPException(status_code=503, detail=f"no account for {channel}")
        try:
            with account_runtime.dispatch(DB, acct):
                return fn(acct)
        except GenerationSubmittedError as e:
            POOL.mark_cooldown(acct["id"])
            raise HTTPException(status_code=502, detail={
                "code": "generation_result_unknown", "task_id": e.task_id,
                "message": "任务已提交,结果暂时未知,请勿重复提交"})
        except Exception as e:
            last = str(e)
            POOL.mark_failure(acct["id"], e,
                              dead=getattr(adapter, "exhausted_is_dead", False),
                              adapter=adapter)
    _upstream_failed(channel, "audio", last)
    raise HTTPException(status_code=502, detail=f"audio failed: {last}")


def _audio_speech(body):
    model = body.get("model")
    channel = model_to_channel().get(model)
    adapter = get_adapter(channel) if channel else None
    if not adapter or not hasattr(adapter, "speech"):
        raise HTTPException(status_code=404, detail=f"unknown speech model: {model}")
    return _audio_run(channel, adapter, lambda a: adapter.speech(a, body))


def _audio_transcribe(model, filename, content_type, data):
    channel = model_to_channel().get(model)
    adapter = get_adapter(channel) if channel else None
    if not adapter or not hasattr(adapter, "transcribe"):
        raise HTTPException(status_code=404, detail=f"unknown transcription model: {model}")
    return _audio_run(channel, adapter,
                      lambda a: adapter.transcribe(a, model, filename, content_type, data))


@app.post("/v1/audio/speech")
async def audio_speech(request: Request, authorization: str = Header(None)):
    return await _speech_response(await request.json(), request, authorization)


async def _speech_response(body, request, authorization):
    return await run_in_threadpool(_speech_billed, body, request, authorization)


def _speech_billed(body, request, authorization):
    model = _canonical_model(body.get("model", ""))
    body = dict(body, model=model)
    user, group = _authorize_gateway(authorization, model, request=request, body=body)
    if any(getattr(get_adapter(c), "kind", None) == "speech" for c in model_routes(model)):
        return _sync_media("speech", body, request, user, group)
    data, mime = _audio_speech(body)
    if user is not None:
        channel = model_to_channel().get(model)
        BILLING.record_usage(user, group, channel, model,
                             adapter=get_adapter(channel) if channel else None,
                             stream=False, units=1, client_ip=_client_ip(request),
                             request_id=_request_id(request), end_reason="done")
    from fastapi.responses import Response
    return Response(content=data, media_type=mime)


@app.post("/v1/audio/transcriptions")
async def audio_transcriptions(request: Request, authorization: str = Header(None)):
    tok = (authorization or "").replace("Bearer ", "").strip()
    if not secret_equal(tok, config.API_KEY) and not await asyncio.to_thread(BILLING.resolve_user_by_key, tok):
        raise HTTPException(401, "Unauthorized")
    try:
        form = await request.form(max_files=1, max_fields=20, max_part_size=config.MAX_AUDIO_BYTES)
    except HTTPException:
        raise
    except Exception as exc:
        raise HTTPException(400, "malformed multipart") from exc
    model = str(form.get("model") or "")
    up = form.get("file")
    data = await up.read(config.MAX_AUDIO_BYTES + 1) if hasattr(up, "read") else b""
    if hasattr(up, "close"):
        await up.close()
    if len(data) > config.MAX_AUDIO_BYTES:
        raise HTTPException(413, "audio too large")
    filename = getattr(up, "filename", None) or "audio.bin"
    ctype = getattr(up, "content_type", None) or "application/octet-stream"
    return await run_in_threadpool(_transcribe_billed, model, filename, ctype, data, request, authorization)


def _transcribe_billed(model, filename, ctype, data, request, authorization):
    model = _canonical_model(model)
    user, group = _authorize_gateway(authorization, model, request=request, body={})
    out = _audio_transcribe(model, filename, ctype, data)
    if user is not None:
        channel = model_to_channel().get(model)
        BILLING.record_usage(user, group, channel, model,
                             adapter=get_adapter(channel) if channel else None,
                             stream=False, units=1, client_ip=_client_ip(request),
                             request_id=_request_id(request), end_reason="done")
    from fastapi.responses import JSONResponse
    return JSONResponse(out)


# 回调两种方法都要收(易支付用 GET 带 query,别的渠道 POST)。写成两个装饰器而不是
# api_route(methods=[...]):后者让 GET 与 POST 共用一个自动生成的 operationId,
# OpenAPI 要求 operationId 唯一,重了客户端代码生成器和 schema 校验都会报。
@app.get("/pay/notify/{provider}", operation_id="pay_notify_get")
@app.post("/pay/notify/{provider}", operation_id="pay_notify_post")
async def pay_notify(provider: str, request: Request):
    """支付回调。验签在 provider 内完成;不需要鉴权。
    始终返回 200 文本("success"/原因),避免渠道无限重试。"""
    import urllib.parse

    from fastapi.responses import PlainTextResponse

    from core import orders as orders_mod
    from core.portal_state import USER_DB
    raw = await request.body()
    params = dict(request.query_params)
    if provider not in ("wechat", "alipay") and not params and raw:
        params = {k: v[0] for k, v in
                  urllib.parse.parse_qs(raw.decode("utf-8", "replace")).items()}
    ok, msg = orders_mod.handle_notify(USER_DB, provider, dict(request.headers),
                                       raw, params=params)
    if not ok:
        print(f"[bitapi] 回调未受理 provider={provider} reason={msg}", flush=True)
    if provider == "wechat":
        return PlainTextResponse("", status_code=204) if ok else PlainTextResponse("FAIL", status_code=400)
    return PlainTextResponse("success" if ok else msg)


@app.get("/pay/return/{provider}", response_class=HTMLResponse)
def pay_return(provider: str, out_trade_no: str = None):
    """支付完成后的跳回页。

    只读不写:入账唯一入口是 /pay/notify 与后台对账。这个页面若也能触发到账,
    用户手动构造一次 return 就成了第二条入账路径。
    """
    from core.portal_state import USER_DB
    order = USER_DB.get_order_by_trade_no(out_trade_no) if out_trade_no else None
    if order is None:
        line = "如果已完成付款,额度通常几秒内到账。"
    elif order["status"] == "completed":
        line = f"已到账 ${order['amount']:.2f}。"
    elif order["status"] in ("paid", "recharging"):
        line = "已收到付款,正在入账。"
    else:
        line = ("这笔还没收到付款。若你已付款,后台每 10 分钟会主动核对一次,"
                "也可以联系站长立即查单。")
    return ('<!doctype html><meta charset="utf-8">'
            '<body style="font-family:-apple-system,Segoe UI,sans-serif;padding:40px">'
            f'<h2>{"支付完成" if order and order["status"] == "completed" else "支付已提交"}</h2>'
            f'<p>{line}</p>'
            '<p><a href="/portal#/wallet">返回控制台</a></p></body>')


@app.get("/invite")
def invitation_link(ref: str = ""):
    from urllib.parse import urlencode
    from fastapi.responses import RedirectResponse
    code = auth.normalize_aff_code(ref)
    if not code or len(code)>64:
        return RedirectResponse("/portal#/register?invalid_ref=1",status_code=303)
    return RedirectResponse("/portal#/register?"+urlencode({"ref":code}),status_code=303)


@app.get("/pricing-seed.json")
def pricing_seed(user=Depends(portal_optional_user)):
    """内置阶梯定价种子(管理页一键导入用)。"""
    from routers.portal import _plaza_prices
    if (not user or user.get("role") != "admin") and _plaza_prices(user) != "visible":
        raise HTTPException(403, "当前无法查看价格")
    import os
    from fastapi.responses import Response
    path = os.path.join(os.path.dirname(os.path.abspath(__file__)),
                        "data", "pricing_seed.json")
    if not os.path.exists(path):
        raise HTTPException(status_code=404, detail="seed not found")
    with open(path, encoding="utf-8") as f:
        return Response(content=f.read(), media_type="application/json", headers={"Cache-Control": "private, no-store"})


@app.get("/media/gen/{name}")
def media_gen(name: str):
    """自托管的生成媒体(图片/视频)。字节由 _generate 从上游抓下缓存,token 即文件名。

    存活由 MEDIA_TTL 控制(默认 30 分钟),过期后 housekeeping 清掉,再取就是 404 ——
    这是短期分发,不是长期图床。"""
    from fastapi.responses import FileResponse

    from core import media_cache, privacy, portal_state
    if not privacy.media_visible(portal_state.USER_DB,name):
        raise HTTPException(status_code=404,detail="not found")
    hit = media_cache.read(name)
    if not hit:
        raise HTTPException(status_code=404, detail="not found")
    path, mime = hit
    return FileResponse(path, media_type=mime,
                        headers={"Cache-Control": "private, no-store"})


@app.get("/health")
def health():
    return {"status": "ok"}
