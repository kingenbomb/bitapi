"""模拟官方扫码支付、签名回执、并发重放和旧收款记录的兼容性。"""
import base64
from concurrent.futures import ThreadPoolExecutor
import json
import time
from urllib.parse import urlencode

import httpx
import pytest
from cryptography.hazmat.primitives.asymmetric import rsa
from cryptography.hazmat.primitives.ciphers.aead import AESGCM
from cryptography.hazmat.primitives.serialization import Encoding, NoEncryption, PrivateFormat, PublicFormat

from core import orders
from core.user_db import UserDB
from payments import native
from tests.test_commerce import env, shop, call, confirm, quote  # noqa: F401


@pytest.fixture
def pay(shop, monkeypatch):
    e = shop
    private = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    key = private.private_bytes(Encoding.PEM, PrivateFormat.PKCS8, NoEncryption()).decode()
    pub = private.public_key().public_bytes(Encoding.PEM, PublicFormat.SubjectPublicKeyInfo).decode()
    fields = dict(payment_enabled=True, payment_providers=["alipay","wechat"], epay_usd_rate=7,
                  site_url="https://pay.example.org", wechat_api_key="APIv3KEY"*4, wechat_serial="ABCDEF",
                  wechat_app_id="wx101", wechat_merchant_id="203", wechat_key_id="PUB_KEY_ID_123",
                  wechat_private_key=key, wechat_public_key=pub, alipay_app_id="101", alipay_seller_id="201",
                  alipay_private_key=key, alipay_public_key=pub)
    call(e,"admin/settings",fields,method="PATCH",status=403)
    call(e,"admin/settings",fields,method="PATCH",admin=True)
    view = call(e,"admin/settings",admin=True)
    assert key not in str(view) and pub not in str(view) and fields["wechat_api_key"] not in str(view)
    assert view["alipay_private_key_set"] and view["wechat_api_key_set"]
    assert "PRIVATE" not in e.db.get_setting("alipay_private_key")
    e.calls = []
    e.fields = fields
    e.receipt = {}
    e.key = key

    def fake_ali(url, data, **_):
        sig = data.pop("sign")
        native._verify(pub,native._canonical(data),sig)
        biz = json.loads(data["biz_content"])
        e.calls.append(biz)
        value = json.dumps(dict(code="10000",out_trade_no=biz["out_trade_no"],
                                qr_code="https://qr.example.org/demo") | e.receipt)
        raw = '{"'+data["method"].replace(".","_")+'_response":'+value+',"sign":"'+native._sign(key,value.encode())+'"}'
        return httpx.Response(200,text=raw,request=httpx.Request("POST",url))

    def fake_wx(method,url,content,headers,**_):
        e.calls.append(json.loads(content) if content else {})
        raw = json.dumps(e.receipt or {"code_url":"weixin://wxpay/test"}).encode()
        return httpx.Response(200,content=raw,headers=wxsig(e,raw),request=httpx.Request(method,url))

    monkeypatch.setattr(httpx,"post",fake_ali)
    monkeypatch.setattr(httpx,"request",fake_wx)
    return e


def wxsig(e, raw):
    ts = str(int(time.time()))
    return {"Wechatpay-Timestamp":ts, "Wechatpay-Nonce":"demo","Wechatpay-Serial":"PUB_KEY_ID_123",
            "Wechatpay-Signature":native._sign(e.key,(ts+"\ndemo\n").encode()+raw+b"\n")}


def new(e, name):
    before = len(e.calls)
    q = quote(e,name,kind="recharge",version_id=None,amount=10)
    assert q["pay"] == 70 and q["unit"] == "CNY" and len(e.calls) == before
    row = confirm(e,q)
    assert row["qr_code"] and row["qr_code"] == confirm(e,q)["qr_code"]
    assert len(e.calls) == before+1
    return row


def receipt(e,row,**changes):
    if row["provider"] == "wechat":
        return dict(appid="wx101",mchid="203",transaction_id="wx-"+str(row["id"]),trade_state="SUCCESS",
                    trade_type="NATIVE",amount=dict(total=7000,currency="CNY"),out_trade_no=row["out_trade_no"])|changes
    return dict(out_trade_no=row["out_trade_no"],trade_status="TRADE_SUCCESS",seller_id="201",
                trade_no="ali-"+str(row["id"]),app_id="101",total_amount="70.00")|changes


def notice(e,row,**changes):
    item = receipt(e,row,**changes)
    if row["provider"] == "alipay":
        sign=native._sign(e.key,native._canonical(item))
        return {},urlencode(dict(item,sign_type="RSA2",sign=sign)).encode()
    cipher=AESGCM(e.fields["wechat_api_key"].encode()).encrypt(b"123456781234",json.dumps(item).encode(),b"test")
    raw=json.dumps(dict(event_type="TRANSACTION.SUCCESS",resource=dict(algorithm="AEAD_AES_256_GCM",
        nonce="123456781234",associated_data="test",ciphertext=base64.b64encode(cipher).decode()))).encode()
    return wxsig(e,raw),raw


