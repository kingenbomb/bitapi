"""个人可见范围与售后处理。仅临时库和模拟回执。"""

from concurrent.futures import ThreadPoolExecutor
from urllib.parse import parse_qsl, urlsplit
from uuid import uuid4
import time

import pytest

from core import auth, orders, wallet
from payments import mock
from tests import test_commerce as commerce, test_wallet

env = commerce.env
shop = commerce.shop
officer = test_wallet.officer
call = commerce.call


@pytest.fixture
def team(shop):
    e = shop
    for role in ("aftercare", "examiner", "settler", "support"):
        uid = e.db.create_user(role + "@example.org", "h", "code" + role, group_id=e.gid)
        setattr(e, role, {"Authorization": "Bearer " + auth.issue_token(uid)})
        setattr(e, role + "_id", uid)
        call(
            e,
            f"ops/staff/{uid}",
            dict(profiles=[role], denied=[], revision=0, reason="测试"),
            method="PUT",
            admin=True,
        )
    return e


def pay(e, amount=20):
    o = commerce.confirm(e, commerce.quote(e, "mock", kind="recharge", version_id=None, amount=amount))
    params = dict(parse_qsl(urlsplit(o["pay_url"]).query))
    assert orders.handle_notify(e.db, "mock", {}, b"", params)[0]
    return o["out_trade_no"]


def create(e, kind="refund", headers=None, status=200, **fields):
    body = dict(
        {
            "submission": uuid4().hex,
            "title": "原始标题",
            "note": "最初说明",
            "expected": "核对",
            "kind": kind,
        },
        **fields,
    )
    if kind == "refund" and not fields.get("order_no"):
        body["balance"] = True
    res = call(e, ("ops/desk" if headers else "service") + "/cases", body, headers=headers, status=status)
    return res.get("id")


def view(e, i, headers=None, status=200):
    return call(e, f"service/cases/{i}" + ("?staff=true" if headers else ""), headers=headers, status=status)


def act(e, i, action, who=None, status=200, **fields):
    data = dict({"action": action, "note": "处理说明"}, **fields)
    if who and "revision" not in data:
        data["revision"] = view(e, i, who)["revision"]
    return call(
        e, ("ops/desk" if who else "service") + f"/cases/{i}/actions", data, headers=who, status=status
    )


def draft(e, amount=6, **fields):
    i = create(e, amount=amount, **fields)
    act(e, i, "claim", e.aftercare)
    act(e, i, "draft", e.aftercare, amount=amount, policy="unused", note="私有草稿")
    assert "私有草稿" not in str(view(e, i))
    return i


def spend(e, rid="use-1"):
    _, user, group = commerce.reserve(e, rid)
    e.billing.record_usage(user, group, "stub", "sample", request_id=rid, end_reason="done")


def test_only_original_cash_after_grants_and_spend(team, officer):
    e = team
    assert call(e, "service/basis")["refundable"] == 0
    test_wallet.approve(
        e,
        test_wallet.request_change(
            e, officer, "grant", 3, model="sample", expires_at=int(time.time()) + 3600
        ),
    )
    number = pay(e)
    spend(e)
    assert call(e, "service/basis")["refundable"] == 20
    i = draft(e, 20, order_no=number)
    spend(e, "use-2")
    assert call(e, "service/basis")["refundable"] == 19
    act(e, i, "submit", e.aftercare, status=409)
    act(e, i, "draft", e.aftercare, amount=19, policy="unused")
    act(e, i, "submit", e.aftercare)
    assert call(e, "service/basis")["frozen"] == 19
    statement = call(e, "wallet?view=orders")
    assert statement["summary"]["refundable"] == 0
    assert statement["summary"]["after_sales"] == 19
    assert statement["items"][0]["lock"] == "refund"
    act(e, i, "approve", e.aftercare, status=409)
    act(e, i, "execute", e.settler, status=409)
    act(e, i, "approve", e.examiner)
    act(e, i, "execute", e.examiner, status=403)
    act(e, i, "execute", e.settler)
    act(e, i, "execute", e.settler)
    assert view(e, i)["state"] == "refunded"
    assert call(e, "service/basis")["refundable"] == 0
    assert wallet.snapshot(e.db, e.uid)["balance"] == 100
    statement = call(e, "wallet?view=orders")
    assert statement["items"][0]["refunded"] == 19 and statement["items"][0]["billable"] == 1
    assert statement["summary"]["other"] == 100


