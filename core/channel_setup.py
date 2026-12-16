"""Read a compatible upstream's catalog and provision the first pool key."""
import http.client
import json
import re
import sqlite3
import urllib.error
import urllib.request
from urllib.parse import urlsplit

from core import channels, magpie, pool_state, provider_plugins, public_http
from core.channels import ChannelError
from core.db import ST_ACTIVE

_MAX_CATALOG = 2 * 1024 * 1024
_RESERVED = {"host", "content-length", "transfer-encoding", "connection", "proxy-authorization", "upgrade"}


def _single_key(value):
    key = value.strip()
    if not key or len(key) > 4096 or not key.isascii() or not key.isprintable() or " " in key or "," in key:
        raise ChannelError("请填写一把有效的上游 API Key")
    return key


def create_with_key(db, name, data, api_key):
    if data["type"] not in channels.CHANNEL_TYPES:
        raise ChannelError("反代渠道请在创建后单独导入 Key")
    key = _single_key(api_key)
    identity = channels.build({"name": name, **data}).key_identity(key)
    try:
        with db._conn() as conn:
            db.create_channel(name, transaction=conn, **data)
            pool_state.DB.insert_account(name, identity, {"api_key": key}, {}, ST_ACTIVE, transaction=conn)
    except sqlite3.IntegrityError:
        raise ChannelError("渠道名或账号已存在，请刷新后重试") from None


def _stored_source(db, name):
    # An existing credential is only valid for its own saved endpoint and headers.
    row = db.get_channel(name)
    if not row or row["type"] not in channels.CHANNEL_TYPES or row.get("shared_key"):
        raise ChannelError("此渠道不支持从号池获取模型")
    account = pool_state.DB.pick_active(
        name, prefer="COALESCE(proxy_id,0)=0 AND COALESCE(json_extract(meta,'$.shared_by'),0)=0")
    if not account or (account.get("meta") or {}).get("shared_by") or account.get("proxy_id"):
        raise ChannelError("没有可直接使用的 Key，请填写临时 Key 或手动输入模型")
    key = (account.get("secret") or {}).get("api_key") or ""
    return row["base_url"], key, row.get("headers")


def _read_models(base, headers, key):
    request = urllib.request.Request(base + "/models", headers=headers)
    with public_http.opener.open(request, timeout=10) as response:
        raw = response.read(_MAX_CATALOG + 1)
    if len(raw) > _MAX_CATALOG:
        raise ChannelError("模型列表过大，请手动输入模型")
    try:
        body = json.loads(raw)
    except (ValueError, RecursionError):
        raise ChannelError("上游未返回 JSON，请检查地址是否包含版本路径") from None
    items = body.get("data", body.get("models")) if isinstance(body, dict) else body
    if not isinstance(items, list):
        raise ChannelError("上游未返回模型列表，请检查地址或手动输入")
    models = {}
    for item in items:
        name = item.get("id") if isinstance(item, dict) else item
        if magpie.valid_model(name) and name != key and not (len(key) >= 8 and key in name):
            models[name] = None
    return list(models)


def discover(db, *, base_url, api_key, headers, channel, try_v1):
    if channel:
        if base_url or api_key or headers or try_v1:
            raise ChannelError("使用号池 Key 时不能指定其他地址或请求头")
        base_url, api_key, headers = _stored_source(db, channel)
        if not api_key:
            raise ChannelError("请填写临时 Key 或手动输入模型")
    try:
        base = provider_plugins.endpoint(base_url)
        url = urlsplit(base)
        if url.scheme != "https":
            raise ValueError
    except ValueError:
        raise ChannelError("获取模型请使用公网 HTTPS 地址，不能包含凭据、查询参数或片段") from None
    extra = channels.parse_headers(headers)
    for k, v in extra.items():
        if (k.lower() in _RESERVED or not re.fullmatch(r"[a-zA-Z0-9!#$%&'*+.^_|~-]+", k)
                or not v.isascii() or not v.isprintable()):
            raise ChannelError("请检查额外请求头，不支持更改主机、连接或消息长度")
    key = _single_key(api_key) if api_key else ""
    request_headers = {"Accept": "application/json", **extra}
    if key:
        request_headers["Authorization"] = "Bearer " + key
    # Only infer /v1 for a new, bare host. Never change the path of a saved channel.
    bases = [base + "/v1", base] if try_v1 and not url.path else [base]
    for candidate in bases:
        try:
            return {"base_url": candidate, "models": _read_models(candidate, request_headers, key)}
        except urllib.error.HTTPError as exc:
            exc.close()
            if exc.code in (404, 405) and candidate != base:
                continue
            if exc.code in (401, 403):
                raise ChannelError("上游拒绝访问，请检查 API Key 和权限") from None
            if exc.code in (404, 405):
                raise ChannelError("未找到 /models 接口，请检查地址或手动输入") from None
            if exc.code == 429:
                raise ChannelError("上游请求过多，请稍后重试") from None
            raise ChannelError(f"上游返回 HTTP {exc.code}，请稍后重试") from None
        except ChannelError:
            raise
        except (OSError, ValueError, http.client.HTTPException):
            raise ChannelError("连接失败，请检查公网 HTTPS 地址和证书，不支持重定向") from None
