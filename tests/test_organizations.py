"""团队替代企业。使用临时库、模拟钱包和离线计量。"""
from concurrent.futures import ThreadPoolExecutor

import pytest

from core import auth, subscriptions, wallet
from core.billing import InsufficientBalanceError
from tests import test_commerce as commerce

env, shop, call = commerce.env, commerce.shop, commerce.call


def new_team(e):
    team = call(e, "teams", {"name":"演示团队"})
    return "teams/" + str(team["id"])


def join(e, path):
    uid = e.db.create_user("member@example.com",auth.hash_password("member-pass"),"MM002",group_id=e.gid)
    h = {"Authorization":"Bearer "+auth.issue_token(uid)}
    invite = call(e,path+"/invites",{"kind":"existing","email":"member@example.com","days":1})
    args = {"token":invite["invite_token"]}
    call(e,"teams/join",args,status=409,admin=True)
    assert call(e,"teams/invitation",args,headers=h)["name"]=="演示团队"
    call(e,"teams/join",args,headers=h)
    call(e,"teams/join",args,headers=h,status=409)
    data = call(e,path,headers=h)
    assert "balance" not in data and "invites" not in data
    assert len(data["members"])==1 and data["allocation"]==0
    return uid,h,data["member_id"]


def issue(e,path,h=None):
    return call(e,path+"/keys",{"name":"演示密钥"},headers=h)


def reserve(e,k,rid):
    u,g = e.billing.resolve_user_by_key(k)
    u["_price_quote"] = ("sample",e.gid,e.pricing.resolve("sample"))
    u["_selected_subscription"] = subscriptions.selection(e.db._conn(),u)
    wallet.reserve(e.db,u,g,rid,{"model":"sample"})
    return u,g


def finish(e,ctx,rid):
    e.billing.record_usage(*ctx,"stub","sample",request_id=rid,end_reason="done",
                           upstream_usage={"prompt_tokens":9,"completion_tokens":3,"total_tokens":12})


def test_retired_enterprise_and_owner_actions(shop):
    e = shop
    for path in ("organizations","admin/enterprise"):
        call(e,path,admin=True,status=404)
    assert not e.billing.resolve_user_by_key("hpk_v1.expired")
    t = new_team(e)
    original = call(e,t)
    assert original["balance"]==100 and original["owner"] and original["count"]==1
    call(e,t,admin=True,status=403)
    call(e,t+"/name",{"name":"新的团队"},method="PUT")
    call(e,t+"/name",{"name":"x"*65},method="PUT",status=422)
    call(e,t+"/dissolve",{"name":"演示团队","password":"password"},status=409)
    call(e,t+"/dissolve",{"name":"新的团队","password":"wrong"},status=403)
    assert call(e,t)["name"]=="新的团队"


def test_one_time_registration_link_and_revocation(shop):
    e = shop
    t = new_team(e)
    login = e.client.post("/api/login", headers={"X-BitAPI-Session": "cookie"},
                          json={"email": "user@example.com", "password": "password"})
    assert login.status_code == 200
    session = e.client.cookies["bitapi_session"]
    headers = {"X-BitAPI-Session": "cookie", "X-CSRF-Token": e.client.cookies["bitapi_csrf"]}
    item = call(e,t+"/invites",{"kind":"register","days":7},headers=headers)
    assert e.client.cookies["bitapi_session"] == session
    assert call(e,t,headers=headers)["invites"][0]["status"] == "待接受"
    args={"token":item["invite_token"]}
    assert item["invite_token"] not in str(call(e,t))
    call(e,"teams/join",args,admin=True,status=409)
    uid = e.db.create_user("new@example.com",auth.hash_password("abc123"),"USER33",group_id=e.gid)
    h = {"Authorization":"Bearer "+auth.issue_token(uid)}
    call(e,"teams/join",args,headers=h)
    call(e,"teams/join",args,headers=h,status=409)
    inv = call(e,t+"/invites",{"kind":"existing","email":"admin@example.com"})
    call(e,t+"/invites/"+str(inv["id"])+"/revoke",{})
    call(e,"teams/join",{"token":inv["invite_token"]},admin=True,status=409)
    assert [i["status"] for i in call(e,t)["invites"]]==["已撤销","已接受"]


