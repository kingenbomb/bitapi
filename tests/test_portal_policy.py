"""跨入口核对配置的实际消费者。所有外发均用本地替身。"""
import time

from core import auth, delivery, hooks, mailer, privacy, prompt_audit as guard, referrals
from tests.test_commerce import env, shop, call  # noqa: F401


def test_personal_terms_respect_global_switches_and_allow_partial_inheritance(shop, monkeypatch):
    e=shop
    monkeypatch.setattr(hooks,"_HANDLERS",{})
    referrals.register_rewards()
    endpoint="admin/checkout/referrals"
    personal=endpoint+"/users/"+str(e.aid)
    e.db.update_user(e.uid,inviter_id=e.aid)
    default=call(e, endpoint, admin=True)
    row=dict(code="special", amount=3, rate=7, percent=12.5, revision=0)
    call(e, personal, row,method="PUT",status=403)
    assert len(call(e,endpoint+"/users",admin=True)["items"])==2
    for patch in (dict(rate=100.1),dict(percent=-1),dict(amount=0.00001),dict(code="bad!")):
        call(e,personal,row|patch,admin=True,method="PUT",status=422)
    e.db.create_code("RESERVED",0,type="invitation")
    for code in ("RESERVED","au001"):
        call(e,personal,row|dict(code=code),admin=True,method="PUT",status=409)
    saved=call(e,personal,row,admin=True,method="PUT")
    assert call(e,endpoint+"/users?custom_only=true&q=special",admin=True)["total"]==1
    assert call(e,"admin/users?q=special",admin=True)["users"][0]["id"]==e.aid
    user,group=e.billing.resolve_user_by_key("sk-security")
    def charge(key):
        return e.billing.record_usage(user,group,"stub","sample",request_id=key,end_reason="done")
    charge("off")
    assert e.db.get_user(e.aid)["balance"]==0
    assert not call(e,"invite",admin=True)["reward_policy"]["enabled"]
    with e.db._conn() as c:
        assert not referrals.rule(c,e.aid)["rate"]
    base=dict(revision=0,trigger="registration",rate=4,previous_fixed=default["fixed"],
              fixed=dict(enabled=True,amount=1.5,max_invitees=11))
    version=call(e,endpoint+"/defaults",base,method="PUT",admin=True)["id"]
    assert call(e,"invite",admin=True)["reward_policy"]==dict(enabled=True,amount=3,max_invitees=11)
    call(e,endpoint+"/consumption",dict(enabled=True,percent=3,revision=0),method="PUT",admin=True)
    assert charge("custom")==charge("custom")
    assert e.db.get_user(e.aid)["balance"]==0.25
    with e.db._conn() as c:
        assert referrals.rule(c,e.aid)["rate"]==7
    disable=base|dict(revision=version,previous_fixed=base["fixed"],fixed=base["fixed"]|dict(enabled=False),rate=0)
    call(e,endpoint+"/defaults",disable,method="PUT",admin=True)
    call(e,endpoint+"/consumption",dict(enabled=False,percent=3,revision=1),method="PUT",admin=True)
    charge("paused")
    assert e.db.get_user(e.aid)["balance"]==0.25
    assert not call(e,"invite",admin=True)["reward_policy"]["enabled"]
    assert call(e,"referrals",admin=True)["rule"]["rate"]==0
    call(e,personal,dict(revision=saved["revision"]),admin=True,method="PUT")
    assert call(e,endpoint+"/users?custom_only=true",admin=True)["total"] == 0
    assert call(e,"invite",admin=True)["aff_code"]=="AU002"
    with e.db._conn() as c:
        assert not referrals.find_inviter(c,"SPECIAL")


def test_settings_read_does_not_commit_the_callers_transaction(env):
    c = env.db._conn()
    c.execute("BEGIN IMMEDIATE")
    try:
        env.db.set_setting("payment_enabled", False, transaction=c)
        assert env.db.get_setting("payment_enabled") is False
        assert c.in_transaction
    finally:
        c.rollback()
    assert env.db.get_setting("payment_enabled") is None


def test_checkin_and_mail_settings_are_effective(env,monkeypatch):
    e=env
    call(e,"admin/settings",dict(checkin_enabled=False),admin=True,method="PATCH")
    call(e,"checkin",{},status=403)
    assert not call(e,"admin/site",admin=True)["current"]["features"]["checkin"]
    call(e,"admin/settings",dict(checkin_enabled=True),admin=True,method="PATCH")
    call(e,"checkin",{})
    sent=[]
    monkeypatch.setattr(mailer,"send",lambda *args: sent.append(args))
    path="admin/site/mail"
    p=call(e,path,admin=True)["current"]
    p["subjects"]["verify"]="来自 {site}"
    p["bodies"]["verify"]="有效期 {minutes}"
    call(e,path,p,method="PUT",admin=True,status=400)
    p["bodies"]["verify"]="测试 <b>{code}</b> · {minutes}"
    p["reminders"]["login"]=False
    call(e,path,p,method="PUT",admin=True)
    call(e,path,p,method="PUT",admin=True,status=409)
    delivery.deliver(e.db,"login","demo@example.org")
    assert not sent
    call(e,"admin/mail/test",dict(to="demo@example.org",template="verify"),admin=True)
    assert "123456" in sent[0][2] and "&lt;b&gt;" in sent[0][3]
    history=call(e,path+"?kind=test",admin=True)
    assert history["total"]==1 and "demo@example.org" not in str(history["history"])
    call(e,"admin/settings",dict(smtp_host="smtp.example.com",smtp_from="sender@example.com",mail_enabled=True,
         require_invite=False, registration_closed=False),admin=True,method="PATCH")
    monkeypatch.setattr(auth,"generate_email_code",lambda:"524578")
    assert e.client.post("/api/register/code",json=dict(email="newemail@gmail.com")).status_code==200
    assert "524578" in sent[-1][2]


