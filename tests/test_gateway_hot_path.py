"""单 worker 并发回归。只使用临时数据库和本地假上游。"""
import asyncio
import sqlite3
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from unittest.mock import patch

import pytest
from anyio import to_thread

from core import account_runtime as runtime, adapter, credit, gateway_writes, wallet
from core.billing import RateLimitError
from core.pool import Pool
from core.stream_forwarding import BilledStreamingResponse, FrameBuffer, billed_stream, forward, relay_frame
from tests.test_audit_security import env  # noqa: F401


def _pending(e, rid, amount):
    user, group = e.billing.resolve_user_by_key("sk-security")
    price = {"billing_mode": "per_request", "per_request_price": amount}
    user = dict(user, _price_quote=("sample", e.gid, price))
    ident = wallet.reserve(e.db, user, group, rid, {})
    # 模拟计量持久化后进程中断，恢复时只读已冻结的首份计量。
    with patch.object(e.billing, "_commit_usage"):
        e.billing.record_usage(user, group, "mock", "sample", request_id=rid)
    return ident


def _together(e, ids):
    """先堵住队首，再让全部重试进入同一个批次，不依赖机器写盘耗时。"""
    ready, finish = threading.Event(), threading.Event()
    writer = e.db._conns._writer

    def head(conn):
        ready.set()
        assert finish.wait(10)

    with ThreadPoolExecutor(len(ids) + 1) as pool:
        first = pool.submit(e.db.gateway_write, head)
        try:
            assert ready.wait(5)
            futures = [pool.submit(e.billing.retry_settlement, ident, e.aid) for ident in ids]
            deadline = time.monotonic() + 5
            while True:
                with writer._lock:
                    if len(writer._pending) == len(ids) + 1:
                        break
                assert time.monotonic() < deadline
                time.sleep(.002)
        finally:
            finish.set()
        first.result(timeout=5)
    return futures


def test_same_batch_isolates_failed_debit_and_replayed_request(env):
    a, b, c = [_pending(env, f"bill-{i}", i) for i in (1, 2, 3)]
    touch = env.db.touch_api_key
    published = []

    def fail_one(kid, spent, transaction):
        touch(kid, spent, transaction=transaction)
        if spent == 2:
            raise ValueError("key write interrupted")

    def after_commit(entry):
        with closing(sqlite3.connect(env.db.path)) as observer:
            published.append(observer.execute(
                "SELECT amount FROM credit_ledger WHERE id=?", (entry["id"],)).fetchone()[0])

    with patch.object(env.db, "touch_api_key", side_effect=fail_one), \
            patch.object(credit, "publish_balance_change", side_effect=after_commit), \
            patch("core.billing.emit") as recorded, \
            patch.object(gateway_writes, "_commit", wraps=gateway_writes._commit) as commits:
        one, bad, three, duplicate = _together(env, [a, b, c, a])
        assert [len(call.args[1]) for call in commits.call_args_list] == [1, 4]
        assert one.result() == duplicate.result() != three.result()
        with pytest.raises(ValueError, match="key write"):
            bad.result()
        assert recorded.call_count == 2
        assert sorted(published) == [-3, -1]
    assert env.db.get_user(env.uid)["balance"] == 96
    assert env.db.get_api_key("sk-security")["used_quota"] == 4
    assert env.db._conn().execute("SELECT state FROM wallet_holds WHERE id=?", (b,)).fetchone()[0] == "pending"
    env.billing.retry_settlement(b, env.aid)
    assert env.db.get_user(env.uid)["balance"] == 94
    assert len(env.db.list_ledger(env.uid, reason="usage")) == 3


def test_commit_failure_rolls_back_whole_batch_without_events(env):
    ids = [_pending(env, f"pending-{n}", 1) for n in range(3)]
    conn = env.db._conn()
    conn.executescript("""
        CREATE TABLE failed_commit(uid INTEGER REFERENCES users(id) DEFERRABLE INITIALLY DEFERRED);
        CREATE TRIGGER reject_commit AFTER INSERT ON usage_logs
        BEGIN INSERT INTO failed_commit VALUES(-999); END;
    """)
    with patch("core.billing.emit") as usage, patch.object(credit, "publish_balance_change") as change:
        for task in _together(env, ids):
            with pytest.raises(sqlite3.IntegrityError):
                task.result()
        usage.assert_not_called()
        change.assert_not_called()
    assert env.db.get_user(env.uid)["balance"] == 100
    assert env.db.get_api_key("sk-security")["used_quota"] == 0
    assert conn.execute("SELECT COUNT(*) FROM wallet_holds WHERE state='pending'").fetchone()[0] == 3
    assert not env.db.recent_usage(env.uid) and not env.db.list_ledger(env.uid, reason="usage")
    conn.execute("DROP TRIGGER reject_commit")
    assert env.billing.retry_settlement(ids[0], env.aid)
    assert env.db.get_user(env.uid)["balance"] == 99


