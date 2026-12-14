"""SSE 转发边界。适配器在独立线程生产，HTTP 端消费，断连排空后才结算。"""
import json
import queue
import threading
import time
from collections import deque
from contextlib import contextmanager

from anyio import CancelScope, CapacityLimiter, to_thread
from anyio.lowlevel import RunVar
from starlette.responses import StreamingResponse

from core import account_runtime, scrub as scrubmod, sse

_STREAM_LIMIT = RunVar("gateway_stream_limit")


def _stream_limit():
    """每个事件循环独立限制同步取帧。等待慢上游的请求不能占满普通接口的线程名额。"""
    limit = _STREAM_LIMIT.get(None)
    if limit is None:
        limit = CapacityLimiter(to_thread.current_default_thread_limiter().total_tokens)
        _STREAM_LIMIT.set(limit)
    return limit


class FrameBuffer:
    """一个写端和一个读端。缓冲满时暂停生产，超时放弃该上游时唤醒写端。"""

    def __init__(self, capacity=64):
        self._frames = deque()
        self._capacity = capacity
        self._changed = threading.Condition()
        self._closed = False

    def put(self, frame):
        with self._changed:
            while not self._closed and len(self._frames) >= self._capacity:
                self._changed.wait()
            if not self._closed:
                self._frames.append(frame)
                self._changed.notify()

    def take(self, timeout=None, *, batch=False):
        """只合并当前已到达的帧，首帧无需等下一帧。空列表表示已结束。"""
        with self._changed:
            if not self._changed.wait_for(lambda: self._frames or self._closed, timeout):
                raise queue.Empty
            frames = []
            size = 0
            while self._frames:
                item = self._frames.popleft()
                frames.append(item)
                if not batch:
                    break
                size += len(item)
                if size >= 16384 or len(frames) >= 16:
                    break
            self._changed.notify()
            return frames

    def close(self):
        with self._changed:
            self._closed = True
            self._changed.notify_all()


@contextmanager
def forward(produce):
    """回调式适配器和生成器共享同一条交接路径。退出时不在满队列上等待结束标记。"""
    frames = FrameBuffer()

    def run():
        try:
            produce(frames.put)
        finally:
            frames.close()

    worker = threading.Thread(target=account_runtime.worker_target(run), daemon=True, name="gateway-stream")
    worker.start()
    try:
        yield frames
    finally:
        frames.close()


class BilledStreamingResponse(StreamingResponse):
    """断连时显式关闭同步计费迭代器,排空并结算后才结束请求。"""

    def __init__(self, content, **kwargs):
        self._billing_iterator = content
        self._exhausted = False
        super().__init__(self._chunks(), **kwargs)

    async def _chunks(self):
        limit = _stream_limit()
        while True:
            chunk = await to_thread.run_sync(next, self._billing_iterator, None, limiter=limit)
            if chunk is None:
                self._exhausted = True
                return
            yield chunk

    async def __call__(self, scope, receive, send):
        try:
            await super().__call__(scope, receive, send)
        finally:
            if not self._exhausted:
                with CancelScope(shield=True):
                    await to_thread.run_sync(self._billing_iterator.close, limiter=_stream_limit())