def test_prebilling_guard_failover_events_and_delete_watermark(shop,monkeypatch):
    e=shop
    path="admin/site/prompt-audit"
    call(e,path,status=403)
    policy=call(e,path,admin=True)["current"]
    n=dict(id="first",model="Qwen3Guard",base_url="https://guard.example.org/v1",name="guard",
           api_key="secret-test-only",timeout=1000,limit=2048,enabled=True)
    policy.update(enabled=True,blocking=True,latest=True,nodes=[n,n|dict(id="second")])
    call(e,path,policy,admin=True,method="PUT")
    assert "secret-test-only" not in str(call(e,path,admin=True))
    call(e,path,policy,admin=True,method="PUT",status=409)
    checked=[]
    def model(n,text,timeout):
        checked.append((n["id"],text))
        if n["id"]=="first":
            raise TimeoutError
        return "Safety: Unsafe\nCategories: PII"
    monkeypatch.setattr(guard,"_request",model)
    secret="fixture-sensitive-sample"
    payload=dict(model="sample",messages=[dict(role="user",content="old input"),
        dict(role="assistant",content="prior"),dict(role="user",content=secret)])
    def submit(status):
        r=e.client.post("/v1/chat/completions",json=payload,headers={"Authorization":"Bearer sk-security"})
        assert r.status_code==status,r.text[:150]
    submit(403)
    assert [k for k,_ in checked]==["first","second"]
    assert checked[-1][1]=="prior\n"+secret
    assert e.db.get_user(e.uid)["balance"]==100 and not e.db._conn().execute("SELECT 1 FROM wallet_holds").fetchone()
    listing=call(e,path+f"/events?uid={e.uid}&decision=critical",admin=True)
    assert listing["total"]==1 and secret not in str(listing)
    url=path+"/events/"+str(listing["items"][0]["id"])
    call(e,url,status=403)
    assert call(e,url,admin=True)["prompt"]==checked[-1][1]
    body=dict(filters={"uid":e.uid},ids=[])
    # 浏览器会把顶层 token 识别为登录令牌，预览不能覆盖管理员会话。
    before=e.client.post("/api/"+path+"/delete",json=body,headers={**e.admin,"X-Bitapi-Session":"cookie"})
    assert before.status_code==200 and "set-cookie" not in before.headers
    preview=before.json()
    assert preview["count"]==1
    submit(403)
    call(e,path+"/delete",dict(filters={},ids=[],preview_id=preview["preview_id"]),admin=True,status=409)
    assert call(e,path+"/delete",dict(body,preview_id=preview["preview_id"]),admin=True)["deleted"]==1
    call(e,url,admin=True,status=404)
    assert call(e,path+"/events",admin=True)["total"]==1
    monkeypatch.setattr(guard,"_request",lambda *a:"malformed")
    submit(503)


def test_async_guard_capacity_encryption_zero_retention_and_safe_events(env,monkeypatch):
    e=env
    cfg=guard.DEFAULT | dict(enabled=True, capacity=1,store_pass=True,nodes=[dict(id="guard",model="Test",
        base_url="https://example.org/v1",name="guard",api_key="",timeout=1000,limit=512,enabled=True)])
    guard.save(e.db,e.aid,cfg)
    user=e.db.get_user(e.uid)
    def enqueue():
        guard.check(e.db,user,{"id":e.gid},"model","id",{"prompt":"private-test-input"},"/v1/images/generations")
    enqueue()
    enqueue()
    assert guard.runtime(e.db)["metrics"]["dropped"]==1
    with privacy.vault(e.db) as c:
        assert b"private-test-input" not in c.execute("SELECT payload FROM guard_queue").fetchone()[0]
    monkeypatch.setattr(guard,"_request",lambda *args:"Safety: Safe\nCategories: None")
    assert guard.process(e.db,guard.settings(e.db))
    assert guard.events(e.db,{"decision":"pass"},0)["total"]==1
    enqueue()
    privacy.set_zero(e.db,user,True)
    enqueue()
    assert not guard.process(e.db,guard.settings(e.db))
    with privacy.vault(e.db,True) as c:
        c.execute("UPDATE guard_events SET expires=?", (int(time.time())-1,))
    privacy.maintain(e.db)
    assert guard.events(e.db,{},0)["total"]==0
