"""Real worker, stub OAuth and loopback upstream. No real accounts or plugin downloads."""
from concurrent.futures import ThreadPoolExecutor
import time

import pytest

from core import adapter, channels, magpie, pool_state, portal_state, provider_plugins
from core.db import DB
from core.pool import Pool
from tests.test_magpie_github import BASE, PROVIDER, gateway, market, mock_repo, sources, check  # noqa: F401
from tests.test_provider_plugins import API_KEY, MODEL

CONNECT = BASE + "/connect"
DONE = CONNECT + "/finish"
REDIRECT = "http://127.0.0.1:12345/oauth/callback"
CALLBACK = REDIRECT + "?state=mock-state&code=test-code"
AUTH = """
import { writeFileSync, readFileSync } from 'node:fs';
import { homedir } from 'node:os';
import { join } from 'node:path';
const credentials = ()=>({type:"success", access:"new-private-value",refresh:"private-renewal",
                            expires:Date.now()+20000,metadata:{scope:"user"}});
export default async ({client})=>({
  config(cfg) {
    cfg.provider.example={name:"Demo Cloud",api:"BASE_URL",npm:"@ai-sdk/anthropic",models:{}};
  },
  provider:{id:"example",async models(provider,{auth}){
    if(auth.metadata.scope!=="user") throw Error("missing scope");
    return {"MODEL_NAME":{},disabled:{disabled:true},wrong:{provider:{npm:"unsupported"}}}
  }},
  auth:{provider:"example",refreshLead:30000,
    methods:[
      {type:"oauth",label:"网页授权",prompts:[{type:"text",key:"optional",message:"可选项"}],
       async authorize(values) {
         if(values.optional!=="") throw Error("missing prompt");
         return {method:"auto",url:"https://example.test/login?state=mock-state&redirect_uri=REDIRECT&code_challenge_method=S256&code_challenge=abc",
           callback:async code=>code==="test-code"?credentials():{type:"failed"}}
       }},
      {type:"oauth",label:"设备码",async authorize(){
        return {method:"auto",url:"https://example.test/device",instructions:"ABCD",
          callback:async ()=>{await new Promise(r=>setTimeout(r,80));return credentials()}}
      }},
      {type:"api",authorize(){throw Error("desktop only")}},
      {type:"oauth",label:"授权码",async authorize(){
        return {method:"code",url:"https://example.test/authorize",
          callback:async code=>code==="approved"?credentials():{type:"failed"}}
      }},
      {type:"oauth",label:"bad",async authorize(){
        return {method:"auto",url:"javascript:alert(1)",callback:credentials}
      }}
    ],
    async refresh(auth) {
      if(auth.refresh!=="private-renewal")throw Error("wrong refresh");
      const path=join(homedir(),"renewal");
      writeFileSync(path,"1",{flag:"wx"});
      return {access:"renewed-private-value",expires:Date.now()+3600000};
    },
    async loader(get) {
      const data=await get();
      if(data.access!=="renewed-private-value"||data.metadata.scope!=="user")throw Error("wrong account");
      return {async fetch(input,init){
        if (!input.endsWith("/messages")||!init.headers["anthropic-version"])throw Error("wrong request");
        return fetch(input, {...init,headers:{"x-api-key":"MOCK_KEY"}});
      }}
    }
  }
});
"""


@pytest.fixture
def site(market, monkeypatch):
    # Live deployments use a single SQLite file for channels and accounts.
    accounts = DB(market.db.path)
    monkeypatch.setattr(pool_state, "DB", accounts)
    monkeypatch.setattr(pool_state, "POOL", Pool(accounts))
    yield market
    accounts._conns.close_all()


