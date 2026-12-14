"""临时库中的管理员配置、团队与价格快照契约。"""
from unittest.mock import patch
import time

import pytest

from core import wallet
from core.pricing import Pricing
from tests.test_wallet import env, quoted, summary  # noqa: F401


def test_dimensions_freeze_and_admin_usage(env):
    tier = dict(minimum=2, maximum=3, input_price=2, output_price=4)
    rules = dict(tiers=[tier], effort={"high": 3},
                 windows=[dict(start="23:00", end="07:00", multiplier=2)])
    price = dict(model_pattern="sample", billing_mode="token", input_price=1,
                 output_price=1, price_rules=rules)
    admin = "/api/admin/pricing"
    assert env.client.post(admin, headers=env.admin, json=price).status_code == 200
    stored = env.db.list_pricing()[0]
    assert stored["price_rules"]["tiers"] == [tier]
    for n, clock, amount in [(1,"00:00",6), (2,"23:00",24), (3,"07:00",18), (4,"07:30",12)]:
        assert Pricing.compute(stored, in_tok=n, effort="high", clock=clock)[1] == pytest.approx(amount/1e6)
    for invalid in (dict(tiers=[tier,dict(tier,minimum=3)]),dict(windows=rules["windows"]*2)):
        assert env.client.post(admin, headers=env.admin, json=dict(price,price_rules=invalid)).status_code == 422
    user, group = quoted(env, **price)
    user["_entry_path"] = "/v1/chat/completions"
    body = {"input":[13,94],"max_output_tokens":100,"reasoning":{"effort":"high"}}
    with patch("core.price_rules.time.strftime",return_value="23:30"):
        wallet.reserve(env.db,user,group,"sample-1",body)
    assert summary(env)["reserved"] == pytest.approx(404*6/1e6)
    assert env.client.post(admin, headers=env.admin, json=dict(price,price_rules={})).status_code == 200
    env.billing.record_usage(user,group,"stub","sample",request_id="sample-1",
        upstream_usage={"prompt_tokens":3,"completion_tokens":2})
    query = dict(keyword="user@",effort="high",min_tokens=5,group_id=env.gid,mode="token",policy="balance")
    url = "/api/admin/usage"
    reports = env.client.get(url,params=query,headers=env.admin).json()
    assert reports["total"] == 1 and reports["totals"]["actual_cost"] == pytest.approx(14*6/1e6)
    assert reports["logs"][0]["pricing_snapshot"]["time_multiplier"] == 2
    assert "sample-1" in env.client.get(url+"/export.csv",params=query,headers=env.admin).text
    query["max_tokens"] = 4
    assert "sample-1" not in env.client.get(url+"/export.csv",params=query,headers=env.admin).text
    assert env.client.get(url+"/metrics",headers=env.admin).json()["rpm"] == pytest.approx(.2)
    users = env.client.get("/api/admin/users?include_activity=true&include_context=true&scope=used",
                           headers=env.admin).json()
    assert users["overview"]["total"] == 2 and users["total"] == users["overview"]["used"] == 1


def test_user_directory_last_success_ignores_later_failure_and_date_filter(env):
    now = int(time.time())
    previous = now - 8 * 86400
    for when, reason in [(previous, "done"), (now, "failed")]:
        with patch("core.user_db.time.time", return_value=when):
            env.db.add_usage(env.uid, channel="stub", model="sample", pricing_snapshot={"end_reason": reason})
    result = env.client.get("/api/admin/users", headers=env.admin, params={
        "user_id": env.uid, "include_activity": True, "days": 7,
    }).json()
    activity = result["users"][0]["activity"]
    assert activity["requests"] == 1 and activity["succeeded"] == 0
    assert activity["last_call"] == now and activity["last_success"] == previous


def test_image_by_short_edge(env):
    rates = dict(billing_mode="per_request", per_request_price=1, price_rules={"image":{"1K":2,"2K":3,"4K":4}})
    for size, amount in (("1024x1536",4),("3072x2048",6),("4096x4096",8),("auto",2)):
        assert Pricing.compute(rates, units=2, size=size)[1] == amount
    user, group = quoted(env, **rates)
    user["_entry_path"]="/v1/images/generations"
    wallet.reserve(env.db,user,group,"image",{"size":"2048x3072"},2)
    assert summary(env)["reserved"] == 6
    env.billing.record_usage(user,group,"stub","sample",request_id="image",units=1)
    assert env.db.get_user(env.uid)["balance"] == 97


