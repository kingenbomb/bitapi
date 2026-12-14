"""USD 钱包、同请求结算与支付事务。仅使用临时 SQLite 与模拟收据。"""
import time
from concurrent.futures import ThreadPoolExecutor
from threading import Barrier
from unittest.mock import patch

import pytest

import server
from core import auth, credit, orders, redeem, wallet
from core.billing import InsufficientBalanceError, KeyQuotaError
from tests.test_audit_security import env  # noqa: F401


def quoted(e, **price):
    user, group = e.billing.resolve_user_by_key("sk-security")
    return dict(user, _price_quote=("sample", e.gid, price)), dict(group)


def summary(e):
    r = e.client.get("/api/wallet", headers=e.headers)
    assert r.status_code == 200, r.text
    return r.json()["summary"]


@pytest.mark.parametrize("limited", [False, True])
def test_concurrent_hold_and_release(env, limited):
    if limited:
        key = env.db.get_api_key("sk-security")
        env.db.update_api_key(key["id"], env.uid, quota=65)
    user, group = quoted(env, billing_mode="per_request", per_request_price=30)
    gate = Barrier(2)

    def attempt(rid):
        gate.wait(5)
        try:
            return wallet.reserve(env.db, user, group, rid, {}, 2)
        except (KeyQuotaError if limited else InsufficientBalanceError):
            return None

    with ThreadPoolExecutor(2) as pool:
        ids = list(pool.map(attempt, ["first", "second"]))
    assert ids.count(None) == 1
    assert summary(env)["available"] == 40
    assert summary(env)["reserved"] == 60
    assert env.db.get_user(env.uid)["balance"] == 100
    wallet.release(env.db, next(i for i in ids if i))
    assert summary(env)["available"] == 100


def test_late_settlement_and_debt(env):
    user, group = quoted(env, billing_mode="token", input_price=1, output_price=2)
    group["rate_multiplier"] = 2
    ident = wallet.reserve(env.db, user, group, "late", {"input": [13, 94], "max_output_tokens": 1000})
    assert summary(env)["reserved"] == pytest.approx(0.004004)
    wallet.release(env.db, ident)
    assert summary(env)["reserved"] == 0
    group["rate_multiplier"] = 1
    user.pop("_price_quote")
    for _ in range(2):
        log_id = env.billing.record_usage(user, group, "stub", "sample", request_id="late",
            upstream_usage={"prompt_tokens": 0, "completion_tokens": 26000000})
    row = env.client.get("/api/wallet?query=late", headers=env.headers).json()["items"][0]
    assert row["usage_id"] == log_id and row["debt"] == 4 and row["paid"] == 104
    assert row["release_reason"] == "no_usage" and row["original"] == 52
    assert summary(env)["debt"] == 4
    assert env.db.get_api_key("sk-security")["used_quota"] == 104
    assert len(env.db.list_ledger(env.uid, reason="usage")) == 1
    with pytest.raises(InsufficientBalanceError):
        env.billing.precheck(user, group)


def test_pending_rolls_back_then_recovers_once(env):
    user, group = quoted(env, billing_mode="per_request", per_request_price=10)
    ident = wallet.reserve(env.db, user, group, "retry", {}, 3)
    with patch.object(env.db, "touch_api_key", side_effect=RuntimeError("key failed")), \
         patch("core.billing.emit") as event, patch("core.credit.publish_balance_change") as balance:
        with pytest.raises(RuntimeError, match="key failed"):
            env.billing.record_usage(user, group, "stub", "sample", request_id="retry", units=2)
        event.assert_not_called()
        balance.assert_not_called()
    wallet.release(env.db, ident)
    wallet.startup(env.db)
    assert not env.db.list_ledger(env.uid, reason="usage")
    assert env.db.settled_usage_id(env.db._conn(), env.uid, "retry") is None
    assert summary(env)["pending"] == 1 and summary(env)["available"] == 70
    pending = env.client.get("/api/wallet?view=pending",headers=env.headers).json()["items"][0]
    assert pending["actual_units"] == 2 and pending["rated"] == 20 and pending["paid"] is None
    assert "payload" not in pending
    route = f"/api/ops/funds/retry/{ident}"
    assert env.client.post(route, headers=env.headers).status_code == 403
    assert env.client.get("/api/ops/funds?queue=pending", headers=env.admin).json()["total"] == 1
    with patch("core.billing.emit") as event, patch("core.credit.publish_balance_change") as balance:
        first = env.client.post(route, headers=env.admin).json()["usage_id"]
        assert env.client.post(route, headers=env.admin).json()["usage_id"] == first
        event.assert_called_once()
        balance.assert_called_once()
    assert summary(env)["available"] == 80 and summary(env)["pending"] == 0
    assert env.db.get_api_key("sk-security")["used_quota"] == 20
    row = env.client.get("/api/wallet", headers=env.headers).json()["items"][0]
    assert row["released"] == 10 and "payload" not in row and "recovered_by" not in row


