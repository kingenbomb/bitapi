"""开源收银、销售版本与订阅，仅使用临时库、模拟回执和虚构账号。"""

from concurrent.futures import ThreadPoolExecutor
from datetime import datetime
from threading import Barrier
import time
from urllib.parse import parse_qsl, urlsplit

import pytest

import config
import server
from core import adapter, auth, orders, referrals, subscriptions, wallet
from core.billing import InsufficientBalanceError
from core.clock import SITE_TZ
from tests import test_audit_security

env = test_audit_security.env


def call(e, path, body=None, *, admin=False, method=None, status=200, headers=None):
    r = e.client.request(
        method or ("GET" if body is None else "POST"),
        "/api/" + path,
        headers=headers or (e.admin if admin else e.headers),
        json=body,
    )
    assert r.status_code == status, (path, r.status_code, r.text[:280])
    return r.json()


@pytest.fixture
def shop(env, monkeypatch):
    import payments.mock  # noqa: F401

    monkeypatch.setattr(config, "PAYMENT_PROVIDERS", ["mock"])
    for module in (adapter, server):
        monkeypatch.setattr(module, "model_to_channel", lambda: {"sample": "stub", "outside": "stub"})
    env.db.upsert_pricing("sample", billing_mode="per_request", per_request_price=2)
    env.db.upsert_pricing("outside", billing_mode="per_request", per_request_price=1)
    service = dict(
        code="email",
        name="邮件支持",
        commitment="次日答复",
        delivery="邮件",
        scenario="接入",
        exclusions="周末",
        effective_at=0,
        position=0,
        revision=0,
    )
    sid = call(env, "admin/catalog/services", service, admin=True)["id"]
    env.product = dict(
        code="basic",
        family="base",
        level=1,
        name="基础",
        models=["sample"],
        months=1,
        service_id=sid,
        price=10,
        five_hour=3,
        seven_day=6,
        monthly=12,
        position=1,
        revision=0,
    )
    env.vid = call(env, "admin/catalog/products", env.product, admin=True)["id"]
    env.kid = env.db.get_api_key("sk-security")["id"]
    return env


def quote(e, provider="balance", **more):
    return call(
        e, "checkout/quotes", dict({"provider": provider, "kind": "purchase", "version_id": e.vid}, **more)
    )


def confirm(e, q, status=200):
    return call(e, "checkout/quotes/" + q["quote_id"] + "/confirm", {}, status=status)


def bind(e, sid):
    return call(e, f"keys/{e.kid}/subscription", dict(subscription_id=sid), method="PUT")


def prefs(e, sub, renew=False, over=False):
    return call(
        e,
        f"subscriptions/{sub['id']}/preferences",
        dict(
            period_id=sub["current_period"],
            auto_renew=renew,
            authorized_price=sub["spec"]["price"],
            overage=over,
        ),
        method="PUT",
    )


def active(e):
    return call(e, "subscriptions")["items"][0]


def reserve(e, rid, model="sample"):
    user, group = e.billing.resolve_user_by_key("sk-security")
    user = dict(user, _price_quote=(model, e.gid, e.pricing.resolve(model)))
    user["_selected_subscription"] = subscriptions.selection(e.db._conn(), user)
    ident = wallet.reserve(e.db, user, group, rid, {})
    return ident, user, group


