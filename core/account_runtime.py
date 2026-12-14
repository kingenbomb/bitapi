"""Request-scoped account attribution and real in-flight capacity.

The mutable request context is shared with copied worker contexts; no thread-local
"last account" can leak into another request or a background probe.
"""
from contextlib import contextmanager
from collections import deque
from contextvars import ContextVar, copy_context
from functools import partial
import threading
import time
import hashlib
import urllib.request

_REQUEST = ContextVar("pool_request", default=None)
_NETWORK = ContextVar("pool_network", default=None)
_DEADLINE = ContextVar("pool_deadline", default=None)
_FIRST_OUTPUT_DEADLINE = ContextVar("gpt_first_output_deadline", default=None)
_CREDENTIAL_DEADLINE = ContextVar("gpt_credential_deadline", default=None)
_LOCK = threading.Lock()
_CAPACITY_CHANGED = threading.Condition(_LOCK)
_WAITING = {}
_INFLIGHT = {}
_FAMILY_ACTIVE = {}
_SELECTED = {}
_RECENT = {}


class AccountBusyError(RuntimeError):
    status = 429


class AccountTestTimeout(TimeoutError):
    status = 408


class CredentialRefreshTimeout(TimeoutError):
    code = 504


def bounded_timeout(timeout=None, *, expired=False):
    deadline = _DEADLINE.get()
    first = _FIRST_OUTPUT_DEADLINE.get()
    credential = _CREDENTIAL_DEADLINE.get()
    now = time.monotonic()
    if expired:
        # I/O timers may fire a clock tick early; retain the deadline that
        # selected that timer instead of misclassifying it as stream idleness.
        active = [value for value in (deadline, first, credential) if value is not None]
        if active:
            now = max(now, min(active))
    if deadline is not None:
        remaining = deadline - now
        if remaining <= 0:
            raise AccountTestTimeout("账号测试超时（最多 30 秒），上游未及时返回，请稍后重试")
        timeout = min(timeout, remaining) if timeout is not None else remaining
    if first is not None:
        remaining = first - now
        if remaining <= 0:
            from core.sse import FirstOutputTimeout
            raise FirstOutputTimeout("GPT first output timeout: no semantic output")
        timeout = min(timeout, remaining) if timeout is not None else remaining
    if credential is not None:
        remaining = credential - now
        if remaining <= 0:
            raise CredentialRefreshTimeout("GPT credential refresh timed out after 30 seconds")
        timeout = min(timeout, remaining) if timeout is not None else remaining
    return timeout


@contextmanager
def credential_budget(seconds=30):
    previous = _CREDENTIAL_DEADLINE.get()
    end = time.monotonic() + seconds
    token = _CREDENTIAL_DEADLINE.set(min(previous, end) if previous is not None else end)
    try:
        try:
            yield
        except Exception as error:
            if isinstance(error, TimeoutError) or getattr(error, "code", None) == 28:
                bounded_timeout(expired=True)
            raise
        bounded_timeout()
    finally:
        _CREDENTIAL_DEADLINE.reset(token)


@contextmanager
def first_output_budget(seconds):
    token = _FIRST_OUTPUT_DEADLINE.set(time.monotonic() + seconds if seconds > 0 else None)
    try:
        yield
    finally:
        _FIRST_OUTPUT_DEADLINE.reset(token)


def first_output_received():
    _FIRST_OUTPUT_DEADLINE.set(None)


@contextmanager
def test_budget(seconds=30):
    """Share one GPT test deadline across credentials, slot wait and upstream I/O."""
    previous = _DEADLINE.get()
    end = time.monotonic() + seconds
    token = _DEADLINE.set(min(previous, end) if previous is not None else end)
    try:
        try:
            yield
        except Exception as exc:
            # libcurl may finish its millisecond timer just before our deadline.
            if isinstance(exc, TimeoutError) or getattr(exc, "code", None) == 28:
                raise AccountTestTimeout("账号测试超时（最多 30 秒），上游未及时返回，请稍后重试") from None
            bounded_timeout()
            raise
        bounded_timeout()
    finally:
        _DEADLINE.reset(token)


@contextmanager
def refresh_lock(lock):
    remaining = bounded_timeout()
    acquired = lock.acquire() if remaining is None else lock.acquire(timeout=min(5, remaining))
    if not acquired:
        bounded_timeout()
        raise AccountBusyError("账号正在刷新凭据，排队超过 5 秒，请稍后测试")
    try:
        yield
    finally:
        lock.release()