def setup_provider(c, monkeypatch, script=AUTH):
    source = (script.replace("BASE_URL",c.base).replace("MODEL_NAME",MODEL)
              .replace("REDIRECT", REDIRECT).replace("MOCK_KEY", API_KEY))
    payload = check(c, mock_repo(monkeypatch, sources(source)))
    result = c.post(BASE+"/install",headers=c.admin,json=payload)
    assert result.is_success, result.text
    plugin = result.json()["providers"][0]
    args = {"provider":plugin["id"],"integrity":plugin["integrity"],"method":0}
    assert c.post(CONNECT,headers=c.admin,json=args).status_code == 400
    assert c.post("/api/admin/plugins/providers/"+plugin["id"],headers=c.admin,json={"action":"enable"}).is_success
    return plugin, args


def test_remote_redirect_messages_and_renewal(site,monkeypatch):
    c=site
    plugin, args = setup_provider(c,monkeypatch)
    assert [m["id"] for m in plugin["methods"]] == [0,1,3,4]
    assert c.post(CONNECT,headers=c.member,json=args).status_code == 403
    unsafe = c.post(CONNECT,headers=c.admin,json={**args,"method":4})
    assert unsafe.status_code == 400 and "HTTPS" in unsafe.text
    for invalid in (CALLBACK.replace("mock-state","x"),CALLBACK.replace("12345","12344"),
                    "test-code",CALLBACK+"&code=duplicate"):
        start=c.post(CONNECT,headers=c.admin,json=args)
        assert start.is_success, start.text
        assert start.json()["mode"]=="redirect"
        finish={"session":start.json()["session"],"code":invalid}
        rejected = c.post(DONE,headers=c.admin,json=finish)
        assert rejected.status_code == 400 and "不匹配" in rejected.text and "test-code" not in rejected.text
        assert c.post(DONE,headers=c.admin,json=dict(finish,code=CALLBACK)).status_code == 400
        assert not c.db.list_channels()
    start=c.post(CONNECT,headers=c.admin,json=args).json()
    finish={"session":start["session"],"code":CALLBACK}
    assert c.post(DONE,headers=c.member,json=finish).status_code==403
    response=c.post(DONE,headers=c.admin,json=finish)
    assert response.is_success, response.text
    data=response.json()
    assert data["mode"]=="connected" and data["models"]==[MODEL] and data["provider"]["channels"][0]["connection"]
    assert not adapter.model_routes(MODEL) and c.post(DONE,headers=c.admin,json=finish).status_code==400
    name=data["channel"]
    account=pool_state.DB.list_accounts(name)[0]
    assert account["account_type"]=="oauth" and not account.get("token")
    for v in ("private-renewal","new-private-value","test-code",start["session"]):
        assert v not in response.text+str(account)+str(c.db.list_admin_audit())
    ad=adapter.get_adapter(name)
    def chat(_):
        return ad.chat(account,[{"role":"user","content":"hello"}],model=MODEL)["raw"]
    with ThreadPoolExecutor(max_workers=4) as executor:
        for reply in executor.map(chat,range(4)):
            assert reply["choices"][0]["message"]["content"]=="hello"
            assert reply["usage"]["prompt_tokens"] == 22
    assert pool_state.DB.get_account(account["id"])["secret"] != account["secret"]
    provider_plugins.shutdown()
    portal_state.rebind(c.db)
    channels.reload(c.db)
    path="/api/admin/channels/"+name
    stream=c.post(path+"/test",headers=c.admin,json={"stream":True,"model":MODEL,"prompt":"ok"})
    assert stream.json()["ok"] and stream.json()["reply"]=="ok",stream.text
    assert not adapter.model_routes(MODEL)
    assert c.patch(path+"/switch",json={"disabled":False},headers=c.admin).is_success
    assert c.post(CONNECT,headers=c.admin,json={**args,"channel":name}).status_code==400
    assert c.patch(path+"/switch",json={"disabled":True},headers=c.admin).is_success
    begin=c.post(CONNECT,headers=c.admin,json={**args,"channel":name,"method":3}).json()
    assert begin["mode"]=="code"
    result=c.post(DONE,headers=c.admin,json={"session":begin["session"],"code":"approved"})
    assert result.json()["channel"]==name and pool_state.DB.count_accounts(name)==1