def test_frozen_versions_old_quote_and_key_opt_in(shop):
    e = shop
    old = quote(e)
    new = call(
        e, "admin/catalog/products", dict(e.product, name="基础 II", price=11, revision=1), admin=True
    )["id"]
    confirm(e, old, 409)
    e.vid = new
    q = quote(e)
    order = confirm(e, q)
    assert confirm(e, q)["id"] == order["id"]
    assert e.db.get_user(e.uid)["balance"] == 89
    sid = order["subscription_id"]
    assert active(e)["name"] == "基础 II"
    assert not active(e)["auto_renew"] and not active(e)["overage"]
    call(
        e,
        f"admin/catalog/listings/{new}",
        dict(revision=2, enabled=False, position=1),
        admin=True,
        method="PUT",
    )
    assert not call(e, "subscriptions")["products"]
    _, user, group = reserve(e, "before")
    e.billing.record_usage(user, group, "stub", "sample", request_id="before")
    assert e.db.get_user(e.uid)["balance"] == 87
    bind(e, sid)
    e.db.upsert_pricing("sample", billing_mode="per_request", per_request_price=6)
    _, user, group = reserve(e, "in")
    assert [w["held"] for w in active(e)["windows"]] == [2, 2, 2]
    with pytest.raises(InsufficientBalanceError):
        reserve(e, "insufficient")
    with pytest.raises(wallet.Conflict):
        reserve(e, "model", "outside")
    e.billing.record_usage(user, group, "stub", "sample", request_id="in")
    assert [w["used"] for w in active(e)["windows"]] == [2, 2, 2]
    assert e.db.get_user(e.uid)["balance"] == 87
    prefs(e, active(e), over=True)
    _, user, group = reserve(e, "extra")
    assert wallet.snapshot(e.db, e.uid)["reserved"] == 6
    prefs(e, active(e), over=False)
    e.billing.record_usage(user, group, "stub", "sample", request_id="extra")
    assert active(e)["windows"][0]["used"] == 2 and e.db.get_user(e.uid)["balance"] == 81
    assert e.db.get_api_key("sk-security")["used_quota"] == 10
    assert e.db.usage_count(e.uid, 0) == 1  # 只有未绑定时的原分组调用计入时长卡
    assert e.db.orders_completed(recharge_only=True)["count"] == 0
    assert not call(e, "admin/orders?recharge_only=true", admin=True)["orders"]
    bind(e, None)
    assert call(e, "keys")["keys"][0]["subscription_id"] is None


def test_concurrent_subscription_window_and_release(shop):
    e = shop
    sid = confirm(e, quote(e))["subscription_id"]
    bind(e, sid)
    gate = Barrier(2)

    def run(n):
        gate.wait(5)
        try:
            return reserve(e, str(n))[0]
        except InsufficientBalanceError:
            return None

    with ThreadPoolExecutor(2) as pool:
        ids = list(pool.map(run, [1, 2]))
    assert ids.count(None) == 1
    wallet.release(e.db, next(i for i in ids if i))
    assert active(e)["windows"][0]["remaining"] == 3


def test_authorization_cancel_and_expiry_renewal(shop):
    e = shop
    sid = confirm(e, quote(e))["subscription_id"]
    sub = active(e)
    prefs(e, sub, renew=True)
    prefs(e, sub)
    assert not subscriptions.renew(e.db, sid, sub["ends_at"])
    prefs(e, sub, renew=True)
    with ThreadPoolExecutor(2) as pool:
        result = list(pool.map(lambda _: subscriptions.renew(e.db, sid, sub["ends_at"]), range(2)))
    assert sum(result) == 1
    assert e.db.get_user(e.uid)["balance"] == 80
    assert len(active(e)["periods"]) == 2
    assert not subscriptions.renew(e.db, sid, sub["ends_at"])


def test_renewal_does_not_change_payment_method(shop):
    e = shop
    sid = confirm(e, quote(e))["subscription_id"]
    sub = active(e)
    prefs(e, sub, renew=True)
    e.db.apply_credit(e.uid, -85, "admin", "fixture")
    assert not subscriptions.renew(e.db, sid, sub["ends_at"])
    assert active(e)["periods"][0]["renewal_result"] == "可用余额不足"
    assert len(e.db.list_orders(user_id=e.uid)) == 1


def test_rollover_boundaries():
    base = int(datetime(2028, 1, 31, 17, tzinfo=SITE_TZ).timestamp())
    assert [datetime.fromtimestamp(subscriptions.boundary(base, n), SITE_TZ).day for n in (1, 2, 3, 12)] == [
        29,
        31,
        30,
        31,
    ]