def test_endpoints_audit_and_team_keys(env):
    url = "/api/admin/settings/endpoints"
    def save(*urls):
        return env.client.put(url,headers=env.admin,json={"api_endpoints":[
            {"name":str(i), "url":v} for i,v in enumerate(urls)]})
    assert save("https://example.com/","https://other.test/gw").is_success
    assert save("https://user:pass@example.com").status_code == 400
    assert save("https://example.com/","https://EXAMPLE.com").status_code == 400
    assert len(env.client.get("/api/site").json()["api_endpoints"]) == 2
    result = env.client.get("/api/ops/audit?email=admin&event=endpoints&auth_type=bearer",headers=env.admin).json()
    assert result["success"]==1 and result["failed"]==2 and "pass" not in str(result)
    assert result["items"][0]["duration_ms"]>=0 and result["items"][0]["request_id"]
    tid = env.client.post("/api/teams", headers=env.headers,json={"name":"Design"}).json()["id"]
    path = f"/api/teams/{tid}/keys"
    keys = env.client.post(path, headers=env.headers,
        json=dict(name="Team", count=2,quota=15,allowed_ips=["127.0.0.1"])).json()["keys"]
    rows = env.client.get("/api/keys",headers=env.headers).json()["keys"]
    assert len([r for r in rows if r.get("team_id")==tid and r["quota"]==15])==len(keys)==2
    assert env.client.post(path,headers=env.admin,json={"name":"Outside"}).status_code==403
    assert env.client.get(f"/api/keys?team_id={tid}",headers=env.admin).status_code==403
    scoped = env.client.get(f"/api/keys?team_id={tid}",headers=env.headers).json()
    assert scoped["stats"]["total"]==len(scoped["keys"])==2 and scoped["team_scopes"][str(tid)]["name"]=="audit"


def test_pool_uses_runtime_configuration_and_hides_auth(env):
    path = "/api/admin/proxy-pool"
    req = dict(urls=["http://name:password@a.test:8080","b.test:8081"], name="Demo")
    assert env.client.post(path,headers=env.headers,json=req).status_code==403
    ids=env.client.post(path,headers=env.admin,json=req).json()["ids"]
    assert len(ids)==2
    assert env.client.post(path,headers=env.admin,json=dict(urls=["extra.test:80",req["urls"][0]])).status_code==409
    with patch("core.account_management.test_proxy",return_value=dict(ok=True,latency_ms=20)):
        assert env.client.post(path+f"/{ids[0]}/check",headers=env.admin).is_success
    rows=env.client.get(path,headers=env.admin).json()["items"]
    assert len(rows)==2 and "password" not in str(rows) and rows[-1]["latency_ms"]==20
    assert env.client.post(path,headers=env.admin,json=dict(id=ids[0],expires_at=int(time.time())-1)).is_success
    assert not env.pool.get_pool_proxy(ids[0])["enabled"]
    assert env.client.post(path+"/batch",headers=env.admin,json=dict(ids=ids,action="disable")).is_success
    assert not env.pool.get_pool_proxy(ids[1])["enabled"]