def test_device_login_cancel_and_disable(site,monkeypatch):
    c=site
    plugin, args=setup_provider(c,monkeypatch)
    for action in ("cancel","finish","disable"):
        start=c.post(CONNECT,headers=c.admin,json=dict(args,method=1)).json()
        assert start["mode"]=="auto" and start["instructions"]=="ABCD"
        session=start["session"]
        headers={**c.admin,"x-magpie-login":session}
        if action=="finish":
            for _ in range(25):
                data=c.get(CONNECT,headers=headers)
                assert data.headers["cache-control"]=="no-store"
                if data.json()["ready"]:
                    break
                time.sleep(0.025)
            assert data.json()["ready"]
        if action=="disable":
            assert c.post("/api/admin/plugins/providers/"+plugin["id"],headers=c.admin,json={"action":"disable"}).is_success
        else:
            result=c.post(DONE,headers=c.admin,json={"session":session,"cancel":action=="cancel"})
            assert result.json()["mode"]==("cancelled" if action=="cancel" else "connected")
        assert c.get(CONNECT,headers=headers).status_code==400
    assert len(c.db.list_channels())==1


@pytest.mark.parametrize("direct", [True,False])
def test_no_auth_and_direct(site,monkeypatch,direct):
    script = PROVIDER if direct else PROVIDER.replace('auth: {provider:"example", methods:[{type:"api"}]}',
                                                       'provider:{id:"example"}')
    plugin,args=setup_provider(site,monkeypatch,script)
    assert plugin["methods"][0]["type"] == ("api" if direct else "none")
    if direct:
        missing = site.post(CONNECT,headers=site.admin,json=args)
        assert missing.status_code == 400 and "API Key" in missing.text
        args["key"]="private-key"
    response=site.post(CONNECT,headers=site.admin,json=args)
    assert response.json()["mode"]=="connected" and "private-key" not in response.text
    assert not adapter.model_routes("test")


def test_recheck_pending_github_bundle_without_reinstall(site, monkeypatch):
    downloads = mock_repo(monkeypatch, sources(AUTH.replace("BASE_URL", site.base)))
    body = check(site, downloads)
    with monkeypatch.context() as old:
        def unsupported(root):
            raise magpie.UnsupportedProvider("OAuth pending")
        old.setattr(magpie, "_inspect", unsupported)
        installed = site.post(BASE+"/install", headers=site.admin, json=body)
    assert installed.json()["extension"]["pending"]
    args = {key:body[key] for key in ("package","integrity")}
    path = BASE+"/recheck"
    assert site.post(path,headers=site.member,json=args).status_code == 403
    assert site.post(path,headers=site.admin,json=dict(args,integrity="a"*95)).status_code == 409
    response = site.post(path,headers=site.admin,json=args)
    provider = response.json()["providers"][0]
    assert provider["methods"][0]["type"] == "oauth" and not provider["enabled"]
    assert not site.db.get_setting("magpie_extensions") and len(downloads) == 1
    assert site.post(path,headers=site.admin,json=args).status_code == 409


def test_connect_is_bound_to_session_and_rolls_back(site, monkeypatch):
    from core import auth
    _,args=setup_provider(site,monkeypatch)
    login=site.post(CONNECT,headers=site.admin,json=dict(args,method=3)).json()
    uid=site.db.get_user_by_email("admin@example.com")["id"]
    other={"Authorization":"Bearer "+auth.issue_token(uid,role="admin",ttl=800)}
    finish={"session":login["session"],"code":"approved"}
    assert site.post(DONE,headers=other,json=finish).status_code==400
    def reject(*a,**kw):
        raise magpie.PackageError("simulated insert error")
    monkeypatch.setattr(pool_state.DB,"insert_account",reject)
    response=site.post(DONE,headers=site.admin,json=finish)
    assert response.status_code==400 and "simulated insert" in response.text
    assert not site.db.list_channels() and not pool_state.DB.count_accounts()
    assert not site.db.get_setting("disabled_channels")