def test_payment_identity_duplicate_query_and_notification(shop):
    e = shop
    order = confirm(e, quote(e, "mock"))
    assert order["status"] == "pending" and not call(e, "subscriptions")["items"]
    params = dict(parse_qsl(urlsplit(order["pay_url"]).query))
    receipt = dict(params, status="paid", amount=10.0)
    for field in ("payer", "pid", "amount", "trade_no", "out_trade_no"):
        assert not orders.settle_query(e.db, e.db.get_order(order["id"]), {**receipt, field: None})
    assert call(e, "ops/commerce?view=unmatched", admin=True)["total"] == 5
    gate = Barrier(2)

    def run(n):
        gate.wait(5)
        if n:
            return orders.settle_query(e.db, e.db.get_order(order["id"]), receipt)
        return orders.handle_notify(e.db, "mock", {}, b"", params)[0]

    with ThreadPoolExecutor(2) as pool:
        assert any(list(pool.map(run, [1, 0])))
    assert len(call(e, "subscriptions")["items"]) == 1
    assert e.db.get_user(e.uid)["balance"] == 100
    assert not e.db.list_ledger(e.uid, reason="recharge")
    assert call(e, "ops/commerce?view=subscriptions", admin=True)["customers"] == 1
    assert call(e, "ops/commerce?view=orders&status=completed", admin=True)["total"] == 1
    call(e, "ops/commerce", status=403)


def test_resume_limit_cancel_late_receipt_and_cross_user(shop):
    e = shop
    policy = dict(
        revision=0,
        title="测试站",
        pending_limit=1,
        cancel_limit=1,
        ttl=300,
        recharge_channels=["mock"],
        subscription_channels=[],
    )
    call(e, "admin/checkout/rules", policy, admin=True, method="PUT")

    def topup():
        return quote(e, "mock", kind="recharge", version_id=None, amount=20)

    first = confirm(e, topup())
    confirm(e, topup(), 409)
    path = f"checkout/orders/{first['id']}/"
    assert call(e, path + "resume", {})["pay_url"] == first["pay_url"]
    call(e, path + "resume", {}, admin=True, status=409)
    call(e, path + "cancel", {})
    assert not orders.handle_notify(e.db, "mock", {}, b"", dict(parse_qsl(urlsplit(first["pay_url"]).query)))[
        0
    ]
    assert e.db.get_user(e.uid)["balance"] == 100
    second = confirm(e, topup())
    call(e, f"checkout/orders/{second['id']}/cancel", {}, status=409)
    assert call(e, "ops/commerce?view=unmatched", admin=True)["total"] == 1


def test_upgrade_preserves_old_period_and_resets_authorization(shop):
    e = shop
    sid = confirm(e, quote(e))["subscription_id"]
    prefs(e, active(e), renew=True, over=True)
    next_vid = call(
        e, "admin/catalog/products", dict(e.product, code="plus", level=2, price=22, months=3), admin=True
    )["id"]
    q = quote(e, version_id=next_vid, kind="upgrade", subscription_id=sid)
    assert confirm(e, q)["subscription_id"] == sid
    result = active(e)
    assert len(result["periods"]) == 2 and result["version_id"] == next_vid
    assert result["periods"][1]["replaced_at"]
    assert not result["overage"] and not result["auto_renew"] and e.db.get_user(e.uid)["balance"] == 68


def test_gift_scheduled_requires_independent_review(shop):
    e = shop
    uid = e.db.create_user("operator@example.com", "h", "OFF5", group_id=e.gid)
    headers = {"Authorization": "Bearer " + auth.issue_token(uid)}
    call(
        e,
        f"ops/staff/{uid}",
        dict(profiles=["treasury"], denied=[], revision=0, reason="测试"),
        method="PUT",
        admin=True,
    )
    ver = call(e, f"ops/funds/{e.uid}", headers=headers)["version"]
    request = call(
        e,
        "ops/funds/changes",
        dict(
            target_id=e.uid,
            version=ver,
            amount=0,
            reason="赠送",
            action="gift_plan",
            version_id=e.vid,
            starts_at=int(time.time()) + 3600,
        ),
        headers=headers,
    )
    assert not call(e, "subscriptions")["items"]
    route = f"ops/funds/changes/{request['id']}/decision"
    call(e, route, dict(approve=True, note="通过"), headers=headers, status=403)
    call(e, route, dict(approve=True, note="通过"), admin=True)
    assert active(e)["state"] == "scheduled" and e.db.get_user(e.uid)["balance"] == 100