class AccountContextMiddleware:
    def __init__(self, app):
        self.app = app

    async def __call__(self, scope, receive, send):
        if scope["type"] not in ("http", "websocket"):
            return await self.app(scope, receive, send)
        headers = {k.decode().lower(): v.decode() for k, v in scope.get("headers", [])}
        ua = (headers.get("user-agent", "") + " " + headers.get("originator", "")).lower()
        token = _REQUEST.set({"group_id": None, "account": None, "client": {
            "owner": hashlib.sha256(headers.get("authorization", headers.get("x-api-key", "")).removeprefix("Bearer ").strip().encode()).hexdigest(),
            "codex": "codex" in ua, "headers": headers,
            "session": headers.get("session_id") or headers.get("x-session-id") or headers.get("x-codex-session-id")}})
        try:
            await self.app(scope, receive, send)
        finally:
            clear_selection()
            _REQUEST.reset(token)


def worker_target(fn):
    """Raw threading.Thread does not inherit ContextVars (unlike to_thread)."""
    return partial(copy_context().run, fn)


def bind_group(group):
    ctx = _REQUEST.get()
    if ctx is not None:
        ctx["group_id"] = (group or {}).get("id")


def group_id():
    return (_REQUEST.get() or {}).get("group_id")


def bind_request(body):
    ctx = _REQUEST.get()
    if ctx is not None:
        ctx["model"] = body.get("model")
        client = ctx.setdefault("client", {})
        if body.get("prompt_cache_key"):
            client["session"] = str(body["prompt_cache_key"])


def request_context():
    return _REQUEST.get() or {}


def attribution(channel):
    row = (_REQUEST.get() or {}).get("account")
    return row if row and row["channel"] == channel else None


def capacity(account_id):
    with _LOCK:
        return max(_INFLIGHT.get(account_id, 0), _FAMILY_ACTIVE.get(account_id, 0))


def busy_ids():
    with _LOCK:
        return dict(_INFLIGHT)


def rpm(account_id):
    with _LOCK:
        return _recent_count(account_id, time.time())


def _recent_count(aid, now):
    recent = _RECENT.get(aid)
    if not recent:
        return 0
    while recent and recent[0] <= now - 60:
        recent.popleft()
    return len(recent)


def capacity_limit(db, account):
    parent = account
    if account.get("channel") == "gpt":
        from core.gpt_runtime import credential_account
        parent = credential_account(db, account)
    return parent["id"], parent.get("concurrency") or 0


def saturated(account, db=None):
    family, limit = capacity_limit(db, account) if db is not None else (account["id"], account.get("concurrency") or 0)
    with _LOCK:
        return _full(account, family, limit)


def _full(account, family, limit):
    aid = account["id"]
    rate = account.get("base_rpm")
    return bool((limit and _FAMILY_ACTIVE.get(family, 0) + _SELECTED.get(family, 0) >= limit)
                or (rate and _recent_count(aid, time.time()) + _SELECTED.get(aid, 0) >= rate))


def _unselect(ctx):
    aid = ctx.pop("selected_id", None)
    if aid is not None:
        _decrement(_SELECTED, aid)


def clear_selection():
    """调用未派发就退出，或刷新失败重新选号时，释放临时占位。"""
    ctx = _REQUEST.get()
    if ctx is not None and ctx.get("selected_id") is not None:
        with _LOCK:
            _unselect(ctx)


def select_for_dispatch(account):
    """普通号池在轮换写盘前先占候选，避免异步启动的多条流都选中同一个空位。

    只有实际进入 dispatch 才记 RPM 和调用归属。GPT 使用自己的父子账号等待队列。
    """
    ctx = _REQUEST.get()
    if not ctx or not ctx.get("model") or account.get("channel") == "gpt":
        return True
    aid, limit = account["id"], account.get("concurrency") or 0
    if not limit and not account.get("base_rpm"):
        return True
    with _LOCK:
        if _full(account, aid, limit):
            return False
        _SELECTED[aid] = _SELECTED.get(aid, 0) + 1
        ctx["selected_id"] = aid
        return True


@contextmanager
def network(db, account):
    token = _NETWORK.set((db, account))
    try:
        yield
    finally:
        _NETWORK.reset(token)