def test_member_wallet_concurrency_and_attribution(shop):
    e = shop
    t = new_team(e)
    uid,h,mid = join(e,t)
    key = issue(e,t,h)
    second = issue(e,t,h)
    assert call(e,"keys",headers=h)["keys"][0]["team"]=="演示团队"
    catalog = "models?team_key_id="+str(key["id"])
    assert call(e,catalog,headers=h)["seat_id"] is None
    call(e,catalog,status=403)
    assert key["key"] not in str(call(e,t))
    with pytest.raises(InsufficientBalanceError):
        reserve(e,key["key"],"zero")
    path = f"{t}/members/{mid}/allocation"
    call(e,path,{"amount":9},method="PUT",headers=h,status=403)
    call(e,path,{"amount":2},method="PUT")
    def reserve_one(k):
        rid = "rid"+str(k["id"])
        try:
            return reserve(e,k["key"],rid),rid
        except InsufficientBalanceError:
            return None
    with ThreadPoolExecutor(2) as workers:
        winner, = filter(None,workers.map(reserve_one,[key,second]))
    assert call(e,t)["members"][1]["reserved"]==2
    finish(e,*winner)
    finish(e,*winner)
    assert e.db.get_user(e.uid)["balance"]==98 and e.db.get_user(uid)["balance"]==0
    assert call(e,t)["members"][1]["spent"]==2
    with pytest.raises(InsufficientBalanceError):
        reserve(e,key["key"],"spent")
    owner = issue(e,t)
    finish(e,reserve(e,owner["key"],"owner"),"owner")
    finish(e,reserve(e,"sk-security","personal"),"personal")
    stats = call(e,t+"/usage")
    assert stats["total"]["requests"]==2 and stats["total"]["cost"]==4
    assert stats["members"][str(mid)]["cost"]==2
    assert stats["days"][0]["requests"]==2 and stats["models"][0]["name"]=="sample"
    assert call(e,t+"/usage?exclude_owner=true")["total"]["requests"]==1
    assert call(e,t+"/usage",headers=h)["total"]["requests"]==1


def test_removal_during_call_and_stale_identity(shop):
    e = shop
    t = new_team(e)
    uid,h,mid = join(e,t)
    key = issue(e,t,h)
    call(e,f"{t}/members/{mid}/allocation",{"amount":10},method="PUT")
    ctx=reserve(e,key["key"],"before")
    call(e,f"{new_team(e)}/members/{mid}/remove",{},status=409)
    call(e,f"{t}/members/{call(e,t)['member_id']}/remove",{},status=409)
    call(e,f"{t}/members/{mid}/remove",{})
    assert not e.billing.resolve_user_by_key(key["key"])
    call(e,"keys/"+str(key["id"]),{"status":"active"},method="PATCH",headers=h,status=409)
    with pytest.raises(wallet.Conflict):
        wallet.reserve(e.db,*ctx,"late",{"model":"sample"})
    finish(e,ctx,"before")
    assert call(e,t+"/usage")["total"]["cost"]==2
    assert e.db.get_user(e.uid)["balance"]==98 and e.db.get_user(uid)["balance"]==0


def test_seat_is_named_and_dissolution_preserves_personal_history(shop):
    e = shop
    t = new_team(e)
    uid,h,mid = join(e,t)
    key=issue(e,t,h)
    commerce.confirm(e,commerce.quote(e))
    personal=commerce.active(e)
    commerce.bind(e,personal["id"])
    assert call(e,"subscriptions?team_options=true")["recipients"][0]["id"]==mid
    assert call(e,"subscriptions?team_options=true",headers=h)["recipients"]==[]
    q=commerce.quote(e,seat_member_id=mid)
    order=commerce.confirm(e,q)
    assert q["seat_user_id"]==order["seat_user_id"]==uid
    assert call(e,"subscriptions?team_options=true")["recipients"]==[]
    assert call(e,t)["members"][1]["seat"]["id"]==order["subscription_id"]
    assert call(e,"ops/commerce?view=orders&number="+order["out_trade_no"],admin=True)["items"][0]["seat_user_id"]==uid
    assert commerce.confirm(e,q)["id"]==order["id"]
    assert e.db.get_user(e.uid)["balance"]==80
    seat=call(e,"subscriptions",headers=h)["items"][0]
    assert personal["id"]!=seat["id"] and order["subscription_id"]==seat["id"]
    assert call(e,"models?team_key_id="+str(key["id"]),headers=h)["seat_id"]==seat["id"]
    call(e,"keys/"+str(key["id"])+"/subscription",dict(subscription_id=seat["id"]),
         headers=h,method="PUT",status=409)
    finish(e,reserve(e,key["key"],"seat"),"seat")
    assert e.db.get_user(e.uid)["balance"]==80 and e.db.get_user(uid)["balance"]==0
    with pytest.raises(InsufficientBalanceError):
        reserve(e,key["key"],"exhausted")
    inv=call(e,t+"/invites",{"kind":"existing","email":"admin@example.com"})
    call(e,t+"/dissolve",dict(name="演示团队",password="member-pass"),headers=h,status=403)
    call(e,t+"/dissolve",dict(name="演示团队",password="password"))
    assert call(e,"teams")["items"]==[] and call(e,"teams",headers=h)["items"]==[]
    call(e,"teams/join",{"token":inv["invite_token"]},admin=True,status=409)
    assert not e.billing.resolve_user_by_key(key["key"])
    assert call(e,"subscriptions",headers=h)["items"][0]["id"]==seat["id"]
    assert commerce.active(e)["id"]==personal["id"] and e.billing.resolve_user_by_key("sk-security")


def test_member_left_before_confirmation_is_never_charged(shop):
    e=shop
    t=new_team(e)
    _,_,mid=join(e,t)
    q=commerce.quote(e,seat_member_id=mid)
    call(e,f"{t}/members/{mid}/remove",{})
    commerce.confirm(e,q,status=409)
    assert e.db.get_user(e.uid)["balance"]==100
    assert not e.db._conn().execute("SELECT * FROM team_seats").fetchall()