@pytest.mark.parametrize("name",native.CHANNELS)
def test_frozen_price_notify_replay_return_and_parallel_lookup(pay,name):
    e=pay
    row=new(e,name)
    e.db.set_setting("epay_usd_rate",8)
    assert e.db.get_order(row["id"])["pay_amount_cny"]==70
    e.client.get("/pay/return/"+name,params={"out_trade_no":row["out_trade_no"]})
    assert e.db.get_user(e.uid)["balance"]==100
    headers,raw=notice(e,row)
    assert not orders.handle_notify(e.db,name,headers,raw+b"&sign=bad")[0]
    def send(_):
        try:
            return orders.handle_notify(e.db,name,headers,raw)[0]
        finally:
            e.db._conns.close_current()
    with ThreadPoolExecutor(max_workers=3) as pool:
        assert any(pool.map(send,range(3)))
    assert e.client.post("/pay/notify/"+name,headers=headers,content=raw).status_code==(204 if name=="wechat" else 200)
    assert e.db.get_user(e.uid)["balance"]==110
    assert e.db.orders_completed()["received_cny"]==70


@pytest.mark.parametrize("name,bad",[
    ("alipay",dict(seller_id="202")), ("alipay",dict(total_amount="69.99")), ("alipay",dict(total_amount="71")),
    ("alipay",dict(trade_no="")), ("alipay",dict(app_id="other")), ("alipay",dict(out_trade_no="different")),
    ("wechat",dict(mchid="999")), ("wechat",dict(appid="")), ("wechat",dict(transaction_id="")),
    ("wechat",dict(amount=dict(currency="USD",total=7000))), ("wechat",dict(amount=dict(currency="CNY",total=7050)))])
def test_notify_and_query_must_both_match_frozen_order(pay,name,bad):
    e=pay
    row=new(e,name)
    headers,raw=notice(e,row,**bad)
    orders.handle_notify(e.db,name,headers,raw)
    e.receipt=receipt(e,row,**bad)
    call(e,f"checkout/orders/{row['id']}/query",{})
    orders.poll_pending(e.db)
    assert e.db.get_user(e.uid)["balance"]==100
    assert e.db.get_order(row["id"])["status"]=="pending"


@pytest.mark.parametrize("name",native.CHANNELS)
def test_queried_payment_requires_provider_identity_even_after_switch_off(pay,name):
    e=pay
    row=new(e,name)
    e.receipt=receipt(e,row)
    field="mchid" if name=="wechat" else "seller_id"
    del e.receipt[field]
    call(e,f"checkout/orders/{row['id']}/query",{})
    assert e.db.get_user(e.uid)["balance"]==100
    assert call(e,"wallet?view=orders")["items"][0]["resumable"]
    call(e,"admin/settings",{"payment_enabled":False},method="PATCH",admin=True)
    assert not call(e,"wallet?view=orders")["items"][0]["resumable"]
    assert not call(e,"payment/providers")["recharge"]
    call(e,f"checkout/orders/{row['id']}/resume",{},status=409)
    call(e,"orders",dict(amount=5,provider=name),status=400)
    e.receipt=receipt(e,row)
    assert call(e,f"checkout/orders/{row['id']}/query",{})["status"]=="completed"
    assert e.db.get_user(e.uid)["balance"]==110


def test_retired_payment_and_credentials_are_not_available(pay):
    e=pay
    for patch in ({"payment_providers":["baipiao"]},{"epay_usd_rate":0},{"alipay_private_key":"bad"},
                  {"wechat_api_key":"too-short"}):
        call(e,"admin/settings",patch,method="PATCH",admin=True,status=400)
    assert "baipiao" not in call(e,"admin/settings",admin=True)["registered_providers"]
    row=new(e,"alipay")
    headers,body=notice(e,row)
    call(e,"admin/settings",{"payment_providers":["wechat"]},method="PATCH",admin=True)
    assert not orders.handle_notify(e.db,"alipay",headers,body)[0]
    assert e.db.get_user(e.uid)["balance"]==100


def test_old_database_adds_nullable_quote_columns(tmp_path):
    path = str(tmp_path / "legacy.db")
    db = UserDB(path)
    uid = db.create_user("old@gmail.com", "unused", "OLD")
    oid = db.create_order(uid, "old-epay", 5, "epay", expires_at=9999999999, recharge_code="OLD-PAY")
    with db._conn() as conn:
        conn.execute("ALTER TABLE orders DROP COLUMN pay_amount_mao")
        conn.execute("ALTER TABLE orders DROP COLUMN pay_merchant_id")
    migrated = UserDB(path)
    order = migrated.get_order(oid)
    assert order["provider"] == "epay" and order["amount"] == 5
    assert order["pay_amount_mao"] is None and order["pay_merchant_id"] is None
