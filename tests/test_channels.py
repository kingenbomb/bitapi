#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""数据渠道(管理台建的 OpenAI 兼容上游)的门禁。

  1. 校验:名字/模型不能撞现有渠道,地址与请求头的坏值进不了库
  2. 存库即注册:建完模型立刻在 /v1/models 与路由里;删了立刻消失,号池一起清
  3. 网关端到端:用户 sk- key 打 /v1/chat/completions,非流式与流式都保留 tool_calls,
     流式 usage 被采信(token_source=upstream),model 字段是对外名
  4. 导 key 与测试渠道端点;非管理员 403
上游用 class 级 mock 顶掉 OpenAICompatAdapter._post,不出网。
"""
import io
import json
import os
import tempfile
import unittest
from unittest import mock

_TMP = tempfile.mkdtemp()
os.environ.setdefault("BITAPI_DB", os.path.join(_TMP, "ch.db"))
os.environ.setdefault("BITAPI_JWT_SECRET", "test-secret")

import config  # noqa: E402
import server  # noqa: E402
import core.portal_state as portal_state  # noqa: E402
import routers.portal as portal_routes  # noqa: E402
from adapters.openai_compat import OpenAICompatAdapter, UpstreamError  # noqa: E402
from core import adapter as adapter_mod  # noqa: E402
from core import channels as channels_mod  # noqa: E402
from core import pool_state  # noqa: E402
from core.billing import Billing  # noqa: E402
from core.user_db import UserDB  # noqa: E402
from tests.registration_fixture import TestClient  # noqa: E402

STREAM_LINES = [
    'data: {"id":"c","model":"gpt-9-pro","choices":[{"index":0,"delta":{"role":"assistant","content":""}}]}',
    'data: {"id":"c","model":"gpt-9-pro","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"get_weather","arguments":""}}]}}]}',
    'data: {"id":"c","model":"gpt-9-pro","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\\"city\\":\\"SH\\"}"}}]}}]}',
    'data: {"id":"c","model":"gpt-9-pro","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}',
    'data: {"id":"c","model":"gpt-9-pro","choices":[],"usage":{"prompt_tokens":11,"completion_tokens":7,"total_tokens":18}}',
    "data: [DONE]",
]
NONSTREAM = {"id": "x", "model": "gpt-9-pro",
             "choices": [{"index": 0, "finish_reason": "tool_calls",
                          "message": {"role": "assistant", "content": None,
                                      "tool_calls": [{"id": "call_9", "type": "function",
                                                      "function": {"name": "get_weather",
                                                                   "arguments": "{}"}}]}}],
             "usage": {"prompt_tokens": 5, "completion_tokens": 3, "total_tokens": 8}}


class _Json:
    def __init__(self, payload):
        self.payload = payload

    def read(self):
        return json.dumps(self.payload).encode()

    def close(self):
        pass


class _Sse:
    def __init__(self, lines):
        self.buf = io.BytesIO("".join(l + "\n\n" for l in lines).encode())

    def read1(self, n):
        return self.buf.read(n)

    def close(self):
        pass


SENT = []


def fake_post(self, body, api_key, timeout):
    SENT.append({"url": self._url(), "key": api_key, "body": body,
                 "headers": self._headers(api_key)})
    if body.get("stream"):
        return _Sse(STREAM_LINES)
    return _Json(dict(NONSTREAM))


def _db():
    return portal_state.USER_DB


class ChannelsTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        config.JWT_SECRET = "test-secret"
        config.REQUIRE_INVITE = False
        db_path = os.path.join(_TMP, "ch-ep.db")
        config.DB_PATH = db_path
        fresh = UserDB(db_path)
        billing = Billing(fresh, pricing=portal_state.PRICING)
        for mod in (portal_state, server, portal_routes):
            mod.USER_DB = fresh
            mod.BILLING = billing
        portal_state.rebind(fresh)
        from core import pricing_catalog
        pricing_catalog._load_builtin()
        portal_state.ensure_default_group()
        cls.client = TestClient(server.app)
        r = cls.client.post("/api/register", json={"email": "root@gmail.com",
                                                   "password": "secret123"})
        assert r.status_code == 200, r.text
        cls.admin_h = {"Authorization": "Bearer " + r.json()["token"]}
        r = cls.client.post("/api/register", json={"email": "u@gmail.com",
                                                   "password": "secret123"})
        cls.user_h = {"Authorization": "Bearer " + r.json()["token"]}
        cls.uid = r.json()["user_id"]
        cls.sk = cls.client.post("/api/keys", json={"name": "t"}, headers=cls.user_h).json()["key"]
        cls._patch = mock.patch.object(OpenAICompatAdapter, "_post", fake_post)
        cls._patch.start()

    @classmethod
    def tearDownClass(cls):
        cls._patch.stop()

    def setUp(self):
        SENT.clear()
        # 每个用例从干净的数据渠道表开始
        for row in _db().list_channels():
            pool_state.DB.delete_channel(row["name"])
            _db().delete_channel_config(row["name"])
        channels_mod.reload(_db())
        _db().delete_setting("disabled_channels")
        portal_state.apply_channel_switches()

    def _create(self, **over):
        body = {"name": "acme", "base_url": "https://api.acme.test/v1",
                "models": ["acme-fast", "acme-pro"], "model_map": {"acme-pro": "gpt-9-pro"},
                "headers": {"X-Org": "team-a"}}
        body.update(over)
        for model in body["models"]:
            if model.startswith("acme-"):
                _db().upsert_pricing(model, billing_mode="free")
        portal_state.PRICING.invalidate()
        return self.client.post("/api/admin/channels", json=body, headers=self.admin_h)

    def _import(self, name="acme", keys=("sk-k1", "sk-k2")):
        return self.client.post(f"/api/admin/channels/{name}/keys", json={"keys": list(keys)},
                                headers=self.admin_h)

    # ---- 校验 ----

    def test_mixed_channel_images_are_listed_without_chat_or_automatic_image_probes(self):
        from core import model_status
        self.assertEqual(self._create(models=["acme-fast", "gpt-image-2.5-flare", "gpt-image-2.5-sunburst"], model_map={}).status_code, 200)
        ad = adapter_mod.get_adapter("acme")
        self.assertEqual(model_status.monitored_models(ad), ["acme-fast"])
        catalog = self.client.get("/api/models").json()["data"]
        self.assertFalse(next(row for row in catalog if row["model"] == "gpt-image-2.5-flare")["chat"])
        self.assertTrue(next(row for row in catalog if row["model"] == "acme-fast")["chat"])

    def test_image_api_uses_existing_key_pool_and_preserves_real_image_usage(self):
        from core import pricing_catalog
        previous_catalog = portal_state.PRICING.catalog
        self.addCleanup(setattr, portal_state.PRICING, "catalog", previous_catalog)
        portal_state.PRICING.catalog = pricing_catalog.Catalog()
        previous = pricing_catalog._BUILTIN_ROWS
        self.addCleanup(setattr, pricing_catalog, "_BUILTIN_ROWS", previous)
        self.addCleanup(portal_state.PRICING.invalidate)
        # TestClient is not a lifespan context; load the same price seed as startup.
        pricing_catalog._load_builtin()
        portal_state.PRICING.invalidate()
        self.assertEqual(self._create(models=["acme-fast", "gpt-image-2.5-flare"], model_map={}).status_code, 200)
        self._import()
        value = {"created": 1, "data": [{"b64_json": "fixture-pixels"}],
                 "usage": {"input_tokens": 300, "input_tokens_details": {"cached_tokens": 100}, "output_tokens": 4004, "total_tokens": 4304}}
        with mock.patch("core.account_runtime.urlopen", return_value=_Json(value)) as upstream, mock.patch.object(server.BILLING, "record_usage", wraps=server.BILLING.record_usage) as bill:
            response = self.client.post("/v1/images/generations", headers={"Authorization": "Bearer " + self.sk},
                json={"model": "gpt-image-2.5-flare", "prompt": "cat", "quality": "low", "n": 1, "response_format": "b64_json"})
        self.assertEqual(response.status_code, 200, response.text)
        self.assertEqual(response.json(), value)
        self.assertEqual(upstream.call_args.args[0].full_url, "https://api.acme.test/v1/images/generations")
        bill.assert_called_once()
        self.assertEqual(bill.call_args.args[2], "acme")
        self.assertEqual(bill.call_args.kwargs["upstream_usage"]["completion_tokens"], 4004)
        self.assertEqual(bill.call_args.kwargs["units"], 1)
        with _db()._conn() as conn:
            log = dict(conn.execute("SELECT * FROM usage_logs WHERE user_id=? AND model=? ORDER BY id DESC LIMIT 1",
                                    (self.uid, "gpt-image-2.5-flare")).fetchone())
        self.assertAlmostEqual(log["cost"], .121245)
        self.assertEqual(log["input_tokens"], 200)
        self.assertEqual(json.loads(log["pricing_snapshot"])["cache_read_tokens"], 100)
        self.assertEqual(json.loads(log["pricing_snapshot"])["output_price"], 30)
        self.assertIsNotNone(log["upstream_account_id"])

    def test_image_rejections_are_not_retried_or_billed_and_validate_before_submission(self):
        self.assertEqual(self._create(models=["gpt-image-2.5-sunburst"], model_map={}).status_code, 200)
        self._import()
        headers = {"Authorization": "Bearer " + self.sk}
        body = {"model": "gpt-image-2.5-sunburst", "prompt": "cat"}
        with mock.patch("core.account_runtime.urlopen") as upstream, mock.patch.object(server.BILLING, "record_usage") as bill:
            self.assertEqual(self.client.post("/v1/images/generations", headers=headers, json={**body, "prompt": ""}).status_code, 400)
            self.assertEqual(self.client.post("/v1/images/generations", headers=headers, json={**body, "stream": True}).status_code, 400)
            upstream.assert_not_called()
            upstream.side_effect = TimeoutError("fixture upstream timeout")
            failed = self.client.post("/v1/images/generations", headers=headers, json=body)
            self.assertEqual(failed.status_code, 502)
            self.assertEqual(upstream.call_count, 1)
            bill.assert_not_called()

    def test_media_session_and_api_share_metering_and_never_replay(self):
        from core import model_status
        for kind, path in [("image", "images/generations"), ("video", "videos/generations"), ("speech", "audio/speech")]:
            with self.subTest(kind=kind):
                model = "acme-" + kind
                response = self._create(name="media-"+kind, type=kind, models=[model], model_map={},
                                        video_specs=["1280x720@5"] if kind == "video" else [])
                self.assertEqual(response.status_code, 200, response.text)
                self._import(name="media-"+kind)
                ad = adapter_mod.get_adapter("media-"+kind)
                self.assertEqual(model_status.monitored_models(ad), [])
                self.assertFalse(ad.supports_chat(model))
                self.assertIn(model, self.client.get("/api/media/models", headers=self.user_h).text)
                payload = {"kind": kind, "model": model, "prompt": "test"}
                if kind == "image":
                    payload.update(size="2048x3072", output_format="webp")
                if kind == "video":
                    bad = self.client.post("/api/playground/media", headers=self.user_h,
                                           json=dict(payload, video_spec="1280x720@6"))
                    self.assertEqual(bad.status_code, 400)
                    payload["video_spec"] = "1280x720@5"
                upstream = _Json({"data": [{"url": "https://assets.test/sample"}]})
                upstream.headers = {"Content-Type": "audio/mpeg" if kind == "speech" else "application/json"}
                with mock.patch("core.account_runtime.urlopen", return_value=upstream) as send:
                    result = self.client.post("/api/playground/media", json=payload, headers=self.user_h)
                    self.assertEqual(result.status_code, 200, result.text)
                    self.assertTrue(send.call_args.args[0].full_url.endswith("/"+path))
                    if kind == "image":
                        forwarded = json.loads(send.call_args.args[0].data)
                        self.assertEqual((forwarded["size"], forwarded["output_format"]), ("2048x3072", "webp"))
                        self.assertNotIn("quality", forwarded)
                    if kind == "video":
                        self.assertEqual(json.loads(send.call_args.args[0].data)["seconds"], 5)
                    rejected = self.client.post("/v1/chat/completions", headers={"Authorization":"Bearer "+self.sk},
                        json={"model":model, "messages":[{"role":"user","content":"hi"}],"stream":True})
                    self.assertEqual(rejected.status_code, 400)
                    rid = result.json()["request_id"]
                    self.assertTrue(rid)
                    trace = self.client.get("/api/ops/traces?request_id="+rid, headers=self.admin_h).json()
                    self.assertEqual(trace["total"], 1)
                    self.assertEqual(trace["items"][0]["attempts"][0]["channel"], ad.name)
                    self.assertNotIn("attempts", self.client.get("/api/usage?request_id="+rid, headers=self.user_h).text)
                    send.side_effect = TimeoutError()
                    result = self.client.post("/v1/"+path, headers={"Authorization": "Bearer "+self.sk},
                                              json={"model": model, "prompt": "test", "input": "test"})
                    self.assertEqual(result.status_code, 502)
                    self.assertEqual(send.call_count, 2)

    def test_validation_rejects_bad_input(self):
        cases = [
            ({"name": "Bad Name"}, "渠道名"),
            ({"name": "gpt"}, "代码里定义"),
            # 模型名撞渠道名不行(渠道名本身可作 model 路由);与别的渠道同模型是允许的
            ({"models": ["acme-x", "gpt"]}, "与渠道名冲突"),
            ({"base_url": "api.acme.test/v1"}, "base_url"),
            ({"base_url": "https://api.acme.test/v1?x=1"}, "base_url"),
            ({"headers": {"Authorization": "Bearer leak"}}, "Authorization"),
            ({"model_map": {"ghost": "x"}}, "不在模型清单"),
            ({"models": []}, "至少填一个"),
            ({"timeout": 99999}, "超时"),
            ({"type": "gemini"}, "类型"),
        ]
        for over, needle in cases:
            with self.subTest(over=over):
                r = self._create(**over)
                self.assertEqual(r.status_code, 400, r.text)
                self.assertIn(needle, r.json()["detail"])
        self.assertIsNone(adapter_mod.get_adapter("acme"))

    def test_text_forms_accepted(self):
        """管理台文本框里的多行模型清单与 a=b 映射也能进。"""
        r = self._create(models="acme-fast\nacme-pro, acme-mini", model_map="acme-pro=gpt-9-pro")
        self.assertEqual(r.status_code, 200, r.text)
        ad = adapter_mod.get_adapter("acme")
        self.assertEqual(ad.models, ["acme-fast", "acme-pro", "acme-mini"])
        self.assertEqual(ad.model_map, {"acme-pro": "gpt-9-pro"})

    def test_duplicate_name_rejected(self):
        self.assertEqual(self._create().status_code, 200)
        r = self._create()
        self.assertEqual(r.status_code, 400)
        self.assertIn("已存在", r.json()["detail"])

    def test_publication_channel_override_and_gateway_visibility(self):
        model = "acme-catalog/v1+test"
        for name in ["east", "west"]:
            self.assertEqual(self._create(name=name, models=[model, "acme-neighbor"], model_map={}).status_code, 200)
        info = {"model": model, "title": "Catalog test", "provider": "Lab", "featured": True,
                "published": True, "disabled_channels": ["east"], "revision": 0}
        url = "/api/admin/models"
        self.assertEqual(self.client.get(url, headers=self.user_h).status_code, 403)
        self.assertEqual(self.client.put(url, headers=self.user_h, json=info).status_code, 403)
        self.assertEqual(self.client.get("/api/admin/catalog/history?kind=model", headers=self.user_h).status_code, 403)
        result = self.client.put(url, headers=self.admin_h, json=info)
        self.assertEqual(result.status_code, 200, result.text)
        self.assertEqual(self.client.put(url, headers=self.admin_h, json=info).status_code, 409)
        self.assertEqual(adapter_mod.model_routes(model), ["west"])
        self.assertEqual(set(adapter_mod.model_routes("acme-neighbor")), {"east", "west"})
        channels = self.client.get("/api/admin/channels", headers=self.admin_h).json()["channels"]
        self.assertIn(model, next(c for c in channels if c["name"] == "west")["last_route"])
        public = next(r for r in self.client.get("/api/models").json()["data"] if r["model"] == model)
        self.assertEqual(public["title"], "Catalog test")
        self.assertFalse({"disabled_channels", "channels", "routes", "revision"} & public.keys())
        switch = "/api/admin/channels/west/switch"
        for disabled in (True, False):
            response = self.client.patch(switch, headers=self.admin_h, json={"disabled": disabled})
            self.assertEqual(response.status_code, 200, response.text)
            self.assertEqual(adapter_mod.model_routes(model), [] if disabled else ["west"])
        info.update(published=False, revision=result.json()["revision"], replacement=model)
        self.assertEqual(self.client.put(url, headers=self.admin_h, json=info).status_code, 400)
        info["replacement"] = "acme-neighbor"
        self.assertEqual(self.client.put(url, headers=self.admin_h, json=info).status_code, 200)
        portal_state.rebind(_db())
        self.assertNotIn(model, adapter_mod.model_to_channel())
        public = self.client.get("/api/models", headers=self.user_h, params={"previous_model": model})
        self.assertEqual(public.json()["replacement"], "acme-neighbor")
        self.assertNotIn(model, self.client.get("/api/keys", headers=self.user_h).json()["available_models"])
        self.assertNotIn(model, [r["model"] for r in self.client.get("/api/models").json()["data"]])
        h = {"Authorization": "Bearer " + self.sk}
        self.assertNotIn(model, [r["id"] for r in self.client.get("/v1/models", headers=h).json()["data"]])
        for path, headers in [("/v1/chat/completions", h), ("/api/playground/chat", self.user_h)]:
            res = self.client.post(path, headers=headers, json={"model": model, "messages": [{"role": "user", "content": "hi"}]})
            self.assertEqual(res.status_code, 404, res.text)
        self.assertFalse(SENT)
        res = self.client.get("/api/admin/catalog/history", params={"kind": "model", "target": model}, headers=self.admin_h)
        self.assertEqual(len(res.json()["changes"]), 2)

    def test_price_preview_matches_group_override_and_deletion(self):
        model = "acme-trial/v1+plus"
        self.assertEqual(self._create(models=[model], model_map={}).status_code, 200)
        group = _db().effective_group(_db().get_user(self.uid))
        original = group["rate_multiplier"]
        self.addCleanup(_db().update_group, group["id"], rate_multiplier=original)
        _db().update_group(group["id"], rate_multiplier=2)
        rule = {"model_pattern": "acme-trial/*", "group_id": group["id"], "input_price": 1,
                "output_price": 4, "cache_read_price": .5, "long_threshold": 1000, "long_input_price": 3}
        sample = {"in_tok": 900, "out_tok": 100, "cache_read": 101}
        url = "/api/admin/pricing"
        result = self.client.post(url + "/preview", headers=self.admin_h, json={"rule": rule, **sample})
        self.assertEqual(result.status_code, 200, result.text)
        preview = result.json()
        impact = next(r for r in preview["impacts"] if r["model"] == model)
        self.assertEqual(impact["before"]["mode"], "free")
        self.assertEqual(impact["after"]["tier"], "long")
        self.assertAlmostEqual(impact["after"]["amount"], (2700 + 400 + 50.5) * 2 / 1e6)
        self.assertEqual(portal_state.PRICING.resolve(model, group["id"])["billing_mode"], "free")
        version = {"version": preview["version"]}
        post = self.client.post(url, params=version, json=rule, headers=self.admin_h)
        self.assertEqual(post.status_code, 200, post.text)
        self.assertEqual(self.client.post(url, params=version, json=rule, headers=self.admin_h).status_code, 409)
        estimate = self.client.post("/api/models/estimate", headers=self.user_h, json={"models": [model], **sample})
        self.assertEqual(estimate.status_code, 200, estimate.text)
        item = estimate.json()["results"][0]
        self.assertEqual(item["amount"], impact["after"]["amount"])
        self.assertEqual(item["debit"], 0)
        self.assertFalse(SENT)
        preview = self.client.post(url + "/preview", headers=self.admin_h,
                                   json={"rule": rule, "removing": True}).json()
        self.assertEqual(preview["impacts"][0]["after"]["mode"], "free")
        self.assertEqual(self.client.delete(url + "/" + str(post.json()["id"]), headers=self.admin_h,
                                           params={"version": preview["version"]}).status_code, 200)
        self.assertEqual(portal_state.PRICING.resolve(model, group["id"])["billing_mode"], "free")
        changes = self.client.get("/api/admin/catalog/history", headers=self.admin_h,
                                  params={"kind": "price", "target": rule["model_pattern"]}).json()["changes"]
        self.assertIsNone(changes[0]["after"])
        self.assertEqual(changes[0]["before"]["long_input_price"], 3)

    def test_draft_missing_price_and_invalid_import(self):
        model = "catalog-draft"
        self.assertEqual(self.client.put("/api/admin/models", headers=self.admin_h, json={
            "model": model, "published": True, "revision": 0}).status_code, 200)
        def state():
            rows = self.client.get("/api/admin/models", headers=self.admin_h).json()["models"]
            return next(r["state"] for r in rows if r["model"] == model)
        self.assertEqual(state(), "unbound")
        self.assertEqual(self._create(models=[model], model_map={}).status_code, 200)
        self.assertEqual(state(), "unpriced")
        self.assertEqual(self.client.post("/api/models/estimate", json={"models": [model]}).status_code, 404)
        bad = [{"model_pattern": model, "input_price": -1}, {"model_pattern": "abc*test"},
               {"model_pattern": model, "billing_mode": "unknown"}, {"model_pattern": model, "group_id": 9999999}]
        for item in bad:
            self.assertIn(self.client.post("/api/admin/pricing", headers=self.admin_h, json=item).status_code, (400, 422))
        result = self.client.post("/api/admin/pricing/import", headers=self.admin_h,
            json={"pricing": bad + [{"model_pattern": model, "billing_mode": "per_request", "per_request_price": .2}]})
        self.assertEqual(result.json()["imported"], 1)
        self.assertEqual(len(result.json()["skipped"]), len(bad))
        self.assertEqual(state(), "listed")
        self.assertAlmostEqual(self.client.post("/api/models/estimate",
            json={"models": [model], "units": 3}).json()["results"][0]["amount"], .6)

    def test_import_rolls_back_prices_and_history_on_unexpected_failure(self):
        from core import model_catalog
        db = _db()
        pricing = portal_state.PRICING
        rows = [{"model_pattern": name, "input_price": 1} for name in ("batch-a", "batch-b")]
        base = db.list_pricing()
        log = model_catalog._log

        def fail_second(c, kind, target, *args):
            if target == "batch-b":
                raise RuntimeError("audit unavailable")
            return log(c, kind, target, *args)

        with mock.patch.object(model_catalog, "_log", side_effect=fail_second), \
             mock.patch.object(pricing, "invalidate") as invalidate:
            with self.assertRaisesRegex(RuntimeError, "audit unavailable"):
                self.client.post("/api/admin/pricing/import", headers=self.admin_h, json={"pricing": rows})
            invalidate.assert_not_called()
        self.assertEqual(db.list_pricing(), base)
        self.assertEqual(model_catalog.history(db, "price", "batch-a", None, 10), [])

    def test_import_merges_in_order_and_skips_invalid_rows(self):
        rows = [{"model_pattern": "batch-merge", "input_price": 2},
                {"model_pattern": "Batch-Merge", "input_price": 8},
                {"model_pattern": "batch-merge", "input_price": -1},
                {"model_pattern": "batch-merge", "output_price": 3}]
        result = self.client.post("/api/admin/pricing/import", headers=self.admin_h, json={"pricing": rows}).json()
        self.assertEqual(result["imported"], 2)
        self.assertEqual([s["row"] for s in result["skipped"]], [2, 3])
        price = portal_state.PRICING.resolve("batch-merge")
        self.assertEqual((price["input_price"], price["output_price"]), (2, 3))

    def test_inflight_usage_keeps_accepted_price(self):
        model = "acme-inflight"
        self.assertEqual(self._create(models=[model], model_map={}).status_code, 200)
        self._import()
        url = "/api/admin/pricing"
        rule = {"model_pattern": model, "billing_mode": "per_request", "per_request_price": .1}
        self.assertEqual(self.client.post(url, json=rule, headers=self.admin_h).status_code, 200)
        def reprice(ad, body, api_key, timeout):
            _db().upsert_pricing(model, per_request_price=.5)
            portal_state.PRICING.invalidate()
            return fake_post(ad, body, api_key, timeout)
        with mock.patch.object(OpenAICompatAdapter, "_post", reprice):
            for cost in (.1, .5):
                response = self.client.post("/v1/chat/completions", headers={"Authorization": "Bearer " + self.sk},
                    json={"model": model, "messages": [{"role": "user", "content": "hi"}]})
                self.assertEqual(response.status_code, 200, response.text)
                with _db()._conn() as c:
                    row = c.execute("SELECT cost FROM usage_logs WHERE model=? ORDER BY id DESC LIMIT 1", (model,)).fetchone()
                self.assertAlmostEqual(row["cost"], cost)

    # ---- 存库即注册 ----

    def test_create_registers_and_models_appear(self):
        r = self._create()
        self.assertEqual(r.status_code, 200, r.text)
        ad = adapter_mod.get_adapter("acme")
        self.assertIsInstance(ad, OpenAICompatAdapter)
        self.assertEqual(ad.source, "data")
        self.assertTrue(channels_mod.is_data_channel("acme"))
        models = self.client.get("/v1/models", headers={"Authorization": "Bearer " + self.sk}).json()
        ids = {m["id"]: m["owned_by"] for m in models["data"]}
        # 数据渠道的模型也要出现在清单里;owned_by 对外是中性品牌名(渠道不外泄)
        self.assertIn("acme-pro", ids)
        self.assertEqual(ids.get("acme-pro"), "baipiao")
        listed = {c["name"]: c for c in self.client.get("/api/admin/channels",
                                                          headers=self.admin_h).json()["channels"]}
        self.assertEqual(listed["acme"]["source"], "data")
        self.assertEqual(listed["acme"]["config"]["model_map"], {"acme-pro": "gpt-9-pro"})
        self.assertEqual(listed["acme"]["pool"]["total"], 0)
        self.assertEqual(listed["gpt"]["source"], "code")
        self.assertTrue(listed["gpt"]["streaming"])

    def test_update_reloads_registry(self):
        self._create()
        r = self.client.patch("/api/admin/channels/acme", json={
            "base_url": "https://api2.acme.test/v1", "models": ["acme-pro"],
            "model_map": {"acme-pro": "gpt-10"}}, headers=self.admin_h)
        self.assertEqual(r.status_code, 200, r.text)
        ad = adapter_mod.get_adapter("acme")
        self.assertEqual(ad.api_base, "https://api2.acme.test/v1")
        self.assertEqual(ad.models, ["acme-pro"])
        self.assertEqual(ad.upstream_model("acme-pro"), "gpt-10")
        self.assertNotIn("acme-fast", adapter_mod.model_to_channel())

    def test_delete_removes_adapter_and_pool(self):
        self._create()
        self.assertEqual(self._import().json()["imported"], 2)
        r = self.client.delete("/api/admin/channels/acme", headers=self.admin_h)
        self.assertEqual(r.status_code, 200, r.text)
        self.assertEqual(r.json()["accounts_deleted"], 2)
        self.assertIsNone(adapter_mod.get_adapter("acme"))
        self.assertEqual(pool_state.DB.count_accounts(channel="acme"), 0)
        self.assertNotIn("acme-pro", adapter_mod.model_to_channel())

    def test_code_channels_are_read_only_here(self):
        self.assertEqual(self.client.delete("/api/admin/channels/gpt", headers=self.admin_h).status_code, 404)
        r = self.client.patch("/api/admin/channels/gpt", json={"base_url": "https://x.test"},
                              headers=self.admin_h)
        self.assertEqual(r.status_code, 404)

    def test_non_admin_forbidden(self):
        for method, path in (("post", "/api/admin/channels"), ("get", "/api/admin/channels"),
                             ("post", "/api/admin/channels/gpt/keys"),
                             ("post", "/api/admin/channels/gpt/test")):
            r = getattr(self.client, method)(path, json={"base_url": "https://x.test", "keys": ["k"]},
                                             headers=self.user_h) if method == "post" \
                else self.client.get(path, headers=self.user_h)
            self.assertEqual(r.status_code, 403, path)

    # ---- 导 key / 测试 ----

    def test_import_keys_dedups_and_reports_pool(self):
        self._create()
        r = self._import(keys=("sk-k1", "sk-k2", "sk-k1"))
        self.assertEqual(r.status_code, 200, r.text)
        self.assertEqual((r.json()["imported"], r.json()["skipped"]), (2, 1))
        self.assertEqual(r.json()["pool"]["active"], 2)
        r = self.client.post("/api/admin/channels/acme/keys", json={"key": "sk-k3\nsk-k4,sk-k2"},
                             headers=self.admin_h)
        self.assertEqual((r.json()["imported"], r.json()["skipped"]), (2, 1))
        accts = pool_state.DB.list_accounts(channel="acme")
        self.assertEqual(len(accts), 4)
        self.assertTrue(all(a["identity"].startswith("acme-") for a in accts))
        self.assertTrue(all(a["secret"]["api_key"].startswith("sk-k") for a in accts))
        self.assertEqual(self._import(name="ghost").status_code, 404)

    def test_probe_reports_success_and_upstream_error(self):
        self._create()
        self.assertEqual(self.client.post("/api/admin/channels/acme/test", json={},
                                          headers=self.admin_h).status_code, 503)   # 没 key
        self._import(keys=("sk-k1",))
        r = self.client.post("/api/admin/channels/acme/test", json={"model": "acme-pro"},
                             headers=self.admin_h)
        self.assertEqual(r.status_code, 200, r.text)
        body = r.json()
        self.assertTrue(body["ok"])
        self.assertEqual(body["usage"]["total_tokens"], 8)
        self.assertEqual(SENT[-1]["body"]["model"], "gpt-9-pro")
        self.assertEqual(SENT[-1]["headers"]["X-Org"], "team-a")
        self.assertEqual(SENT[-1]["key"], "sk-k1")
        # 上游 401:回 ok=False 带原话,并且这把 key 按终态退场
        with mock.patch.object(OpenAICompatAdapter, "_post",
                               side_effect=UpstreamError(401, '{"error":"invalid api key"}')):
            r = self.client.post("/api/admin/channels/acme/test", json={}, headers=self.admin_h)
        self.assertEqual(r.status_code, 200)
        self.assertFalse(r.json()["ok"])
        self.assertIn("invalid api key", r.json()["error"])
        self.assertEqual(pool_state.DB.list_accounts(channel="acme")[0]["status"], "cooldown")
        self.assertEqual(self.client.post("/api/admin/channels/acme/test", json={"model": "nope"},
                                          headers=self.admin_h).status_code, 400)

    # ---- 网关端到端 ----

    def test_gateway_nonstream_keeps_tool_calls_and_records_upstream_usage(self):
        self._create()
        self._import()
        r = self.client.post("/v1/chat/completions", headers={"Authorization": "Bearer " + self.sk},
                             json={"model": "acme-pro", "messages": [{"role": "user", "content": "weather"}],
                                   "tools": [{"type": "function", "function": {"name": "get_weather"}}]})
        self.assertEqual(r.status_code, 200, r.text)
        body = r.json()
        self.assertEqual(body["model"], "acme-pro")
        self.assertEqual(body["choices"][0]["message"]["tool_calls"][0]["function"]["name"], "get_weather")
        self.assertEqual(SENT[-1]["body"]["model"], "gpt-9-pro")
        self.assertEqual(SENT[-1]["url"], "https://api.acme.test/v1/chat/completions")
        log = _db().recent_usage(self.uid, limit=1)[0]
        self.assertEqual((log["channel"], log["model"]), ("acme", "acme-pro"))
        self.assertEqual((log["input_tokens"], log["output_tokens"]), (5, 3))
        self.assertEqual(log["token_source"], "upstream")

    def test_gateway_stream_passes_tool_calls_and_bills_upstream_usage(self):
        self._create()
        self._import()
        r = self.client.post("/v1/chat/completions", headers={"Authorization": "Bearer " + self.sk},
                             json={"model": "acme-pro", "stream": True,
                                   "messages": [{"role": "user", "content": "weather"}],
                                   "tools": [{"type": "function", "function": {"name": "get_weather"}}]})
        self.assertEqual(r.status_code, 200, r.text)
        frames = [json.loads(ln[6:]) for ln in r.text.split("\n")
                  if ln.startswith("data: ") and ln != "data: [DONE]"]
        self.assertTrue(r.text.rstrip().endswith("data: [DONE]"))
        self.assertTrue(all(f["model"] == "acme-pro" for f in frames))
        calls = [c for f in frames for ch in f.get("choices", [])
                 for c in (ch.get("delta") or {}).get("tool_calls", [])]
        self.assertEqual(calls[0]["function"]["name"], "get_weather")
        self.assertEqual(calls[1]["function"]["arguments"], '{"city":"SH"}')
        self.assertEqual([f for f in frames if f.get("usage")][0]["usage"]["total_tokens"], 18)
        self.assertTrue(SENT[-1]["body"]["stream_options"]["include_usage"])
        log = _db().recent_usage(self.uid, limit=1)[0]
        self.assertEqual((log["input_tokens"], log["output_tokens"]), (11, 7))
        self.assertEqual(log["token_source"], "upstream")
        self.assertEqual(log["pricing_snapshot"]["end_reason"], "done")
        self.assertEqual(log["stream"], 1)

    def test_disabled_channel_hides_models_and_routes(self):
        self._create()
        self._import()
        r = self.client.patch("/api/admin/settings", json={"disabled_channels": ["acme"]},
                              headers=self.admin_h)
        self.assertEqual(r.status_code, 200, r.text)
        ids = {m["id"] for m in self.client.get("/v1/models", headers={
            "Authorization": "Bearer " + self.sk}).json()["data"]}
        self.assertNotIn("acme-pro", ids)
        r = self.client.post("/v1/chat/completions", headers={"Authorization": "Bearer " + self.sk},
                             json={"model": "acme-pro", "messages": [{"role": "user", "content": "x"}]})
        self.assertEqual(r.status_code, 404)

    def test_gateway_503_without_keys(self):
        self._create()
        r = self.client.post("/v1/chat/completions", headers={"Authorization": "Bearer " + self.sk},
                             json={"model": "acme-fast", "messages": [{"role": "user", "content": "x"}]})
        self.assertEqual(r.status_code, 503)


if __name__ == "__main__":
    unittest.main()