def test_group_windows_keep_subscription_exclusion_and_order(env):
    now = int(time.time())
    for days, value in [(0, 2), (4, 3), (20, 4), (35, 5)]:
        log = env.db.add_usage(env.uid, input_tokens=value)
        with env.db._conn() as conn:
            conn.execute("UPDATE usage_logs SET created_at=? WHERE id=?", (now - days * 86400, log))
    env.db.add_usage(env.uid, input_tokens=100, pricing_snapshot={"subscription": {"source": "overage"}})
    starts = [now - days * 86400 for days in (1, 7, 30)]
    assert env.db.group_usage_windows(env.uid, starts, "tokens") == (2, 5, 9)
    assert env.db.group_usage_windows(env.uid, starts, "requests") == (1, 2, 3)
    group = dict(billing_policy="quota", daily_limit=3, weekly_limit=5, monthly_limit=7, limit_unit="tokens")
    with pytest.raises(RateLimitError, match="weekly_limit"):
        env.billing.precheck(env.db.get_user(env.uid), group)


def test_route_index_observes_discovery_and_protects_catalog():
    ad = adapter.Adapter()
    ad.name, ad.models = "fixture-channel", ["fixture-a"]
    adapter.register_adapter(ad)
    try:
        copy = adapter.model_to_channel()
        copy.clear()
        assert adapter.primary_channel("fixture-a") == ad.name
        ad.models[:] = ["fixture-b"]
        assert not adapter.model_routes("fixture-a")
        assert adapter.model_routes("fixture-b") == [ad.name]
        assert adapter.model_routes(ad.name) == [ad.name]
    finally:
        adapter.unregister_adapter(ad.name)
    assert not adapter.model_routes("fixture-b")


def test_saturated_pool_uses_small_pages_without_skipping_next_account(env):
    db = env.pool
    db.upsert_accounts_bulk("mock", [(str(i), {}, {}, "active", 0) for i in range(40)])
    pool = Pool(db)
    with patch.object(runtime, "saturated", side_effect=lambda a, db: int(a["identity"]) < 32), \
            patch.object(db, "active_candidates", wraps=db.active_candidates) as pick:
        selected = pool.get_valid_account("mock", adapter.Adapter())
        assert selected["identity"] == "32"
        assert pick.call_count == 3


@pytest.mark.parametrize("constraint", ["concurrency", "base_rpm"])
def test_simultaneous_picks_reserve_distinct_slots_before_rotation(env, monkeypatch, constraint):
    monkeypatch.setattr(runtime, "_RECENT", {})
    db = env.pool
    db.upsert_accounts_bulk("mock", [(str(i), {}, {}, "active", 0) for i in range(8)])
    with db._conn() as conn:
        conn.execute(f"UPDATE accounts SET {constraint}=1 WHERE channel='mock'")
    pool = Pool(db)
    all_picked = threading.Barrier(8, timeout=5)
    monkeypatch.setattr(pool, "_rotate", lambda aid: all_picked.wait())

    async def request(scope, receive, send):
        runtime.bind_request({"model": "sample"})
        row = pool.get_valid_account("mock", adapter.Adapter())
        scope["id"] = row["id"]
        if scope["cancel"]:
            return  # 选中后还没调上游就结束，不应计入 RPM。
        with runtime.dispatch(db, row, record=False):
            assert runtime.capacity(row["id"]) == 1

    def run(i):
        scope = {"type": "http", "cancel": i == 0}
        asyncio.run(runtime.AccountContextMiddleware(request)(scope, None, None))
        return scope["id"]

    with ThreadPoolExecutor(8) as workers:
        ids = list(workers.map(run, range(8)))
    assert len(set(ids)) == 8
    assert [runtime.rpm(aid) for aid in ids] == [0] + [1] * 7
    assert all(aid not in runtime._SELECTED and runtime.capacity(aid) == 0 for aid in ids)