def test_plaza_prices_hidden_for_variants_and_estimates(env, monkeypatch):
    from core import adapter

    names = ["gpt-5.6-luna"]
    monkeypatch.setattr(adapter, "listed_models", lambda ad, gid, **kw: names)
    env.db.upsert_pricing(names[0], billing_mode="token", input_price=.2, output_price=1.2,
                          cache_read_price=.02, cache_write_price=.25, long_threshold=272000,
                          long_input_price=.4, long_output_price=1.8, long_cache_read_price=.04,
                          long_cache_write_price=.5)
    path = "/api/models"
    visible = env.client.get(path).json()
    assert visible["price_access"]=="visible" and visible["data"][0]["long_cache_write_price"]==.5

    def configure(**flags):
        current = env.client.get("/api/admin/site",headers=env.admin).json()["current"]
        current["features"].update(flags)
        assert env.client.put("/api/admin/site",headers=env.admin,json=current).is_success

    configure(prices_login=True)
    guest = env.client.get(path).json()
    assert guest["price_access"]=="login" and "input_price" not in str(guest)
    assert env.client.get("/pricing-seed.json").status_code==403
    assert env.client.post(path+"/estimate",json={"models":names}).status_code==403
    assert env.client.get(path,headers=env.headers).json()["data"][0]["cache_read_price"]==.02
    configure(model_prices=False)
    assert env.client.get("/pricing-seed.json",headers=env.admin).is_success
    for h in (env.headers,env.admin):
        data=env.client.get(path,headers=h).json()
        assert data["price_access"]=="hidden" and "price_rules" not in str(data)
        assert env.client.post(path+"/estimate",headers=h,json={"models":names}).status_code==403
    configure(model_prices=True,prices_login=False)
    assert env.client.get(path).json()["data"][0]["input_price"]==.2


def test_monitor_scope_prompt_and_public_calendar(env, monkeypatch):
    import asyncio

    from core import adapter, model_status
    from tests.test_model_status import ChatAdapter, FakePool, FakePoolDb

    first, second = ChatAdapter(), ChatAdapter()
    first.name, second.name = "west", "east"
    adapters = {ad.name: ad for ad in (first, second)}
    monkeypatch.setattr(adapter, "enabled_adapters", lambda: adapters)
    for name in first.models:
        env.db.upsert_pricing(name, billing_mode="free")
    path = "/api/admin/model-status/settings"
    assert env.client.get(path, headers=env.headers).status_code == 403
    settings = env.client.get(path, headers=env.admin).json()["settings"]
    settings.update(models=["m1"], prompt="Only say OK", max_tokens=12, interval=600, days=30)
    for bad in ({"prompt": " "}, {"interval": 10}, {"models": []}, {"models": ["not-listed"]}):
        assert env.client.put(path, headers=env.admin, json={**settings, **bad}).status_code in (400, 422)
    assert env.client.put(path, headers=env.admin, json=settings).is_success
    assert env.client.get(path, headers=env.admin).json()["settings"] == settings
    clock = int(time.time()) // 60 * 60
    monkeypatch.setattr(model_status.time, "time", lambda: clock + 10)
    with patch.object(first, "stream_chat", wraps=first.stream_chat) as chat:
        tally = asyncio.run(model_status.check_all(env.db, FakePool(), FakePoolDb(), adapters, log=lambda _: None))
        assert tally["ok"] == 2 and chat.call_count == 1
        assert chat.call_args.args[1] == "m1"
        body = chat.call_args.args[2]
        assert body["messages"][0]["content"] == settings["prompt"] and body["max_tokens"] == 12
    env.db.add_model_status("east", "m1", 0, checked_at=clock-3600)
    env.db.add_model_status("west", "m1", 1, checked_at=clock-3600)
    env.db.add_model_status("west", "m1", 0, checked_at=clock-7200, error="private upstream error")
    plaza = env.client.get("/api/models").json()
    rows = {row["model"]: row for row in plaza["data"]}
    first_status = rows["m1"]["status"]
    assert first_status["days"] == 30 and first_status["availability"] == 66.67
    assert "private upstream error" not in str(plaza)
    assert "Only say OK" not in str(plaza) and rows["m2"]["status"] is None
    env.db.add_model_status("west", "m1", 1, checked_at=clock-10800)
    assert env.client.get("/api/models").json()["data"][0]["status"]["availability"] == 75
    settings.update(enabled=False, public=False)
    assert env.client.put(path, headers=env.admin, json=settings).is_success
    assert env.client.post("/api/admin/model-status/run", headers=env.admin).status_code == 403
    assert not env.client.get("/api/models").json()["show_status"]
    assert env.client.get("/api/models", headers=env.headers).json()["show_status"]
    settings.update(visible=False)
    assert env.client.put(path, headers=env.admin, json=settings).is_success
    hidden = env.client.get("/api/models", headers=env.headers).json()
    assert not hidden["show_status"] and all(row["status"] is None for row in hidden["data"])