def test_rebate_transfer_and_reversal_are_idempotent(shop):
    e = shop
    call(e, "admin/checkout/referrals", dict(owner=e.aid, trigger="first_call", rate=10), admin=True)
    assert not call(e, "referrals", admin=True)["rule"]["rate"]
    call(e, "admin/checkout/referrals", dict(owner=0, trigger="registration", rate=5), admin=True)
    with e.db._conn() as c:
        c.execute("UPDATE users SET inviter_id=? WHERE id=?", (e.aid, e.uid))
        referrals.registered(e.db, c, e.aid, e.uid, dict(amount=2, max_invitees=0), int(time.time()))
    user, group = e.billing.resolve_user_by_key("sk-security")
    for rid, end in (("bad", "error"), ("first", "done"), ("another", "done")):
        e.billing.record_usage(user, group, "stub", "sample", request_id=rid, end_reason=end)
        assert e.db.get_user(e.aid)["balance"] == (0 if end == "error" else 2)
    topup = confirm(e, quote(e, "mock", kind="recharge", amount=20, version_id=None))
    params = dict(parse_qsl(urlsplit(topup["pay_url"]).query))
    for _ in range(2):
        assert orders.handle_notify(e.db, "mock", {}, b"", params)[0]
    data = call(e, "referrals", admin=True)
    assert data["available"] == 2
    ident = data["rebates"][0]["id"]
    for _ in range(2):
        call(e, f"referrals/{ident}/transfer", {}, admin=True)
    assert e.db.get_user(e.aid)["balance"] == 4
    with e.db._conn() as c:
        c.execute("BEGIN IMMEDIATE")
        assert referrals.reverse_rebate(e.db, c, topup["id"], "refund-1")
        assert not referrals.reverse_rebate(e.db, c, topup["id"], "refund-1")
    assert e.db.get_user(e.aid)["balance"] == 2

    call(e, "admin/checkout/referrals", status=403)
    history = call(e, f"admin/checkout/referrals?owner={e.aid}&view=rebates", admin=True)
    assert history["total"] == 1 and history["rule"]["trigger"] == "first_call"
    rebate = history["items"][0]
    assert rebate["out_trade_no"] == topup["out_trade_no"]
    assert rebate["ledger_id"] and rebate["reversal_ledger"] and rebate["reversed_at"]
    scope = call(e, f"admin/ledger/records?q={topup['out_trade_no']}&user_id={e.aid}", admin=True)
    assert {entry["id"] for entry in scope["entries"]} == {rebate["ledger_id"], rebate["reversal_ledger"]}
    assert scope["net"] == 0
    first = call(e, "ledger?reason=affiliate&limit=1", admin=True)
    second = call(e, "ledger?reason=affiliate&limit=1&offset=1", admin=True)
    assert first["total"] == second["total"] == 2
    assert first["entries"][0]["id"] != second["entries"][0]["id"]


def test_checkout_quote_does_not_replace_portal_login(shop):
    e = shop
    login = e.client.post(
        "/api/login",
        headers={"X-BitAPI-Session": "cookie"},
        json={"email": "user@example.com", "password": "password"},
    )
    assert login.status_code == 200, login.text
    session = e.client.cookies["bitapi_session"]
    h = {"X-BitAPI-Session": "cookie", "X-CSRF-Token": e.client.cookies["bitapi_csrf"]}
    q = call(e, "checkout/quotes", dict(provider="balance", kind="purchase", version_id=e.vid), headers=h)
    assert e.client.cookies["bitapi_session"] == session
    assert call(e, "checkout/quotes/" + q["quote_id"] + "/confirm", {}, headers=h)["status"] == "completed"
    assert call(e, "subscriptions", headers=h)["items"][0]["version_id"] == e.vid


def test_paid_plan_conflict_stays_visible_once(shop):
    e = shop
    order = confirm(e, quote(e, "mock"))
    with e.db._conn() as c:
        subscriptions.activate(c, e.uid, e.vid, "gift:1", "gift", 0, int(time.time()))
    params = dict(parse_qsl(urlsplit(order["pay_url"]).query))
    assert orders.handle_notify(e.db, "mock", {}, b"", params)[0]
    assert call(e, "ops/commerce?status=unfulfilled", admin=True)["total"] == 1
    call(e, f"admin/checkout/orders/{order['id']}/retry", {}, admin=True, status=409)
    records = call(e, "ops/commerce?view=unmatched&status=open", admin=True)
    assert records["total"] == 1 and records["items"][0]["origin"] == "fulfil"
    assert len(call(e, "subscriptions")["items"]) == 1
    assert active(e)["origin"] == "gift"
    assert e.db.get_user(e.uid)["balance"] == 100