def test_split_receipt_lost_and_recovery(team, monkeypatch):
    e = team
    order = pay(e, 12)
    pay(e, 10)
    i = draft(e, 18)
    act(e, i, "submit", e.aftercare)
    act(e, i, "approve", e.examiner)
    provider = mock.refund_result

    def lose(db, line, query_only):
        result = provider(db, line, query_only)
        if not query_only and line["out_trade_no"] == order:
            return dict(result, merchant=None)
        return result

    monkeypatch.setattr(mock, "refund_result", lose)
    assert act(e, i, "execute", e.settler)["state"] == "unknown"
    assert wallet.snapshot(e.db, e.uid)["after_sales"] == 12
    act(e, i, "execute", e.settler, status=409)
    assert act(e, i, "query", e.settler)["state"] == "refunded"
    assert call(e, "service/basis")["refundable"] == 4
    with e.db._conn() as c:
        assert c.execute("SELECT COUNT(*) FROM credit_ledger WHERE reason='refund'").fetchone()[0] == 2
        assert c.execute("SELECT COUNT(*) FROM mock_returns").fetchone()[0] == 2


def test_private_files_membership_and_audit(team):
    e = team
    f = {"name": "工单.txt", "content": "YWJj"}
    key = uuid4().hex
    i = create(e, "ticket", submission=key, file=f)
    assert create(e, "ticket", submission=key, file=f) == i
    create(e, "ticket", submission=key, title="修改", status=409)
    view(e, i, e.aftercare, 403)
    call(e, f"service/cases/{i}", headers=e.support, status=403)
    act(e, i, "claim", e.support)
    act(e, i, "note", e.support, note="内部原因", file=f)
    d = view(e, i, e.support)
    path = f"/api/service/cases/{i}/files/" + str(d["events"][-1]["id"])
    assert e.client.get(path, headers=e.headers).status_code == 403
    assert e.client.get(path + "?staff=true", headers=e.support).content == b"abc"
    act(e, i, "ask", e.support)
    assert call(e, "service/cases")["items"][0]["unread"]
    assert "内部原因" not in str(view(e, i))
    act(e, i, "reply", file=f)
    act(e, i, "assign", e.support, assignee=e.aid)
    act(e, i, "close", e.support, status=409)
    act(e, i, "resolve", e.admin)
    act(e, i, "reply")
    act(e, i, "close", e.admin)
    act(e, i, "reply", status=409)
    call(
        e,
        f"ops/staff/{e.support_id}",
        dict(profiles=[], denied=[], revision=1, reason="撤销"),
        method="PUT",
        admin=True,
    )
    assert e.client.get(path + "?staff=true", headers=e.support).status_code == 403
    audit = call(e, f"ops/desk/audit/{i}", admin=True)["items"]
    assert any(a["result"] == "denied" for a in audit)
    assert all("note" not in a for a in audit)
    assert view(e, i)["statement"] == "最初说明"
    assert not call(e, "ops/desk/sources", admin=True)["unavailable"]


def test_invoice_lock_concurrent_refund_and_red(team):
    e = team
    a, b = pay(e), pay(e, 10)
    i = draft(e, 5, order_no=a)

    def attempt(which):
        if which:
            return e.client.post(
                f"/api/ops/desk/cases/{i}/actions",
                headers=e.aftercare,
                json={"action": "submit", "revision": 3, "note": "复核"},
            )
        return e.client.post(
            "/api/service/cases",
            headers=e.headers,
            json={"submission": uuid4().hex, "kind": "invoice", "orders": [a, b], "buyer": "小明"},
        )

    with ThreadPoolExecutor(2) as workers:
        result = list(workers.map(attempt, [True, False]))
    assert sorted(r.status_code for r in result) == [200, 409]
    if result[0].status_code == 200:
        act(e, i, "reject", e.examiner)
        assert wallet.snapshot(e.db, e.uid)["frozen"] == 0
        j = create(e, "invoice", orders=[a, b], buyer="小明")
    else:
        j = result[1].json()["id"]
    assert view(e, j)["invoice"]["total"] == 30
    act(e, j, "approve", e.examiner)
    act(e, j, "issue", e.settler)
    url = f"/api/service/cases/{j}/invoice"
    assert "小明" in e.client.get(url, headers=e.headers).content.decode()
    assert e.client.get(url, headers=e.support).status_code == 403
    create(e, "invoice", orders=[b], buyer="小王", status=409)
    act(e, j, "red", e.examiner)
    assert "红冲" in e.client.get(url + "?red=true", headers=e.headers).content.decode()
    k = act(e, j, "reissue", buyer="小王")["id"]
    assert view(e, k)["parent_id"] == j
    act(e, j, "reissue", buyer="小王", status=409)