def urlopen(request, timeout):
    timeout = bounded_timeout(timeout)
    selected = _NETWORK.get()
    is_gpt = bool(selected and selected[1].get("channel") == "gpt")
    if selected and selected[1].get("channel") == "gpt" and (selected[1].get("meta") or {}).get("parent_account_id"):
        from core.gpt_runtime import credential_account
        selected = (selected[0], credential_account(*selected))
    proxy_url = None
    if selected and selected[1].get("proxy_id"):
        db, row = selected
        proxy = db.get_pool_proxy(row["proxy_id"])
        if not proxy or not proxy["enabled"]:
            raise RuntimeError("account proxy is unavailable")
        proxy_url = proxy["url"]
    if is_gpt:
        from core.gpt_transport import open_request
        return open_request(request, timeout, proxy_url)
    if proxy_url:
        opener = urllib.request.build_opener(urllib.request.ProxyHandler(
            {"http": proxy_url, "https": proxy_url}))
        return opener.open(request, timeout=timeout)
    return urllib.request.urlopen(request, timeout=timeout)


def _reserve_family(account, family, limit):
    """锁内只调度，不查询数据库。父子账号共用名额。"""
    with _CAPACITY_CHANGED:
        ctx = _REQUEST.get()
        if ctx is not None and ctx.get("selected_id") == account["id"]:
            _unselect(ctx)
        queued = False
        if limit and _FAMILY_ACTIVE.get(family, 0) >= limit:
            import config
            if account.get("channel") != "gpt" or _WAITING.get(family, 0) >= config.GPT_ACCOUNT_MAX_WAITING:
                raise AccountBusyError("account concurrency queue is full")
            end = time.monotonic() + config.GPT_ACCOUNT_WAIT_TIMEOUT
            _WAITING[family] = _WAITING.get(family, 0) + 1
            queued = True
            try:
                while _FAMILY_ACTIVE.get(family, 0) >= limit:
                    left = bounded_timeout(end - time.monotonic())
                    if left <= 0:
                        raise AccountBusyError("account concurrency queue wait timed out")
                    _CAPACITY_CHANGED.wait(left)
                bounded_timeout()
            finally:
                _WAITING[family] -= 1
                if not _WAITING[family]:
                    del _WAITING[family]
        if not queued:
            _enter_account(account["id"], account.get("base_rpm") or 0)
        _FAMILY_ACTIVE[family] = _FAMILY_ACTIVE.get(family, 0) + 1
        return queued


def _revalidate_queued(db, account, family):
    from core.gpt_runtime import eligible
    current = db.get_account(account["id"])
    context = request_context()
    if (not current or current["status"] != "active"
            or (current.get("meta") or {}).get("admin_paused")
            or current.get("temp_until", 0) > time.time()
            or not eligible(db, current, context.get("model"), context.get("client"))
            or capacity_limit(db, current)[0] != family):
        raise AccountBusyError("queued account is no longer available")
    return current


def _enter_account(aid, rate):
    """持有 _LOCK 时把候选转成真实调用，限速失败不计入在途。"""
    now = time.time()
    recent_count = _recent_count(aid, now)
    if rate and recent_count >= rate:
        raise AccountBusyError("account rate limit reached")
    _RECENT.setdefault(aid, deque()).append(now)
    _INFLIGHT[aid] = _INFLIGHT.get(aid, 0) + 1


def _decrement(counts, key):
    counts[key] -= 1
    if not counts[key]:
        del counts[key]


@contextmanager
def dispatch(db, account, *, record=True, clear_error=True):
    aid = account["id"]
    family, limit = capacity_limit(db, account)
    queued = _reserve_family(account, family, limit)
    entered = not queued
    try:
        if queued:
            current = _revalidate_queued(db, account, family)
            with _LOCK:
                _enter_account(aid, current.get("base_rpm") or 0)
                entered = True
        if record:
            now = int(time.time())
            db.update_account(aid, last_used_at=now, **({"last_error": ""} if clear_error else {}))
            ctx = _REQUEST.get()
            if ctx is not None:
                ctx.setdefault("attempts", []).append({"channel": account["channel"], "account_id": aid,
                                                       "at_ms": int(time.time() * 1000)})
                ctx["account"] = {"id": aid, "channel": account["channel"],
                                  "rate_multiplier": account.get("rate_multiplier", 1)}
        with network(db, account):
            yield
    finally:
        with _CAPACITY_CHANGED:
            if entered:
                _decrement(_INFLIGHT, aid)
            _decrement(_FAMILY_ACTIVE, family)
            if family in _WAITING:
                _CAPACITY_CHANGED.notify_all()


def call(db, adapter, method, account, *args, **kwargs):
    with dispatch(db, account):
        try:
            return getattr(adapter, method)(account, *args, **kwargs)
        except Exception as exc:
            if account.get("channel") == "gpt":
                from core.gpt_request_policy import mark_failure
                mark_failure(db, account["id"], exc, request_context().get("model"))
            else:
                from core.account_management import safe_error
                db.update_account(account["id"], last_error=safe_error(exc, account))
            raise