def test_http_declared_max_and_invalid_request_release(env):
    env.db.upsert_pricing("sample", billing_mode="token", input_price=1, output_price=100)
    headers = {"Authorization": "Bearer sk-security"}
    with patch.object(server, "model_to_channel", return_value={"sample":"stub"}), \
            patch.object(server, "get_adapter") as upstream:
        response = env.client.post("/v1/chat/completions", headers=headers,
            json={"model":"sample", "messages":[{"role":"user","content":"hi"}], "max_completion_tokens":1000000})
        assert response.status_code == 402, response.text
        response = env.client.post("/v1/chat/completions", headers=headers,
            json={"model":"sample", "max_tokens":2000})
        assert response.status_code == 400
        upstream.assert_not_called()
    row = env.client.get("/api/wallet", headers=env.headers).json()["items"][0]
    assert row["request_id"] == response.headers["X-Request-Id"]
    assert row["state"] == "released" and row["released"] == 0.2
    assert not env.billing._inflight


@pytest.fixture
def officer(env):
    uid = env.db.create_user("staff@example.com","h","OFFICER",group_id=env.gid)
    env.client.put(f"/api/ops/staff/{uid}", headers=env.admin,
        json={"profiles":["treasury"], "denied":[], "revision":0, "reason":"测试"}).raise_for_status()
    return {"Authorization":"Bearer " + auth.issue_token(uid)}


def request_change(e, staff, action, amount, **extra):
    version = e.client.get(f"/api/ops/funds/{e.uid}", headers=staff).json()["version"]
    r = e.client.post("/api/ops/funds/changes", headers=staff, json=dict(
        target_id=e.uid, action=action, amount=amount, reason="测试依据", version=version, **extra))
    assert r.status_code == 200, r.text
    return "/api/ops/funds/changes/%d/decision" % r.json()["id"]


def approve(e, route):
    return e.client.post(route, headers=e.admin, json={"approve":True, "note":"通过"})


def test_grant_scope_expiry_and_spend_order(env, officer):
    start = int(time.time())
    with patch("core.adapter.model_to_channel",return_value={"sample":"stub"}):
        for delta in (500, 200):
            route = request_change(env, officer, "grant", 20, model="sample", expires_at=start+delta)
            assert approve(env,route).status_code == 200
            assert approve(env,route).status_code == 409
    s = summary(env)
    assert s["balance"] == 140 and s["available"] == 100 and s["gift_available"] == 40
    user, group = quoted(env, billing_mode="per_request", per_request_price=15)
    other = dict(user, _price_quote=("other",env.gid,user["_price_quote"][2]))
    with pytest.raises(InsufficientBalanceError):
        wallet.reserve(env.db, other, group, "outside", {}, 7)
    wallet.reserve(env.db, user, group, "early", {})
    assert summary(env)["gift_reserved"] == 15
    with patch("core.wallet.time.time", return_value=start+250):
        wallet.expire(env.db)
        assert env.db.get_user(env.uid)["balance"] == 135
        env.billing.record_usage(user, group, "stub", "sample", request_id="early")
    rows = env.client.get("/api/wallet?view=grants", headers=env.headers).json()["items"]
    assert rows[0]["spent"] == 15 and rows[0]["remaining"] == 0 and rows[1]["remaining"] == 20
    assert env.db.get_user(env.uid)["total_spent"] == 15
    assert summary(env)["difference"] == 0 and summary(env)["available"] == 100