@pytest.mark.parametrize("subscription", [True, False])
def test_dispute_preserves_facts(team, subscription):
    e = team
    pay(e)
    if subscription:
        commerce.confirm(e, commerce.quote(e))
        commerce.bind(e, commerce.active(e)["id"])
    spend(e, "original")
    before = wallet.snapshot(e.db, e.uid)["balance"]
    with e.db._conn() as c:
        original = dict(c.execute("SELECT * FROM usage_logs").fetchone())
    i = create(e, "dispute", request_id="original")
    create(e, "dispute", request_id="original", status=409)
    assert "sk-security" not in str(view(e, i))
    act(e, i, "correct", e.examiner, amount=3, status=409)
    act(e, i, "correct", e.examiner, amount=1.25)
    act(e, i, "correct", e.examiner, amount=1.25, status=409)
    with e.db._conn() as c:
        assert dict(c.execute("SELECT * FROM usage_logs").fetchone()) == original
    assert wallet.snapshot(e.db, e.uid)["balance"] == before + (0 if subscription else 1.25)
    if subscription:
        assert commerce.active(e)["windows"][0]["used"] == 0.75
    else:
        assert call(e, "service/basis")["refundable"] == 19.25


def test_external_complaint_bank_chargeback(team):
    e = team
    no = pay(e)

    def register(kind, ref, **more):
        return create(e, kind, headers=e.aftercare, external=ref, order_no=no, **more)

    d = register("difference", "bank-1", batch="B1", category="amount", difference=-2)
    c = register("complaint", "c-1")
    register("complaint", "c-1", status=409)
    for i in (c, d):
        view(e, i, status=403)
        act(e, i, "claim", e.aftercare)
        act(e, i, "close" if i == c else "explain", e.aftercare)
    assert call(e, "service/cases?staff=true&batch=B1", headers=e.aftercare)["total"] == 1
    assert call(e, "service/basis")["refundable"] == 20
    for ref, action, left in [("dis-1", "win", 20), ("dis-2", "lose", 16)]:
        i = register("chargeback", ref, amount=4)
        assert wallet.snapshot(e.db, e.uid)["frozen"] == 4
        act(e, i, "evidence", e.aftercare)
        act(e, i, action, e.examiner)
        act(e, i, action, e.examiner, status=409)
        assert call(e, "service/basis")["refundable"] == left
        assert wallet.snapshot(e.db, e.uid)["after_sales"] == 0
    assert call(e, "ops/desk/sources?q=" + no, headers=e.aftercare)["total"] == 4
    assert call(e, "ops/desk/sources?q=" + no, headers=e.support)["total"] == 0


def test_unverified_holds_and_customer_supplement(team, officer):
    e = team
    missing = pay(e, 5)
    with e.db._conn() as c:
        c.execute("UPDATE orders SET payment_trade_no=NULL WHERE out_trade_no=?", (missing,))
    assert call(e, "service/basis")["refundable"] == 0
    pay(e)
    i = draft(e, 20)
    assert call(e, "service/cases?state=working")["total"] == 1
    assert "draft" not in str(call(e, "service/cases"))
    hold, _, _ = commerce.reserve(e, "in-flight")
    assert call(e, "service/basis")["refundable"] == 18
    act(e, i, "submit", e.aftercare, status=409)
    wallet.release(e.db, hold)
    act(e, i, "reply", note="补充新说明")
    act(e, i, "submit", e.aftercare, status=409)
    act(e, i, "draft", e.aftercare, amount=20, policy="unused")
    act(e, i, "submit", e.aftercare)
    version = call(e, f"ops/funds/{e.uid}", headers=officer)["version"]
    call(
        e,
        "ops/funds/changes",
        {
            "target_id": e.uid,
            "action": "unfreeze",
            "amount": 10,
            "reason": "禁止解冻售后占用",
            "version": version,
        },
        headers=officer,
        status=409,
    )
    act(e, i, "reject", e.examiner)
    assert call(e, "service/basis")["refundable"] == 20
    j = draft(e, 12)
    act(e, j, "submit", e.aftercare)
    spend(e)
    act(e, j, "reject", e.examiner)
    assert call(e, "service/basis")["refundable"] == 18


def test_partial_refund_rebate_and_failure_retry(team, monkeypatch):
    e = team
    call(e, "admin/checkout/referrals", dict(owner=e.aid, trigger="first_call", rate=10), admin=True)
    assert not call(e, "referrals", admin=True)["rule"]["rate"]
    call(e, "admin/checkout/referrals", dict(owner=0, trigger="registration", rate=5), admin=True)
    with e.db._conn() as c:
        c.execute("UPDATE users SET inviter_id=? WHERE id=?", (e.aid, e.uid))
    pay(e)
    provider = mock.refund_result
    for n in [6, 14]:
        i = draft(e, n)
        act(e, i, "submit", e.aftercare)
        act(e, i, "approve", e.examiner)
        if n == 6:

            def failure(db, line, query):
                return dict(
                    execution=line["execution"],
                    order=line["out_trade_no"],
                    merchant="mock",
                    channel_trade=line["payment_trade_no"],
                    paid=line["paid"],
                    unit="USD",
                    result="failed",
                    receipt="MOCK-RETURN-" + line["execution"],
                )

            monkeypatch.setattr(mock, "refund_result", failure)
            assert act(e, i, "execute", e.settler)["state"] == "failed"
            key = view(e, i)["lines"][0]["execution"]
            monkeypatch.setattr(mock, "refund_result", provider)
        assert act(e, i, "execute", e.settler)["state"] == "refunded"
        if n == 6:
            assert view(e, i)["lines"][0]["execution"] == key
            rebates = call(e, "referrals", admin=True)
            assert rebates["available"] == 1.4
            call(e, "referrals/%d/transfer" % rebates["rebates"][0]["id"], {}, admin=True)
            assert e.db.get_user(e.aid)["balance"] == 1.4
    assert e.db.get_user(e.aid)["balance"] == 0


