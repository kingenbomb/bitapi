"""Real worker + loopback Messages fixture. No external account or payment is used."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import threading

import pytest
from fastapi.testclient import TestClient

import config
import server
from adapters.openai_compat import UpstreamError
from core import adapter, auth, channels, credit, pool_state, portal_state, provider_plugins
from core.billing import Billing
from core.db import DB
from core.pool import Pool
from core.pricing import Pricing
from core.user_db import UserDB
import routers.portal as portal

PLUGIN = "/api/admin/plugins/providers/anthropic-messages"
CHANNEL = "/api/admin/channels/messages-test"
API_KEY = "mock-provider-private-key"
MODEL = "test-messages-public"
CHAT = {"model": MODEL, "messages": [{"role": "user", "content": "hello"}], "max_tokens": 32}
USAGE = {"input_tokens": 12, "output_tokens": 5, "cache_read_input_tokens": 7, "cache_creation_input_tokens": 3}


class MessagesFixture(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def _reply(self, value, status=200, mime="application/json"):
        data = value if isinstance(value, bytes) else json.dumps(value).encode()
        self.send_response(status)
        self.send_header("Content-Type", mime)
        self.send_header("Set-Cookie", "mock-session=private; Path=/")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        if not self.path.startswith("/v1/models?") or self.headers.get("x-api-key") != API_KEY:
            return self._reply({"error": "secret " + self.headers.get("x-api-key", "")}, 401)
        final = "after_id=" in self.path
        self._reply({"data": [{"id": "other" if final else "private"}],
                     "has_more": not final, "last_id": "private"})

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["content-length"])))
        self.server.requests.append((body, self.headers))
        if self.path != "/v1/messages" or self.headers.get("x-api-key") != API_KEY:
            return self._reply({"error": "bad key"}, 401)
        identifier = body["messages"][-1]["content"][0].get("text", "ok")
        tool = bool(body.get("tools"))
        finish = "tool_use" if tool else "end_turn"
        block = ({"type": "tool_use", "id": "tool1", "name": "lookup", "input": {"city": "SH"}}
                 if tool else {"type": "text", "text": identifier})
        if not body.get("stream"):
            return self._reply({"id": "msg1", "content": [block], "stop_reason": finish, "usage": USAGE})
        frames = [
            {"type": "message_start", "message": {"id": "msg2", "usage": dict(USAGE, output_tokens=1)}},
            {"type": "content_block_start", "index": 0,
             "content_block": dict(block, input={}) if tool else {"type": "text", "text": ""}},
            {"type": "content_block_delta", "index": 0, "delta": (
                {"type": "input_json_delta", "partial_json": '{"city":"SH"}'} if tool
                else {"type": "text_delta", "text": identifier})},
            {"type": "content_block_stop", "index": 0},
            {"type": "message_delta", "delta": {"stop_reason": finish}, "usage": {"output_tokens": 5}},
        ]
        if identifier != "truncate":
            frames.append({"type": "message_stop"})
        if identifier == "wait":
            self.server.started.set()
            self.server.release.wait(10)
        self._reply("".join("data: " + json.dumps(f) + "\n\n" for f in frames).encode(),
                    mime="text/event-stream")


@pytest.fixture
def gateway(tmp_path, monkeypatch):
    old_db = portal_state.USER_DB
    db = UserDB(str(tmp_path / "site.db"))
    accounts = DB(str(tmp_path / "pool.db"))
    pool = Pool(accounts)
    pricing = Pricing(db, cache_ttl=0)
    billing = Billing(db, pricing=pricing)
    upstream = ThreadingHTTPServer(("127.0.0.1", 0), MessagesFixture)
    upstream.requests = []
    upstream.started, upstream.release = threading.Event(), threading.Event()
    thread = threading.Thread(target=upstream.serve_forever, daemon=True)
    thread.start()
    with monkeypatch.context() as patch, closing(TestClient(server.app)) as client:
        patch.setattr(config, "JWT_SECRET", "messages-test-secret-at-least-32-bytes")
        for module in (portal_state, portal, server):
            patch.setattr(module, "USER_DB", db, raising=False)
            patch.setattr(module, "PRICING", pricing, raising=False)
            patch.setattr(module, "BILLING", billing)
        for module in (pool_state, server):
            patch.setattr(module, "DB", accounts)
            patch.setattr(module, "POOL", pool)
        portal_state.rebind(db)
        channels.reload(db)
        portal_state.apply_channel_switches()
        gid = db.create_group("messages", billing_policy="balance", supported_models=["*"])
        uid = db.create_user("test@example.com", "fixture", "UM1", group_id=gid)
        aid = db.create_user("admin@example.com", "fixture", "AM1", role="admin", group_id=gid)
        db.create_api_key(uid, "sk-test-messages")
        credit.credit(uid, 10, "admin", "fake-credit")
        db.upsert_pricing(MODEL, billing_mode="token", input_price=10, output_price=20)
        client.admin = {"Authorization": "Bearer " + auth.issue_token(aid, role="admin")}
        client.member = {"Authorization": "Bearer " + auth.issue_token(uid)}
        client.api = {"Authorization": "Bearer sk-test-messages"}
        client.uid, client.db, client.upstream = uid, db, upstream
        client.base = "http://127.0.0.1:%s/v1" % upstream.server_port
        client.channel = {"name": "messages-test", "base_url": client.base, "type": "anthropic-messages",
                          "models": [MODEL], "model_map": {MODEL: "private"}}
        try:
            yield client
        finally:
            upstream.release.set()
            provider_plugins.shutdown()
            upstream.shutdown()
            upstream.server_close()
            thread.join()
            db._conns.close_all()
            accounts._conns.close_all()
    portal_state.rebind(old_db)
    channels.reload(old_db)
    portal_state.apply_channel_switches()


def action(client, name):
    response = client.post(PLUGIN, json={"action": name}, headers=client.admin)
    assert response.status_code == 200, response.text
    return response.json()


def connect(client):
    assert not action(client, "install")["enabled"]
    assert action(client, "enable")["enabled"]
    response = client.post("/api/admin/channels", json=client.channel, headers=client.admin)
    assert response.status_code == 200, response.text
    assert not adapter.model_routes(MODEL)
    keys = client.post(CHANNEL + "/keys", json={"keys": [API_KEY]}, headers=client.admin)
    assert keys.json()["imported"] == 1
    assert client.patch(CHANNEL + "/switch", json={"disabled": False}, headers=client.admin).is_success
    assert adapter.model_routes(MODEL) == ["messages-test"]


def test_catalog_permissions_discovery_and_state(gateway):
    c = gateway
    assert c.post(PLUGIN, json={"action": "install"}, headers=c.member).status_code == 403
    assert c.post(PLUGIN + "/models", json={"base_url": c.base, "api_key": API_KEY}, headers=c.member).status_code == 403
    assert c.post(PLUGIN, json={"action": "enable"}, headers=c.admin).status_code == 409
    assert c.post("/api/admin/channels", json=c.channel, headers=c.admin).status_code == 400
    connect(c)
    for base in ("http://example.org", "https://user:password@example.org", c.base + "?secret=x"):
        assert c.post(PLUGIN + "/models", json={"base_url": base, "api_key": API_KEY},
                      headers=c.admin).status_code == 400
    models = c.post(PLUGIN + "/models", json={"base_url": c.base, "api_key": API_KEY}, headers=c.admin)
    assert models.json() == {"models": ["private", "other"]}
    bad = c.post(PLUGIN + "/models", json={"base_url": c.base, "api_key": "wrong-secret"}, headers=c.admin)
    assert bad.status_code == 502 and "wrong-secret" not in bad.text
    catalog = c.get("/api/admin/plugins", headers=c.admin).json()
    assert "messages-test" not in catalog["reward_channels"]
    assert catalog["providers"][0]["channels"][0]["name"] == "messages-test"
    assert "wrong-secret" not in str(catalog) and API_KEY not in str(c.db.list_admin_audit())
    for change in ({"type": "openai"}, {"base_url": c.base + "/other"}, {"headers": {"x-api-key": "x"}}):
        assert c.patch(CHANNEL, json={**c.channel, **change}, headers=c.admin).status_code == 400
    for stream in (False, True):
        probe = c.post(CHANNEL + "/test", headers=c.admin, json={"model": MODEL, "stream": stream})
        assert probe.json()["ok"], probe.text
        assert probe.json()["usage"]["prompt_tokens"] == 22
    assert not c.db.recent_usage(c.uid)
    provider_plugins.shutdown()
    channels.reload(c.db)
    assert adapter.model_routes(MODEL)
    action(c, "disable")
    assert not adapter.model_routes(MODEL) and not adapter.model_routes("messages-test")
    assert c.patch(CHANNEL + "/switch", json={"disabled": False}, headers=c.admin).status_code == 409
    assert c.post(CHANNEL + "/test", json={}, headers=c.admin).status_code == 409
    assert not any(m["id"] == MODEL for m in c.get("/v1/models", headers=c.api).json()["data"])
    action(c, "enable")
    c.patch(CHANNEL + "/switch", json={"disabled": True}, headers=c.admin)
    action(c, "uninstall")
    action(c, "install")
    action(c, "enable")
    assert not adapter.model_routes(MODEL)
    assert c.db.get_channel("messages-test")["type"] == "anthropic-messages"
    assert pool_state.DB.stats("messages-test")["messages-test"]["total"] == 1


def test_gateway_tools_stream_and_settlement(gateway):
    c = gateway
    connect(c)
    body = {**CHAT, "tools": [{"type": "function", "function": {"name": "lookup"}}],
            "tool_choice": {"type": "function", "function": {"name": "lookup"}}}
    response = c.post("/v1/chat/completions", json=body, headers=c.api)
    assert response.status_code == 200, response.text
    data = response.json()
    assert data["choices"][0]["message"]["tool_calls"][0]["function"]["name"] == "lookup"
    assert data["model"] == MODEL and data["usage"]["total_tokens"] == 27
    payload, headers = c.upstream.requests[-1]
    assert payload["model"] == "private" and headers.get("Authorization") is None
    assert payload["tool_choice"] == {"type": "tool", "name": "lookup"}
    reply = c.post("/v1/chat/completions", json={**body, "stream": True}, headers=c.api)
    assert reply.status_code == 200 and "[DONE]" in reply.text and "private" not in reply.text
    events = [json.loads(line[6:]) for line in reply.text.splitlines() if line.startswith("data: {")]
    assert events[1]["choices"][0]["delta"]["tool_calls"][0]["function"]["arguments"] == '{"city":"SH"}'
    assert events[-1]["choices"][0]["finish_reason"] == "tool_calls"
    assert events[-1]["usage"] == data["usage"]
    logs = c.db.recent_usage(c.uid)
    assert len(logs) == 2
    for log in logs:
        assert (log["channel"], log["model"], log["token_source"]) == ("messages-test", MODEL, "upstream")
        snapshot = log["pricing_snapshot"]
        read, write = snapshot["cache_read_tokens"], snapshot["cache_write_tokens"]
        assert (log["input_tokens"], read, write, log["output_tokens"]) == (12, 7, 3, 5)
        assert log["input_tokens"] + read + write == data["usage"]["prompt_tokens"] == 22
        assert log["upstream_account_id"] and log["actual_cost"] > 0
    assert c.db.get_user(c.uid)["balance"] == pytest.approx(10 - sum(log["actual_cost"] for log in logs))
    balance = c.db.get_user(c.uid)["balance"]
    incomplete = c.post("/v1/chat/completions", headers=c.api, json={**CHAT, "stream": True,
                        "messages": [{"role": "user", "content": "truncate"}]})
    assert "truncate" in incomplete.text and "[DONE]" not in incomplete.text
    log = c.db.recent_usage(c.uid, limit=1)[0]
    assert log["pricing_snapshot"]["end_reason"] == "scanner_error" and log["actual_cost"] == 0
    assert c.db.get_user(c.uid)["balance"] == balance
    action(c, "uninstall")
    assert len(c.db.recent_usage(c.uid)) == 3
    assert not adapter.model_routes(MODEL)


def test_worker_multiplex_and_drain(gateway):
    c = gateway
    connect(c)
    ad = adapter.get_adapter("messages-test")
    account = {"id": 123, "secret": {"api_key": API_KEY}}

    def chat(value):
        frames = []
        ad.stream_chat(account, MODEL, {"messages": [{"role": "user", "content": value}]}, frames.append)
        return frames

    with ThreadPoolExecutor(max_workers=12) as executor:
        pending = executor.submit(chat, "wait")
        assert c.upstream.started.wait(6)
        values = ["unique-%s" % n for n in range(16)]
        for expected, frames in zip(values, executor.map(chat, values)):
            assert json.loads(frames[0][6:])["choices"][0]["delta"]["content"] == expected
        with pytest.raises(UpstreamError, match="完整有效"):
            chat("truncate")
        action(c, "disable")
        assert not adapter.model_routes(MODEL)
        c.upstream.release.set()
        assert pending.result(timeout=6)[-1] == "data: [DONE]\n\n"
    assert not ad.host.stats()["active"]
    assert all(not headers.get("cookie") for _, headers in c.upstream.requests)


def test_worker_failure_and_version_recovery(gateway):
    c = gateway
    connect(c)
    ad = adapter.get_adapter("messages-test")
    key = {"id": 999, "secret": {"api_key": API_KEY}}
    with ThreadPoolExecutor(max_workers=1) as executor:
        future = executor.submit(ad.stream_chat, key, MODEL,
                                 {"messages": [{"role": "user", "content": "wait"}]}, lambda _: None)
        assert c.upstream.started.wait(6)
        # Only kill the test worker spawned for this loopback fixture.
        process = ad.host.worker.process
        process.kill()
        process.wait(timeout=4)
        with pytest.raises(UpstreamError, match="插件进程已退出"):
            future.result(timeout=4)
        c.upstream.release.set()
    assert ad.host.stats()["active"] == 0
    message = c.post("/v1/messages", headers=c.api, json={**CHAT, "system": "Be concise",
                     "tools": [{"name": "lookup", "input_schema": {"type": "object"}}]})
    assert message.status_code == 200, message.text
    assert message.json()["content"][0]["type"] == "tool_use"
    assert message.json()["usage"] == USAGE
    assert c.upstream.requests[-1][0]["system"] == [{"type": "text", "text": "Be concise"}]
    assert ad.host.worker.process is not process
    plugin = provider_plugins.PROVIDERS[ad.provider_id]
    c.db.set_setting(plugin.setting, {"version": "0.9.0", "enabled": True})
    channels.reload(c.db)
    assert not adapter.model_routes(MODEL)
    assert c.post(PLUGIN, json={"action": "enable"}, headers=c.admin).status_code == 409
    assert not action(c, "upgrade")["enabled"]
    assert action(c, "enable")["enabled"]
    assert adapter.model_routes(MODEL) == ["messages-test"]
