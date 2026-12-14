"""本机 ASGI 并发对照。独立进程启动，所有请求只访问临时数据库和模拟适配器。"""
import argparse
import asyncio
import json
import math
import os
import tempfile
import time
from pathlib import Path

import httpx


def setup(account_limit=0):
    import server
    from core import adapter, credit

    class LocalAdapter(adapter.Adapter):
        capabilities = [adapter.CAP_CHAT]
        streaming = True
        billing_mode = adapter.BILL_UPSTREAM
        usage = {"prompt_tokens": 8, "completion_tokens": 32, "total_tokens": 40}

        def chat(self, acct, messages, **kwargs):
            time.sleep(.01)
            return {"content": "x" * 32, "usage": self.usage}

        def stream_chat(self, acct, model, body, on_sse):
            time.sleep(.01)
            frame = 'data: {"model":"bench","choices":[{"delta":{"content":"x"}}]}\n\n'
            for _ in range(32):
                on_sse(frame)
            on_sse("data: " + json.dumps({"choices": [{"delta": {}, "finish_reason": "stop"}],
                                        "usage": self.usage}) + "\n\n")
            on_sse("data: [DONE]\n\n")

    db = server.BILLING.db
    for i in range(16):
        ad = LocalAdapter()
        ad.name = f"local-{i}"
        ad.models = [f"local-{i}-{m}" for m in range(32)]
        if i < 4:
            ad.models.append("bench")
            server.DB.upsert_accounts_bulk(ad.name, [
                (str(j), {}, {}, "active", 0) for j in range(128)])
        adapter.register_adapter(ad)
    if account_limit:
        with server.DB._conn() as conn:
            conn.execute("UPDATE accounts SET concurrency=?", (account_limit,))
    adapter._RNG.seed(42)
    db.upsert_pricing("bench", billing_mode="per_request", per_request_price=.01)
    gid = db.create_group(name="local", supported_models=["bench"],
                          billing_policy="balance", concurrency_limit=0)
    uid = db.create_user("bench@example.invalid", "unused", "LOCAL", group_id=gid)
    db.create_api_key(uid, "sk-local-bench")
    credit.credit(uid, 10000, "recharge", "local-seed")
    return server, uid


async def measure(client, n, concurrency, stream):
    samples = []
    requests = iter(range(n))
    body = {"model": "bench", "messages": [{"role": "user", "content": "hello"}],
            "stream": stream}

    async def worker():
        for _ in requests:
            start = time.perf_counter()
            response = await client.post("/v1/chat/completions", json=body)
            samples.append((time.perf_counter() - start) * 1000)
            response.raise_for_status()
            if stream:
                frames = [line[5:].strip() for line in response.text.splitlines()
                          if line.startswith("data:")]
                assert frames[-1] == "[DONE]"
                assert [json.loads(frame)["choices"][0]["delta"] for frame in frames[:-1]] == (
                    [{"content": "x"}] * 32 + [{}])
            else:
                assert response.json()["choices"][0]["message"]["content"] == "x" * 32

    start = time.perf_counter()
    # 有失败也先等所有在途请求返回，不能在工作线程操作 SQLite 时关闭其连接。
    results = await asyncio.gather(*(worker() for _ in range(concurrency)), return_exceptions=True)
    for result in results:
        if isinstance(result, BaseException):
            raise result
    elapsed = time.perf_counter() - start
    samples.sort()
    return dict(stream=stream, requests=n, concurrency=concurrency, rps=round(n / elapsed, 1),
                p50_ms=round(samples[math.ceil(n * .5) - 1], 1),
                p95_ms=round(samples[math.ceil(n * .95) - 1], 1),
                p99_ms=round(samples[math.ceil(n * .99) - 1], 1))


async def run(server, uid, args):
    db = server.BILLING.db
    total = 0
    async with httpx.AsyncClient(transport=httpx.ASGITransport(app=server.app),
                                 base_url="http://local.invalid",
                                 headers={"Authorization": "Bearer sk-local-bench"}) as client:
        for stream in (False, True):
            await measure(client, args.concurrency, args.concurrency, stream)
            total += args.concurrency
            for _ in range(args.rounds):
                result = await measure(client, args.requests, args.concurrency, stream)
                total += args.requests
                c = db._conn()
                counts = c.execute("""SELECT count(*),count(distinct h.request_id),
                    count(distinct l.id),count(distinct u.id)
                    FROM wallet_holds h JOIN usage_logs u ON h.usage_id=u.id
                    JOIN credit_ledger l ON l.idem_key=json_extract(u.pricing_snapshot,'$.ledger_key')
                    WHERE h.state='settled' AND h.user_id=? AND l.amount=-0.01
                    AND u.upstream_account_id IS NOT NULL AND u.input_tokens=8 AND u.output_tokens=32""",
                    (uid,)).fetchone()
                assert tuple(counts) == (total,) * 4, tuple(counts)
                assert c.execute("SELECT count(*) FROM wallet_holds").fetchone()[0] == total
                assert math.isclose(db.get_user(uid)["balance"], 10000 - total * .01)
                assert math.isclose(db.get_api_key("sk-local-bench")["used_quota"], total * .01)
                assert not server.BILLING._inflight and not server.account_runtime.busy_ids()
                assert not server.account_runtime._SELECTED
                print(json.dumps(result), flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--concurrency", type=int, default=64)
    parser.add_argument("--requests", type=int, default=256)
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--account-limit", type=int, default=0, help="单账号并发上限，默认不限")
    options = parser.parse_args()
    if min(options.concurrency, options.requests, options.rounds) < 1 or options.account_limit < 0:
        parser.error("并发数、请求数和轮数须为正整数，单账号并发上限不能为负")
    with tempfile.TemporaryDirectory(prefix="bitapi-load-") as root:
        os.environ.update(BITAPI_DB=str(Path(root) / "mock.db"), BITAPI_PRICING_URL="",
                          BITAPI_API_KEY="local-master", BITAPI_PLUGINS="")
        gateway, owner = setup(options.account_limit)
        try:
            asyncio.run(run(gateway, owner, options))
        finally:
            gateway.BILLING.db._conns.close_all()
            gateway.DB._conns.close_all()
