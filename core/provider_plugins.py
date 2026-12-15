"""Channel plugin registry. State lives in site settings; channels own their keys."""
from dataclasses import dataclass
import json
from urllib.parse import urlsplit

import config
from adapters.openai_compat import KeyPoolAdapter
from core import account_runtime, adapter
from core.provider_host import ProviderHost


@dataclass(frozen=True)
class Provider:
    id: str
    name: str
    version: str
    base_url: str
    path: str
    description: str
    host: ProviderHost

    @property
    def setting(self):
        return "provider_plugin." + self.id

    def state(self, db):
        data = db.get_setting(self.setting) or {}
        version = data.get("version")
        return {"installed": bool(version), "installed_version": version,
                "enabled": bool(version == self.version and data.get("enabled")),
                "update_available": bool(version and version != self.version)}

    def change(self, db, action):
        state = self.state(db)
        if action in ("enable", "upgrade", "install") and not self.host.script.is_file():
            raise ValueError("未找到随服务发布的插件文件，请检查部署内容")
        if action == "install":
            if state["installed"]:
                raise ValueError("插件已经安装")
        elif not state["installed"]:
            raise ValueError("请先安装插件")
        elif action == "upgrade" and not state["update_available"]:
            raise ValueError("已是当前版本")
        elif action == "enable" and state["update_available"]:
            raise ValueError("请先升级到当前部署版本")
        if action == "uninstall":
            db.delete_setting(self.setting)
        else:
            version = self.version if action in ("install", "upgrade") else state["installed_version"]
            db.set_setting(self.setting, {"version": version, "enabled": action == "enable"})
        self.host.configure(action == "enable", restart=action == "upgrade")

    def describe(self, db):
        offline = set(adapter.disabled_channels())
        return {"id": self.id, "name": self.name, "version": self.version,
                "base_url": self.base_url, "path": self.path, "summary": self.description,
                **self.state(db), "runtime": self.host.stats(),
                "channels": [{"name": name, "models": len(ad.models), "offline": name in offline}
                             for name, ad in sorted(adapter.all_adapters().items())
                             if getattr(ad, "provider_id", None) == self.id]}


_MESSAGES = Provider("anthropic-messages", "Anthropic Messages 反代", "1.0.0",
                     "https://api.anthropic.com/v1", "/messages",
                     "接入 Messages 上游，支持流式对话、图片输入、工具调用与缓存用量。",
                     ProviderHost("anthropic_messages.py"))
PROVIDERS = {_MESSAGES.id: _MESSAGES}


def restore(db, *, restart=False, sync=False):
    global PROVIDERS
    if restart:
        from core import magpie_pages, magpie_extensions, magpie_accounts
        magpie_accounts.cancel_all()
        magpie_pages.restore(db)
        magpie_extensions.restore(db)
    if restart or sync:
        from core import magpie
        previous = PROVIDERS
        PROVIDERS = {_MESSAGES.id: _MESSAGES, **magpie.mounted(db, previous, restart)}
        for uid, old in previous.items():
            if PROVIDERS.get(uid) is not old:
                old.host.configure(False)
    for plugin in PROVIDERS.values():
        plugin.host.configure(plugin.state(db)["enabled"], restart=restart)


def shutdown():
    from core import magpie_pages, magpie_extensions, magpie_accounts
    magpie_accounts.cancel_all()
    magpie_extensions.shutdown()
    magpie_pages.shutdown()
    for plugin in PROVIDERS.values():
        plugin.host.configure(False)


def endpoint(value):
    base = value.strip().rstrip("/")
    try:
        url = urlsplit(base)
        local = url.hostname in ("127.0.0.1", "::1", "localhost")
        if (not url.hostname or url.username is not None or url.port == 0 or url.query or url.fragment
                or any(ch.isspace() or ord(ch) < 32 or ch in "\\?#" for ch in base)
                or not (url.scheme == "https" or (local and url.scheme == "http"))):
            raise ValueError
    except ValueError:
        raise ValueError("上游地址需使用 HTTPS，不能含凭据、查询参数或片段。仅本机回环地址允许 HTTP。") from None
    return base


class ProviderAdapter(KeyPoolAdapter):
    """Leave selection, retries and settlement to the gateway. Send only this call to the worker."""
    native_tools = True

    def __init__(self, *, provider_id, **kwargs):
        super().__init__(**kwargs)
        self.provider_id = provider_id
        self.provider = PROVIDERS[provider_id]
        self.host = self.provider.host

    @property
    def plugin_enabled(self):
        return self.host.enabled

    def _request(self, acct, model, body, on_chunk=None):
        slot = self._acquire_slot(acct)
        try:
            public = model or self.models[0]
            upstream = self.models[0] if public == self.name else public
            request = {"operation": "chat", "base_url": self.api_base, "model": public,
                       "upstream_model": self.upstream_model(upstream), "body": body, "stream": on_chunk is not None,
                       "timeout": account_runtime.bounded_timeout(self.timeout or config.SEND_TIMEOUT)}
            persist = None
            if (acct.get("secret") or {}).get("magpie") and hasattr(self.provider, "package"):
                from core import magpie_accounts
                request["auth"], persist = magpie_accounts.credentials(self.provider, self.name, acct)
                request["persist"] = True
            else:
                request["key"] = self._api_key(acct)
            if self.provider.path == "/messages" and hasattr(self.provider, "package"):
                return self._messages(request, on_chunk, persist)
            return self.host.call(request, on_chunk, on_auth=persist)
        finally:
            self._release_slot(slot)

    def _messages(self, request, on_chunk, persist):
        from plugins import anthropic_messages as messages
        from adapters.openai_compat import UpstreamError
        try:
            request["body"] = messages.payload(request["body"], request["upstream_model"], request["stream"])
        except (ValueError, KeyError, TypeError, AttributeError, NotImplementedError):
            raise UpstreamError(400, "Messages 不支持此请求格式") from None
        push = messages.stream_decoder(request["model"])

        def receive(event):
            if chunk := push(event):
                on_chunk(chunk)

        try:
            result = self.host.call(request, receive if on_chunk else None, on_auth=persist)
            if not on_chunk:
                return messages.completion(result, request["model"])
        except (ValueError, KeyError, TypeError, AttributeError):
            raise UpstreamError(502, "Messages 插件响应不完整") from None

    def chat(self, acct, messages, stream=False, model=None, on_token=None, body=None):
        data = {**(body or {}), "messages": messages}
        if not stream:
            return {"raw": self._request(acct, model, data)}

        def token(chunk):
            if not chunk.get("choices"):
                return  # An OpenAI usage trailer can have no choices.
            delta = chunk["choices"][0].get("delta") or {}
            for field, kind in (("content", "content"), ("reasoning_content", "reasoning")):
                if on_token and delta.get(field):
                    on_token(delta[field], kind)

        self._request(acct, model, data, token)

    def stream_chat(self, acct, model, body, on_sse):
        def send(chunk):
            on_sse("data: " + json.dumps(chunk, ensure_ascii=False, separators=(",", ":")) + "\n\n")

        self._request(acct, model, body, send)
        on_sse("data: [DONE]\n\n")