def billed_stream(inner, usage_holder, settle):
    """流式计费生命周期包装器。结算沿用准入时的报价和请求编号。

    职责:
      - 记录首字延迟 _t0(由 _sniff_usage 填 frt_ms)
      - 判定 end_reason: done(见终止事件) / eof(上游断流未见终止事件)
        / client_gone(客户端断连) / scanner_error(上游异常)
      - **客户端断连后不 break**,继续排空上游把 usage 合并完
        (否则上游照常计费而平台漏记)
      - 无论何种结局都在最后调 settle(结算幂等由 request_id 保证)
    """
    usage_holder["_t0"] = time.time()
    usage_holder["_parts"] = []
    end_reason = "eof"
    try:
        for chunk in inner:
            try:
                yield chunk
            except GeneratorExit:
                # 客户端断连:继续排空上游以完成计费,但不再向下游写
                end_reason = "client_gone"
                try:
                    for _rest in inner:
                        pass
                except Exception:
                    usage_holder["failed_reason"] = "scanner_error"
                raise
        if usage_holder.get("terminal"):
            end_reason = "done"
    except GeneratorExit:
        raise
    except Exception as e:
        end_reason = "scanner_error"
        usage_holder["error"] = str(e)
        raise
    finally:
        usage_holder.pop("_t0", None)
        parts = usage_holder.pop("_parts")
        if parts:
            usage_holder["text"] = usage_holder.get("text", "") + "".join(parts)
        # 错误之后的 [DONE] 只是协议收尾，不能把失败改判为成功。
        # 断连后仍排空上游；若上游也失败或未正常结束，按上游失败免单。
        if usage_holder.get("failed_reason"):
            end_reason = usage_holder["failed_reason"]
        elif end_reason == "client_gone" and not usage_holder.get("terminal"):
            end_reason = "eof"
        try:
            settle(end_reason)
        except Exception as e:
            print(f"[billing] 结算失败: {e}", flush=True)


def _record(o, usage_holder):
    if o.get("error"):
        usage_holder["failed_reason"] = "error"
    if o.get("usage"):
        usage_holder["usage"] = o["usage"]   # 覆盖式:取最近一次
    for ch in o.get("choices") or []:
        if ch.get("finish_reason") in ("error", "failed"):
            usage_holder["failed_reason"] = "error"
        if ch.get("finish_reason"):
            usage_holder["terminal"] = True
        delta = ch.get("delta") or {}
        c = delta.get("content")
        if isinstance(c, str) and c:
            if "frt_ms" not in usage_holder and usage_holder.get("_t0"):
                usage_holder["frt_ms"] = int(
                    (time.time() - usage_holder["_t0"]) * 1000)
            if "_parts" in usage_holder:
                usage_holder["_parts"].append(c)
            else:
                usage_holder["text"] = usage_holder.get("text", "") + c


def sniff_usage(line, usage_holder):
    """合成帧和代理帧只读取计量信息，不修改线上内容。"""
    _frame(line, usage_holder, None, rewrite=False)


def relay_frame(line, usage_holder, public_model):
    """每帧只解析一次。先采集计量和有效输出，再对外改写模型名和供应商字段。"""
    return _frame(line, usage_holder, public_model, rewrite=True)


def _frame(line, usage_holder, public_model, *, rewrite):
    if not isinstance(line, str) or not line.startswith("data:"):
        return line, False
    payload = line[5:].strip()
    if not payload:
        return line, False
    if payload == "[DONE]":
        if usage_holder is not None:
            usage_holder["terminal"] = True
        return line, True
    try:
        o = json.loads(payload)
    except (ValueError, RecursionError):
        o = None
    if not isinstance(o, dict):
        if usage_holder is not None:
            usage_holder["failed_reason"] = "scanner_error"
        return line, False
    if usage_holder is not None:
        _record(o, usage_holder)
    if not rewrite:
        return line, False
    progress = sse.is_output(o)
    return _rewrite(o, line, public_model), progress


def _rewrite(o, line, public_model):
    changed = False
    for k in ("spoe", "venice", "provider", "upstream", "channel"):
        if k in o:
            o.pop(k, None)
            changed = True
    if public_model and o.get("model") != public_model:
        o["model"] = public_model
        changed = True
    if scrubmod._ON:
        for ch in o.get("choices") or []:
            d = ch.get("delta") or {}
            for k in ("content", "reasoning_content"):
                if isinstance(d.get(k), str):
                    d[k] = scrubmod.scrub(d[k], tidy=False)
                    changed = True
    return ("data: %s\n\n" % json.dumps(o, ensure_ascii=False)) if changed else line