def test_late_quote_requires_receipt_review(shop):
    e = shop
    order = confirm(e, quote(e, "mock", kind="recharge", version_id=None, amount=20))
    with e.db._conn() as c:
        c.execute("UPDATE orders SET expires_at=1 WHERE id=?", (order["id"],))
    params = dict(parse_qsl(urlsplit(order["pay_url"]).query))
    for _ in range(2):
        assert not orders.handle_notify(e.db, "mock", {}, b"", params)[0]
    records = call(e, "ops/commerce?view=unmatched&status=open", admin=True)
    assert records["total"] == 1
    ident = records["items"][0]["id"]
    call(e, f"admin/checkout/checks/{ident}", dict(note="已核对模拟回款"), admin=True)
    assert call(e, "ops/commerce?view=unmatched&status=closed", admin=True)["total"] == 1
    assert e.db.get_user(e.uid)["balance"] == 100


def test_week_and_month_do_not_reset_with_rolling_window(shop):
    e = shop
    e.vid = call(e, "admin/catalog/products", dict(e.product, months=3, revision=1), admin=True)["id"]
    sid = confirm(e, quote(e))["subscription_id"]
    bind(e, sid)
    _, user, group = reserve(e, "first-window")
    e.billing.record_usage(user, group, "stub", "sample", request_id="first-window")
    c = e.db._conn()
    sub = subscriptions.current(c, e.uid, sid)
    at = c.execute("SELECT created_at FROM wallet_holds WHERE request_id='first-window'").fetchone()[0]

    def used(now):
        return [w["used"] for w in subscriptions.windows(c, sub, now)]

    assert used(at + 17999) == [2, 2, 2]
    assert used(at + 18000) == [0, 2, 2]
    assert used(sub["anchor"] + 604800) == [0, 0, 2]
    assert used(subscriptions.boundary(sub["anchor"], 1)) == [0, 0, 0]


def test_frozen_cny_and_historical_mao_receipts_without_network(shop):
    import payments.epay  # noqa: F401

    e = shop
    for key, value in {
        "payment_providers": ["epay"],
        "epay_pid": "27",
        "epay_key": "fake",
        "epay_api_url": "https://checkout.invalid",
        "epay_usd_rate": 7,
        "site_url": "https://shop.invalid",
    }.items():
        e.db.set_setting(key, value)
    old = quote(e, "epay")
    assert old["pay"] == 70 and old["unit"] == "CNY"
    e.db.set_setting("epay_usd_rate", 6)
    confirm(e, old, 409)
    o = confirm(e, quote(e, "epay"))
    receipt = dict(
        out_trade_no=o["out_trade_no"], status="paid", trade_no="test-cny", pid="27", type="alipay"
    )
    assert not orders.settle_query(e.db, o, dict(receipt, amount_cny=61))
    assert orders.settle_query(e.db, o, dict(receipt, amount_cny=60))
    # 已退役渠道的历史订单与原币种金额继续保留在账务统计中。
    with e.db._conn() as c:
        oid = e.db.create_order(e.uid,"HIST-MAO",10,"baipiao",expires_at=9999999999,
                                recharge_code="PAY-HIST-MAO",transaction=c)
        c.execute("""UPDATE orders SET status='completed',pay_amount_mao=20,pay_amount=20,
                   pay_merchant_id='29',completed_at=? WHERE id=?""",(int(time.time()),oid))
        e.db.apply_credit(e.uid,10,"recharge","recharge:HIST-MAO",{"order_id":oid},transaction=c)
    assert "baipiao" not in {v["value"] for v in call(e,"payment/providers")["recharge"]}
    assert e.db.orders_completed(recharge_only=True)["received_mao"] == 20
    assert e.db.orders_completed(recharge_only=True)["received_cny"] is None
    assert e.db.orders_completed()["received_cny"] == 60
    assert e.db.get_user(e.uid)["balance"] == 110