def test_paused_queued_account_releases_slot_without_blocking_other_families(env):
    db = env.pool
    aid = db.upsert_account("gpt", "queued", status="active")
    db.update_account(aid, concurrency=1)
    row = db.get_account(aid)
    waiting = threading.Event()
    wait = runtime._CAPACITY_CHANGED.wait
    get = db.get_account

    def observed_wait(timeout):
        waiting.set()
        return wait(timeout)

    def read(ident):
        assert runtime._LOCK.acquire(blocking=False)
        runtime._LOCK.release()
        return get(ident)

    def run():
        with runtime.dispatch(db, row, record=False):
            pytest.fail("paused account must not be dispatched")

    with ThreadPoolExecutor(1) as pool, patch.object(db, "get_account", side_effect=read), \
            patch.object(runtime._CAPACITY_CHANGED, "wait", side_effect=observed_wait):
        with runtime.dispatch(db, row, record=False):
            task = pool.submit(run)
            assert waiting.wait(2)
            db.update_account(aid, meta={"admin_paused": True})
        with pytest.raises(runtime.AccountBusyError, match="no longer"):
            task.result(timeout=5)
    assert runtime.capacity(aid) == 0 and aid not in runtime._WAITING


def test_full_buffer_wakes_writer_on_timeout_and_only_combines_ready_frames():
    buffer = FrameBuffer(capacity=1)
    entered = threading.Event()
    buffer.put("first")

    def write():
        entered.set()
        buffer.put("abandoned")

    with ThreadPoolExecutor(1) as pool:
        task = pool.submit(write)
        try:
            assert entered.wait(2) and not task.done()
        finally:
            buffer.close()
        task.result(timeout=2)
    assert buffer.take(batch=True) == ["first"]
    assert buffer.take() == []


def test_stream_drains_more_than_buffer_capacity_and_keeps_final_usage():
    holder, reasons = {}, []

    def produce(send):
        for _ in range(200):
            send('data: {"choices":[{"delta":{"content":"x"}}]}\n\n')
        send('data: {"usage":{"completion_tokens":200}}\n\n')
        send("data: [DONE]\n\n")

    def read():
        with forward(produce) as frames:
            while items := frames.take(timeout=3, batch=True):
                yield "".join(relay_frame(line, holder, "m")[0] for line in items)

    stream = billed_stream(read(), holder, reasons.append)
    assert next(stream)
    stream.close()
    assert reasons == ["client_gone"]
    assert holder["text"] == "x" * 200 and holder["usage"]["completion_tokens"] == 200


def test_slow_stream_leaves_default_worker_available_for_nonstream_requests():
    async def check():
        started, finish = threading.Event(), threading.Event()

        def blocked():
            started.set()
            assert finish.wait(5)
            yield b"data: [DONE]\n\n"

        limit = to_thread.current_default_thread_limiter()
        before = limit.total_tokens
        limit.total_tokens = 1
        response = BilledStreamingResponse(blocked(), media_type="text/event-stream")
        stream = response.body_iterator
        first = asyncio.create_task(anext(stream))
        try:
            assert await asyncio.to_thread(started.wait, 2)
            assert await asyncio.wait_for(to_thread.run_sync(lambda: "healthy"), 1) == "healthy"
        finally:
            finish.set()
            limit.total_tokens = before
            assert await first == b"data: [DONE]\n\n"
            assert await anext(stream, None) is None

    asyncio.run(check())


def test_cache_invalidation_wins_over_an_older_inflight_lookup(env):
    billing = env.billing
    billing.cache_ttl = 60
    loaded, resume = threading.Event(), threading.Event()
    resolve_group = env.db.effective_group

    def blocked(user):
        group = resolve_group(user)
        loaded.set()
        assert resume.wait(5)
        return group

    with ThreadPoolExecutor(1) as pool, patch.object(env.db, "effective_group", side_effect=blocked):
        request = pool.submit(billing.resolve_user_by_key, "sk-security")
        try:
            assert loaded.wait(3)
            env.db.update_group(env.gid, supported_models=["revised"])
            billing.invalidate("sk-security")
        finally:
            resume.set()
        request.result(timeout=3)
    _, current = billing.resolve_user_by_key("sk-security")
    assert current["supported_models"] == ["revised"]