def test_freeze_review_permissions_and_no_activity_accounts(env, officer):
    assert env.client.get("/api/ops/funds",headers=env.headers).status_code == 403
    assert env.client.get("/api/ops/funds",headers=officer).json()["total"] == 3
    route = request_change(env, officer, "freeze", 70)
    assert env.client.post(route, headers=officer, json={"approve":True,"note":"自审"}).status_code == 403
    assert approve(env,route).status_code == 200
    assert summary(env)["available"] == 30 and env.db.get_user(env.uid)["balance"] == 100
    user, group = quoted(env, billing_mode="per_request", per_request_price=31)
    with pytest.raises(InsufficientBalanceError):
        wallet.reserve(env.db, user, group, "frozen", {})
    with pytest.raises(wallet.Conflict):
        credit.credit(env.uid, -31, "plan", "purchase")
    route = request_change(env, officer, "unfreeze", 10)
    assert approve(env,route).status_code == 200 and summary(env)["available"] == 40
    route = request_change(env, officer, "adjust", -10)
    credit.credit(env.uid, 1, "admin", "change")
    assert approve(env,route).status_code == 409
    route = request_change(env, officer, "compensate", 5)
    staff = env.db.get_user_by_email("staff@example.com")["id"]
    env.client.put(f"/api/ops/staff/{staff}", headers=env.admin,
        json={"profiles":["treasury"],"denied":["fund_request"],"revision":1,"reason":"撤权"}).raise_for_status()
    assert approve(env,route).status_code == 409
    assert env.client.get("/api/ops/funds?queue=changes",headers=officer).json()["total"] == 1
    assert summary(env)["compensated"] == 0


def test_redeem_race_and_rollback(env):
    code = redeem.generate_codes(env.db, 1, 5)[0]
    user = env.db.get_user(env.uid)
    with patch("core.redeem.emit") as event, patch("core.redeem.publish_balance_change") as change:
        with patch.object(env.db,"apply_credit",side_effect=RuntimeError("rollback")):
            with pytest.raises(RuntimeError):
                redeem.redeem(env.db, code, user)
        with env.db._conn() as c:
            c.execute("BEGIN IMMEDIATE")
            redeem.redeem(env.db, code, user, transaction=c)
            c.rollback()
        event.assert_not_called()
        change.assert_not_called()
        def use(_):
            try:
                redeem.redeem(env.db, code, user)
                return 1
            except redeem.RedeemError:
                return 0
        with ThreadPoolExecutor(2) as pool:
            assert sum(pool.map(use, range(2))) == 1
        event.assert_called_once()
        change.assert_called_once()
    assert summary(env)["balance"] == 105


def test_order_complete_and_redeem_share_rollback(env):
    db = env.db
    db.create_order(env.uid, "LOCAL", 5, "mock", recharge_code="PAY-LOCAL")
    db.mark_order_paid("LOCAL","FAKE",5)
    with patch.object(db,"apply_credit",side_effect=RuntimeError("rollback")), \
            patch("core.orders.emit") as event, patch("core.orders.publish_balance_change") as change:
        with pytest.raises(RuntimeError):
            orders.fulfil(db, "LOCAL")
        event.assert_not_called()
        change.assert_not_called()
    assert db.get_order_by_trade_no("LOCAL")["status"] == "recharging"
    assert not db.get_code("PAY-LOCAL")
    assert summary(env)["balance"] == 100


def test_epay_frozen_receipt(env):
    db = env.db
    db.create_order(env.uid, "EPAY", 5, "epay", recharge_code="PAY-EPAY")
    db.set_order_pay_amount_cny("EPAY", 36, "merchant")
    order = db.get_order_by_trade_no("EPAY")
    receipt = dict(out_trade_no="EPAY",status="paid",pid="merchant",trade_no="FAKE",amount_cny=36,type="alipay")
    with patch.object(orders.S,"payment_providers",return_value=["epay"]),patch.object(orders,"get_provider") as provider:
        for bad in [{"pid":None},{"type":None},{"trade_no":None},{"amount_cny":35.99}]:
            wrong = {**receipt, **bad}
            provider.return_value.verify_notify.return_value = wrong
            assert not orders.handle_notify(db,"epay",{},b"")[0]
            assert not orders.settle_query(db,order,wrong)
        assert not orders.settle_query(db,order,dict(receipt,out_trade_no=None))
        assert orders.settle_query(db,order,receipt)
    assert summary(env)["receipts"] == {"cny":36,"mao":None}
    assert summary(env)["balance"] == 105



