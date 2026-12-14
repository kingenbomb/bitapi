"""Isolated Python entry point. Only the trusted host supplies the provider path."""
import asyncio
import json
import runpy
import sys

import httpx


def send(ident, **fields):
    sys.stdout.buffer.write(json.dumps({"id": ident, **fields}, ensure_ascii=False,
                                       separators=(",", ":")).encode() + b"\n")


async def dispatch(ident, request, handle, client):
    try:
        result = None
        async for value in handle(client, request):
            if request.get("stream"):
                send(ident, chunk=value)
            else:
                result = value
        send(ident, result=result)
    except httpx.HTTPStatusError as exc:
        code = exc.response.status_code
        # Upstream responses can echo API keys, headers or prompt data.
        message = {400: "上游拒绝了请求参数", 401: "上游 Key 无效", 403: "上游拒绝访问",
                   404: "上游路径或模型不存在", 429: "上游请求受限"}.get(code, "上游请求失败")
        send(ident, error=code if 400 <= code < 600 else 502, message=message)
    except (httpx.TimeoutException, TimeoutError):
        send(ident, error=504, message="上游响应超时")
    except httpx.RequestError:
        send(ident, error=502, message="无法连接上游，请检查地址和证书")
    except NotImplementedError:
        send(ident, error=400, message="该插件不支持当前消息、工具或输出格式")
    except Exception:
        send(ident, error=502, message="插件未收到完整有效的上游响应")


async def _omit_cookies(request):
    # Reuse sockets across accounts, never an upstream session cookie.
    request.headers.pop("cookie", None)


async def main():
    handle = runpy.run_path(sys.argv[1])["handle"]
    pending = {}
    limits = httpx.Limits(max_connections=128, max_keepalive_connections=32, keepalive_expiry=30)
    async with httpx.AsyncClient(trust_env=False, follow_redirects=False, limits=limits,
                                 event_hooks={"request": [_omit_cookies]}) as client:
        while line := await asyncio.to_thread(sys.stdin.buffer.readline):
            command = json.loads(line)
            if "cancel" in command:
                task = pending.get(command["cancel"])
                if task:
                    task.cancel()
                continue
            ident = command["id"]
            task = asyncio.create_task(dispatch(ident, command["request"], handle, client))
            pending[ident] = task
            task.add_done_callback(lambda _, key=ident: pending.pop(key, None))
        for task in pending.values():
            task.cancel()
        await asyncio.gather(*pending.values(), return_exceptions=True)


if __name__ == "__main__":
    asyncio.run(main())