def test_durable_query_after_local_transaction_failure(team, monkeypatch):
    e = team
    pay(e)
    i = draft(e)
    act(e, i, "submit", e.aftercare)
    act(e, i, "approve", e.examiner)
    original = e.db.apply_credit

    def fail(*args, **kwargs):
        original(*args, **kwargs)
        raise RuntimeError("模拟本地事务失败")

    with monkeypatch.context() as patch:
        patch.setattr(e.db, "apply_credit", fail)
        with pytest.raises(RuntimeError, match="模拟本地事务失败"):
            act(e, i, "execute", e.settler)
    assert wallet.snapshot(e.db, e.uid)["balance"] == 120
    assert view(e, i)["state"] == "processing"
    assert act(e, i, "query", e.settler)["state"] == "refunded"
    assert wallet.snapshot(e.db, e.uid)["balance"] == 114


def test_staff_identity_cannot_read_own_private_timeline(team):
    e = team
    call(
        e,
        f"ops/staff/{e.uid}",
        dict(profiles=["support"], denied=[], revision=0, reason="兼任客服"),
        method="PUT",
        admin=True,
    )
    i = create(e, "ticket")
    act(e, i, "note", e.support, note="仅他人可见")
    assert call(e, "service/cases?staff=true")["total"] == 0
    assert call(e, "ops/desk/sources")["total"] == 0
    call(e, f"service/cases/{i}?staff=true", status=403)
    assert "仅他人可见" not in str(view(e, i))


def test_no_cash_when_gift_only_and_no_external_refund(team, officer):
    e = team
    test_wallet.approve(
        e,
        test_wallet.request_change(
            e, officer, "grant", 5, model="sample", expires_at=int(time.time()) + 3600
        ),
    ).raise_for_status()
    spend(e)
    assert call(e, "service/basis")["gift"] == 3
    i = create(e, "dispute", request_id="use-1")
    act(e, i, "correct", e.examiner, amount=0.01, status=409)
    act(e, i, "reject", e.examiner)
    i = create(e, amount=1)
    act(e, i, "claim", e.aftercare)
    act(e, i, "draft", e.aftercare, amount=1, policy="unused", status=409)
    pay(e)
    i = draft(e, 8)
    e.db.set_setting("payment_providers", [])
    act(e, i, "submit", e.aftercare, status=409)
    assert wallet.snapshot(e.db, e.uid)["frozen"] == 0


def test_notice_is_opt_in_and_only_for_public_committed_replies(team, monkeypatch):
    from core import mailer

    e = team
    messages = []
    monkeypatch.setattr(mailer, "configured", lambda: True)
    monkeypatch.setattr(mailer, "send", lambda to, subject, body, html=None: messages.append((to, subject, body, html)))
    create(e, "ticket", notify=True, status=409)
    e.db.update_user(e.uid, email_verified_at=int(time.time()))
    assert call(e, "service/cases")["can_notify"]
    i = create(e, "ticket", notify=True)
    assert call(e, "service/cases?staff=true", headers=e.support)["items"][0]["primary"] == "claim"
    act(e, i, "claim", e.support)
    act(e, i, "note", e.support, note="内部")
    assert not messages
    act(e, i, "reply", e.support, note="公开回复也不发正文")
    assert len(messages) == 1 and messages[0][0] == "user@example.com"
    assert "公开回复" not in str(messages) and f"/portal#/support?id={i}" in messages[0][2]
    assert f"/portal#/support?id={i}" in messages[0][3]
    e.db.update_user(e.uid, email="changed@example.org")
    act(e, i, "ask", e.support)
    assert len(messages) == 1


def test_classification_is_private_and_preserves_original(team):
    e = team
    i = create(e, category="payment", amount=1)
    act(e, i, "claim", e.aftercare)
    act(e, i, "classify", e.aftercare, topic="model", note="内部分类依据")
    assert view(e, i, e.aftercare)["topic"] == "model"
    assert call(e, "service/cases?staff=true&category=model", headers=e.aftercare)["total"] == 1
    assert view(e, i)["category"] == "payment" and "内部分类依据" not in str(view(e, i))