def test_legacy_lookup_keeps_unknown_costs_and_duplicate_history(env):
    for cost in (3, 5):
        env.db.add_usage(env.uid, model="old", actual_cost=cost, pricing_snapshot={"request_id":"prior"})
    rows = env.client.get("/api/wallet?query=prior", headers=env.headers).json()
    assert rows["total"] == 2
    assert [r["rated"] for r in rows["items"]] == [5, 3]
    assert all("reserved" not in r and "paid" not in r for r in rows["items"])
    assert env.client.get("/api/wallet?query=prior",headers=env.admin).json()["total"] == 0
    result = env.client.get("/api/ops/funds?request_id=prior",headers=env.admin).json()
    assert [u["id"] for u in result["items"]] == [env.uid]
    assert summary(env)["balance"] == 100


def test_lease_lost_has_no_credit_or_event(env):
    db = env.db
    db.create_order(env.uid,"LEASE",5,"mock",recharge_code="PAY-LEASE")
    db.mark_order_paid("LEASE","FAKE",5)
    with patch.object(db,"complete_order",return_value=False), patch("core.orders.emit") as events, \
            patch("core.orders.publish_balance_change") as changes:
        assert not orders.fulfil(db,"LEASE")
        events.assert_not_called()
        changes.assert_not_called()
    assert not db.get_code("PAY-LEASE")
    assert not db.list_ledger(env.uid,reason="recharge")


def test_legacy_epay_and_overpayment_distinguish_receipts(env):
    db = env.db
    def pay(name, pid):
        db.create_order(env.uid,name,5,"epay",recharge_code="PAY-"+name)
        db.set_order_pay_amount_cny(name,36,pid)
        receipt = dict(status="paid",out_trade_no=name,trade_no="FAKE-"+name,type="alipay",
                       amount_cny=37,pid="merchant")
        return orders.settle_query(db,db.get_order_by_trade_no(name),receipt)
    with patch.object(orders.S,"payment_providers",return_value=["epay"]):
        assert not pay("OLD",None)
        assert pay("NEW","merchant")
    assert db.orders_completed()["received_cny"] == 37
    assert db.orders_completed()["cny"] == 36
    assert summary(env)["receipts"]["cny"] == 37 and summary(env)["balance"] == 105


def test_quota_group_key_hold_and_no_cash_debit(env):
    key = env.db.get_api_key("sk-security")
    env.db.update_api_key(key["id"], env.uid, quota=10)
    user, group = quoted(env,billing_mode="per_request",per_request_price=6)
    group["billing_policy"] = "quota"
    wallet.reserve(env.db,user,group,"quota",{})
    assert summary(env)["reserved"] == 0
    with pytest.raises(KeyQuotaError):
        wallet.reserve(env.db,user,group,"second",{})
    env.billing.record_usage(user,group,"stub","sample",request_id="quota")
    assert summary(env)["available"] == 100
    assert env.db.get_api_key("sk-security")["used_quota"] == 6


def test_no_declared_output_and_restart_releases(env):
    user, group = quoted(env, billing_mode="token", input_price=2, output_price=5)
    wallet.reserve(env.db,user,group,"restart",{"input":[[1,2],[1]]})
    assert summary(env)["reserved"] == pytest.approx(6e-6)
    wallet.startup(env.db)
    row = env.client.get("/api/wallet",headers=env.headers).json()["items"][0]
    assert row["output_limit"] is None and row["release_reason"] == "restart"
    assert summary(env)["reserved"] == 0
    with pytest.raises(ValueError):
        wallet.reserve(env.db,user,group,"wrong",{"input":"hi","max_tokens":1.5})



def test_unexpected_output_cost_never_consumes_frozen_funds(env, officer):
    route = request_change(env, officer, "freeze", 95)
    assert approve(env, route).status_code == 200
    user, group = quoted(env, billing_mode="token", input_price=1, output_price=10)
    wallet.reserve(env.db, user, group, "over", {"input":"hi"})
    env.billing.record_usage(user, group, "stub", "sample", request_id="over",
                             upstream_usage={"prompt_tokens":0,"completion_tokens":1000000})
    s = summary(env)
    assert s["balance"] == 90 and s["frozen"] == 95 and s["debt"] == 5
    assert s["available"] == 0 and s["difference"] == 0
    assert approve(env, request_change(env, officer, "unfreeze", 10)).status_code == 200
    s = summary(env)
    assert s["debt"] == 0 and s["available"] == 5 and s["balance"] == 90