def test_inviter_consumption_changes_apply_at_settlement(shop, monkeypatch):
    from core import hooks
    e = shop
    monkeypatch.setattr(config, "REFERRAL_REWARDS", [])
    monkeypatch.setattr(config, "PLUGINS", [])
    monkeypatch.setattr(hooks, "_HANDLERS", {})
    referrals.register_rewards()
    endpoint = "admin/checkout/referrals"
    save = endpoint + "/consumption"
    e.db.update_user(e.uid, inviter_id=e.aid)
    user, group = e.billing.resolve_user_by_key("sk-security")

    def charge(rid):
        return e.billing.record_usage(user, group, "stub", "sample", request_id=rid, end_reason="done")

    initial = call(e, endpoint, admin=True)["consumption"]
    assert not initial["enabled"] and initial["revision"] == 0
    charge("off")
    assert e.db.get_user(e.aid)["balance"] == 0
    data = dict(enabled=True, percent=12.5, revision=0)
    call(e, save, data, method="PUT", status=403)
    for invalid in ({"percent": 101}, {"percent": -1}, {"percent": 0}, {"percent": 0.00001},
                    {"percent": True}, {"enabled": "false"}, {"owner": e.uid}, {"percent": None}):
        call(e, save, dict(data, **invalid), method="PUT", admin=True, status=422)
    first = call(e, save, data, method="PUT", admin=True)
    assert first["revision"] == 1 and first["actor"] == e.aid
    assert call(e, "referrals")["consumption"]["rate"] == 0.125
    assert call(e, "admin/settings", admin=True)["referral_defaults"]["consumption"]["rate"] == 0.125
    assert call(e, endpoint + f"?owner={e.aid}", admin=True)["consumption"] == first
    call(e, save, dict(data, percent=17), method="PUT", admin=True, status=409)
    assert charge("first") == charge("first")
    assert e.db.get_user(e.aid)["balance"] == 0.25
    updated = call(e, save, dict(data, revision=1, percent=7.125), admin=True, method="PUT")
    assert updated["revision"] == 2
    hooks.emit("usage.recorded", log_id=700, user=user, actual_cost=20, snapshot={"policy": "subscription"})
    hooks.emit("usage.recorded", log_id=701, user=user, actual_cost=0.000001)
    charge("second")
    before = e.db.list_ledger(e.aid, reason="affiliate")
    assert [entry["amount"] for entry in before] == pytest.approx([0.1425, 0.25])
    assert [entry["meta"]["consumption_revision"] for entry in before] == [2, 1]
    assert call(e, "admin/ledger/records?reason=affiliate", admin=True)["entries"][0]["reference"]["consumption_percent"] == 7.125

    # 重建监听器，模拟服务重新启动。旧部署开关不得重新覆盖管理员的关闭决定。
    monkeypatch.setattr(config, "PLUGINS", ["affiliate_revshare"])
    disabled = call(e, save, dict(enabled=False, percent=7.125, revision=2), admin=True, method="PUT")
    hooks.clear()
    referrals.register_rewards()
    assert disabled == call(e, endpoint, admin=True)["consumption"]
    assert not disabled["enabled"] and disabled["percent"] == 7.125
    assert call(e, "referrals")["consumption"] is None
    charge("off-again")
    assert e.db.list_ledger(e.aid, reason="affiliate") == before
    audit = call(e, "ops/audit?q=referrals/consumption&result=success", admin=True)["items"]
    assert audit[0]["policy"] == [{"field": "consumption_enabled", "before": True, "after": False}]
    assert audit[1]["policy"] == [{"field": "consumption_percent", "before": 12.5, "after": 7.125}]


def test_consumption_preserves_deployed_default_and_inflight_rate(shop, monkeypatch):
    from core import hooks
    e = shop
    monkeypatch.setattr(config, "PLUGINS", ["affiliate_revshare"])
    monkeypatch.setattr(config, "REFERRAL_REWARDS", [])
    monkeypatch.setitem(referrals.CONSUMPTION, "rate", 0.05)
    monkeypatch.setattr(hooks, "_HANDLERS", {})
    old = call(e, "admin/checkout/referrals", admin=True)["consumption"]
    assert old["enabled"] and old["percent"] == 5 and not old["revision"]
    e.db.update_user(e.uid, inviter_id=e.aid)
    user, group = e.billing.resolve_user_by_key("sk-security")

    @hooks.on("usage.recorded")
    def change_after_commit(**_):
        referrals.save_consumption(e.db, e.aid, False, 12, 0)

    referrals.register_rewards()
    e.billing.record_usage(user, group, "stub", "sample", request_id="locked", end_reason="done")
    assert e.db.get_user(e.aid)["balance"] == pytest.approx(0.10)
    assert call(e, "referrals")["consumption"] is None
