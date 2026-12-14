"""Offline npm fixtures. Real Node worker, isolated site, no third-party credentials."""
import base64
from concurrent.futures import ThreadPoolExecutor
import hashlib
import io
import json
from pathlib import Path
import tarfile

import pytest

from adapters.openai_compat import UpstreamError
from core import adapter, channels, magpie, magpie_packages as packages, portal_state, provider_plugins
from tests.test_provider_plugins import gateway, MODEL, API_KEY, CHAT  # noqa: F401

BASE = "/api/admin/plugins/magpie"
PACKAGE = "@magpie-community/opencode-fixture-auth"
VERSION = "1.2.3"
SCRIPT = r"""
import { vendor } from "./vendor.js";
export const DemoPlugin = async ({client}) => ({
  config(cfg) {
    if (process.env.BITAPI_JWT_SECRET || process.permission.has("child") ||
        process.permission.has("fs.write") || process.permission.has("fs.read", "/private/test.db"))
      throw Error("excess permissions");
    cfg.provider.demo = {name:"Test API", api:"BASE_URL", npm:"@ai-sdk/openai-compatible",
      models:{public:{id:"vendor-model"},hidden:{disabled:true}}};
  },
  provider:{id:vendor, async models(provider,{auth}) {
    if (auth.type !== "api") throw Error("missing account");
    const r=await fetch("BASE_URL/models?limit=1",{headers:{"x-api-key":auth.key}});
    if(!r.ok) throw Error("untrusted "+auth.key);
    return {...provider.models,[(await r.json()).data[0].id]:{}};
  }},
  "chat.headers"({model}, output) { output.headers["X-Model"]=model.id; },
  auth: {provider:vendor, methods:[{type:"api",label:"Key"}], async loader(getAuth) {
    const account = await getAuth();
    return {headers:{"X-Model":"overridden"},async fetch(input,init) {
      const headers = new Headers(init.headers);
      if (headers.get("x-model")!=="public" || headers.get("authorization")!=="Bearer "+account.key)
        throw Error("account header mismatch");
      const body=JSON.parse(init.body);
      const text=body.messages[0].content;
      if(input!=="BASE_URL/chat/completions" || body.model!=="vendor-model") return new Response("bad path",{status:400});
      if (text==="invalid") return new Response("untrusted "+account.key,{status:401});
      if (text.startsWith("parallel")) {
        await new Promise(r=>setTimeout(r,12));
        if ((await getAuth()).key!==text) throw Error("mixed keys");
      }
      const usage={prompt_tokens:6,completion_tokens:3,total_tokens:9};
      if(!body.stream) return Response.json({model:"vendor",usage,id:"m",choices:[{
        message:{role:"assistant",content:"handled "+text},finish_reason:"stop",index:0}]});
      if (!body.stream_options?.include_usage) throw Error("missing usage hint");
      const event=(choices,extra)=>"data: "+JSON.stringify({id:"c",model:"vendor",choices,...extra})+"\n\n";
      const data=event([{delta:{content:"fixture"},index:0}])+
        event([{delta:{tool_calls:[{index:0,id:"id",type:"function",function:{name:"demo",arguments:"{}"}}]},index:0}])+
        event([{delta:{},finish_reason:"tool_calls",index:0}])+event([],{usage});
      return new Response(data+(text==="truncate"?"":"data: [DONE]\n\n"),{headers:{"Content-Type":"text/event-stream"}});
    }};
  }}
});
"""


def archive(js, *, version=VERSION, path=None, link=False):
    data = io.BytesIO()
    manifest = {"name": PACKAGE, "version": version, "type": "module",
                "exports": {"./server": {"import": "./src/index.ts"}}, "magpie": {"maxConcurrency": 3},
                "scripts": {"postinstall": "exit 1"}}
    with tarfile.open(fileobj=data, mode="w:gz") as out:
        for name, content in [("package/package.json", json.dumps(manifest)),
                              ("package/src/vendor.ts", 'export const vendor: string = "demo";'),
                              (path or "package/src/index.ts", js)]:
            member = tarfile.TarInfo(name)
            if link and name == path:
                member.type = tarfile.SYMTYPE
                member.linkname = "../../outside"
            member.size = len(content.encode())
            out.addfile(member, io.BytesIO(content.encode()))
    return data.getvalue()


def fixture_source(base_url):
    data = archive(SCRIPT.replace("BASE_URL", base_url))
    url = packages.NPM + PACKAGE + "/-/" + PACKAGE.split("/")[-1] + "-" + VERSION + ".tgz"
    release = {"name": PACKAGE, "version": VERSION, "dist": {"tarball": url, "integrity":
               "sha512-" + base64.b64encode(hashlib.sha512(data).digest()).decode()}}
    return {packages.REGISTRY: json.dumps({"plugins": [
        {"name": "Test API", "providers": ["demo"], "package": PACKAGE, "summary": {"zh": "测试供应商"}},
        {"name": "Middleware", "kind": "middleware", "package": "example"}]}).encode(),
        packages.NPM + PACKAGE.replace("/", "%2f"): json.dumps({"dist-tags": {"latest": VERSION},
        "versions": {VERSION: release}}).encode(), url: data}


@pytest.fixture
def market(gateway, monkeypatch):
    source = fixture_source(gateway.base)
    monkeypatch.setattr(packages, "_last_archive", None)
    monkeypatch.setattr(packages, "_cache", (0, []))
    monkeypatch.setattr(packages, "_download", lambda url, _limit, progress=None: source[url])
    monkeypatch.setenv("BITAPI_JWT_SECRET", "fixture-not-for-the-plugin")
    return gateway


def review(c):
    response = c.post(BASE + "/preview", headers=c.admin, json={"package": PACKAGE})
    assert response.status_code == 200, response.text
    data = response.json()
    return {k: data[k] for k in ("package", "integrity", "previous", "version")} | {"trusted": True}


def install(c):
    response = c.post(BASE + "/install", headers=c.admin, json=review(c))
    assert response.status_code == 200, response.text
    item = response.json()["providers"][0]
    assert item["installed"] and not item["enabled"] and item["package"] == PACKAGE
    assert item["models"] == ["public"] and item["concurrency"] == 3
    api = "/api/admin/plugins/providers/" + item["id"]
    assert c.post(api, json={"action": "enable"}, headers=c.admin).json()["enabled"]
    return item, api


def test_lookup_separates_search_and_installation(market, monkeypatch):
    catalog = market.get(BASE, headers=market.admin).json()
    assert [r["package"] for r in catalog["entries"]] == [PACKAGE]
    assert [(r["package"], r["kind"]) for r in catalog["extensions"]] == [
        ("example", "middleware"), ("magpie-fingerprint-lab", "page")]
    assert catalog["extensions"][1]["page_supported"] and catalog["extensions"][1]["version"] == "0.1.4"
    path = BASE + "/lookup"
    name = "magpie-fingerprint-lab"
    info = {"name":name, "version":VERSION, "magpie":{
        "name":"模型指纹检测", "page":{"file":"page/index.html"},
        "icon":"https://icons.invalid/track.png", "summary":{"zh":"检测模型", "en":"Test"}}}
    requests = []

    def document(url):
        requests.append(url)
        return info

    monkeypatch.setattr(packages, "_document", document)
    assert market.get(path, headers=market.member, params={"package":name}).status_code == 403
    for params in ({"package":"https://example.org/name"}, {"package":"../foo"},
                   {"package":name,"version":"../other"}):
        assert market.get(path, headers=market.admin, params=params).status_code == 400
    assert not requests
    row = market.get(path, headers=market.admin, params={"package":name}).json()
    assert (row["name"], row["version"], row["kind"], row["summary"]) == ("模型指纹检测",VERSION,"page","检测模型")
    assert row["icon"] == "" and not row["providers"]
    assert requests == [packages.NPM + name + "/latest"]
    assert market.post(BASE+"/preview", headers=market.admin, json={"package":name}).status_code == 400
    assert not magpie._store(market.db).exists()
    info.pop("magpie")
    assert packages.lookup(name)["blocked"]
    info["name"] = PACKAGE
    assert packages.lookup(PACKAGE,VERSION)["version"] == VERSION
    assert requests[-1] == packages.NPM + PACKAGE.replace("/", "%2f") + "/" + VERSION
    with pytest.raises(packages.PackageError):
        packages.lookup(PACKAGE,"1.0.0")
    with pytest.raises(packages.PackageError):
        packages.lookup(name)


def test_lookup_falls_back_only_when_npm_is_temporarily_unavailable(monkeypatch):
    base = packages.NPM + "sample-page"
    calls = []
    unavailable = packages._SourceUnavailable("connection closed")
    item = {"name": "sample-page", "version": VERSION, "magpie": {"page": {"file": "index.html"}}}

    def metadata(url):
        calls.append(url)
        if url != base:
            raise unavailable
        return {"dist-tags": {"latest": VERSION}, "versions": {VERSION: item}}

    monkeypatch.setattr(packages, "_document", metadata)
    assert packages.lookup("sample-page")["kind"] == "page"
    assert calls == [base + "/latest", base]
    with pytest.raises(packages.PackageError, match="版本"):
        packages.lookup("sample-page", "1.0.0")
    assert calls[-2:] == [base + "/1.0.0", base]
    unavailable = packages.PackageError("not found")
    calls.clear()
    with pytest.raises(packages.PackageError, match="not found"):
        packages.lookup("sample-page")
    assert calls == [base + "/latest"]


class _Transfer(io.BytesIO):
    def __init__(self, data, span=None):
        if span is None:
            self.status, self.headers = 200, {}
            super().__init__(data)
            return
        start, stop = span[0], min(span[1], len(data))
        self.status = 206
        self.headers = {"Content-Range": f"bytes {start}-{stop - 1}/{len(data)}",
                        "Content-Length": str(stop - start)}
        super().__init__(data[start:stop])


def test_package_download_resumes_range_and_reports_real_bytes(monkeypatch):
    from core import magpie_download as transfer
    body = b"0123456789abcdefg"
    requests = []

    def source(url, span):
        requests.append(span)
        response = _Transfer(body, span)
        if span == (0, 8):
            response.truncate(3)
        return response

    monkeypatch.setattr(transfer, "_PART", 8)
    monkeypatch.setattr(transfer, "_open", source)
    progress = transfer.InstallProgress(PACKAGE, VERSION)
    assert transfer.download(packages.NPM, 50, progress) == body
    assert sorted(requests) == [(0, 8), (3, 8), (8, 16), (16, 17)]
    report = progress.snapshot()
    assert report["received"] == report["total"] == len(body)
    assert report["retries"] == 1


def test_unbounded_stream_limits_and_invalid_content_range(monkeypatch):
    from core import magpie_download as transfer
    progress = transfer.InstallProgress(PACKAGE, VERSION)
    monkeypatch.setattr(transfer, "_open", lambda *_: _Transfer(b"12345"))
    assert transfer.download(packages.NPM, 5, progress) == b"12345"
    assert progress.snapshot()["total"] is None and progress.snapshot()["received"] == 5
    with pytest.raises(packages.PackageError, match="超过大小限制"):
        transfer.download(packages.NPM, 4, progress)
    monkeypatch.setattr(transfer, "_open", lambda *_: _Transfer(b"12345", (1, 3)))
    with pytest.raises(packages.PackageError, match="分段"):
        transfer.download(packages.NPM, 10, progress)


def test_install_progress_and_mirror_fallback(market, monkeypatch):
    from core import magpie_download as transfer
    import threading

    c = market
    req = review(c)
    # Use the exact archive reviewed above, including its tar header timestamp.
    url = packages.NPM + PACKAGE + "/-/" + PACKAGE.split("/")[-1] + "-" + VERSION + ".tgz"
    original = packages._download(url, 12 << 20)
    started, resume = threading.Event(), threading.Event()
    calls = []

    class Pause(_Transfer):
        def read1(self, count):
            if self.tell() == 0:
                return super().read1(20)
            started.set()
            assert resume.wait(8)
            return super().read1(count)

    def get(url, span):
        calls.append(url)
        if url.startswith(packages.MIRROR):
            return _Transfer(b"incorrect archive")
        return Pause(original, span)

    monkeypatch.setattr(packages, "_download", transfer.download)
    monkeypatch.setattr(transfer, "_open", get)
    path = BASE + "/progress"
    assert c.get(path, headers=c.member).status_code == 403
    assert c.get(path, headers=c.admin).json() == {"progress": None}
    with ThreadPoolExecutor(max_workers=1) as worker:
        task = worker.submit(c.post, BASE + "/install", headers=c.admin, json=req | {"mirror": True})
        try:
            assert started.wait(8)
            response = c.get(path, headers=c.admin)
            assert response.headers["cache-control"] == "no-store"
            progress = response.json()["progress"]
            assert progress["stage"] == "download" and progress["source"] == "npm" and progress["fallback"]
            assert progress["received"] == 20 and progress["total"] == len(original)
            assert magpie.installation(c.db, -1) is None
            assert c.get("/api/admin/plugins", headers=c.admin).json()["installation"]["received"] == 20
            assert c.post(BASE + "/install", headers=c.admin, json=req).status_code == 409
        finally:
            resume.set()
        assert task.result().is_success
    assert c.get(path, headers=c.admin).json()["progress"] is None
    assert calls == [url.replace(packages.NPM, packages.MIRROR), url]
    assert c.post(BASE + "/install", headers=c.admin, json=req | {"previous": req["integrity"]}).is_success
    assert len(calls) == 2  # verified retry used no additional download


def test_page_metadata_cannot_start_provider_worker(market, monkeypatch):
    source = fixture_source(market.base)
    key = packages.NPM + PACKAGE.replace("/", "%2f")
    data = json.loads(source[key])
    data["versions"][VERSION]["magpie"] = {"page":{"file":"index.html"}}
    monkeypatch.setattr(packages, "_document", lambda url: data)
    res = market.post(BASE+"/preview",headers=market.admin,json={"package":PACKAGE})
    assert res.status_code == 400 and "运行环境" in res.json()["detail"]
    assert not magpie._store(market.db).exists()


def test_fingerprint_page_lifecycle_and_admin_bridge(market, monkeypatch):
    import httpx
    from core import magpie_pages as pages

    c = market
    name, version = packages.FINGERPRINT, packages.FINGERPRINT_VERSION
    meta = {"name": name, "version": version, "magpie": {
        "page": {"file": "page/index.html", "service": {"port": 3497}}}}
    server = """
import { createServer } from "node:http";
export async function startService() {
  const server=createServer((req,res)=>{
    if (req.headers["x-fplab-key"] !== "private-test" || req.headers.authorization ||
        req.headers.cookie || req.headers["x-csrf-token"] || process.env.BITAPI_JWT_SECRET)
      return res.writeHead(403).end();
    if (req.url === "/api/events")
      return res.writeHead(200,{"content-type":"text/event-stream"}).end("data: ok\\n\\n");
    res.writeHead(200,{"content-type":"application/json"});
    res.end(JSON.stringify({path:req.url,method:req.method,token:"must-not-replace-session"}));
  });
  await new Promise(resolve=>server.listen(0,"127.0.0.1",resolve));
  return {port:server.address().port, role:"primary", key:"private-test", close:()=>server.close()};
}
"""
    data = io.BytesIO()
    files = {"package.json": json.dumps(meta), "lib/server.mjs": server, "lib/engine/index.mjs": "",
             "ui/index.html": "", "ui/style.css": "", "page/index.html": "",
             "ui/app.js": 'import { api } from "./api.js"', "ui/api.js": "export const api = 1"}
    with tarfile.open(fileobj=data, mode="w:gz") as tar:
        for file, content in files.items():
            member = tarfile.TarInfo(name + "/" + file)
            member.size = len(content.encode())
            tar.addfile(member, io.BytesIO(content.encode()))
    digest = "sha512-" + base64.b64encode(hashlib.sha512(data.getvalue()).digest()).decode()
    tarball = f"{packages.NPM}{name}/-/{name}-{version}.tgz"
    meta["dist"] = {"integrity": digest, "tarball": tarball}
    source = {packages.NPM + name + "/latest": json.dumps(meta).encode(),
              packages.NPM + name: json.dumps({"versions": {version: meta}}).encode(), tarball: data.getvalue()}
    monkeypatch.setattr(packages, "_download", lambda url, limit, progress=None: source[url])
    url = BASE + "/fingerprint"
    headers = {**c.admin, "X-Bitapi-Session": "cookie"}
    opts = {"package": name, "version": version}
    state = {"action": "enable", "integrity": digest}
    for path in ("/ui", "/api/bootstrap"):
        assert c.get(url + path, headers=c.member).status_code == 403
        assert c.get(url + path, headers=headers).status_code == 503
    assert c.post(url + "/state", headers=c.member, json=state).status_code == 403
    assert c.post(BASE + "/preview", json=opts, headers=headers).status_code == 400  # digest not pinned
    monkeypatch.setattr(packages, "FINGERPRINT_INTEGRITY", digest)
    row = c.get(BASE + "/lookup", params={"package": name}, headers=headers).json()
    assert row["page_supported"] and not row.get("blocked")
    preview = c.post(BASE + "/preview", json=opts, headers=headers).json()
    assert preview["kind"] == "page" and preview["integrity"] == digest
    payload = {**opts, "integrity": digest, "trusted": False}
    assert c.post(BASE + "/install", json=payload, headers=headers).status_code == 400
    payload["trusted"] = True
    installed = c.post(BASE + "/install", json=payload, headers=headers).json()
    assert not installed["page"]["enabled"] and not installed["providers"]
    assert c.get("/api/admin/plugins", headers=headers).json()["pages"] == [installed["page"]]
    assert c.post(BASE + "/install", json=payload, headers=headers).status_code == 409
    assert c.post(url + "/state", headers=headers, json=state).json()["page"]["running"]
    svc = pages.service(c.db)
    assert httpx.get(svc.base + "ping", trust_env=False).status_code == 403
    assert c.get(url + "/api/bootstrap", headers=c.member).status_code == 403
    assert 'from "fp/api.js"' in c.get(url + "/ui", headers=headers).json()["modules"]["fp/app.js"]
    result = c.patch(url + "/api/settings?group=a", json={}, headers=headers)
    assert result.json() == {"path": "/api/settings?group=a", "method": "PATCH", "token": "must-not-replace-session"}
    assert not result.cookies
    assert c.get(url + "/api/events", headers=headers).text == "data: ok\n\n"
    assert c.post(url + "/state", headers=headers, json={**state, "action": "uninstall"}).status_code == 409
    pages.restore(c.db)
    assert svc.process.poll() is not None and pages.describe(c.db)["running"]
    assert not c.post(url + "/state", headers=headers, json={**state, "action": "disable"}).json()["page"]["enabled"]
    assert c.get(url + "/api/bootstrap", headers=headers).status_code == 503
    (svc.root / "lib/server.mjs").write_text("// changed", encoding="utf-8")
    assert c.post(url + "/state", headers=headers, json=state).status_code == 409
    assert c.post(url + "/state", headers=headers, json={**state, "action": "uninstall"}).json() == {"page": None}
    assert not c.get("/api/admin/plugins", headers=headers).json()["pages"]


def test_market_install_and_lifecycle(market):
    c = market
    for path in ("", "/preview", "/install"):
        method = "GET" if not path else "POST"
        assert c.request(method, BASE + path, headers=c.member, json={}).status_code == 403
    assert len(c.get(BASE, headers=c.admin).json()["entries"]) == 1
    for name in ("..", "file:thing", "https://x", "@magpie-community/../../bad", "not-listed"):
        assert c.post(BASE + "/preview", headers=c.admin, json={"package": name}).status_code == 400
    requested = review(c)
    for invalid in ({"trusted": False}, {"integrity": "a"*95}):
        assert c.post(BASE + "/install", headers=c.admin, json=requested | invalid).status_code in (400, 409)
    assert not magpie._store(c.db).exists()
    item, api = install(c)
    active = c.post(BASE + "/install", headers=c.admin, json=review(c))
    assert active.status_code == 409 and "停用" in active.text
    stale = c.post(BASE + "/install", headers=c.admin, json=requested)
    assert stale.status_code == 409
    assert provider_plugins.PROVIDERS[item["id"]].host.enabled
    models = c.post(api + "/models", json={"base_url": c.base, "api_key": API_KEY}, headers=c.admin)
    assert models.json() == {"models": ["public", "private"]}, models.text
    assert c.post(api + "/models", json={"base_url": c.base + "/wrong", "api_key": API_KEY},
                  headers=c.admin).status_code == 400
    channel = {"name": "mp-test", "models": [MODEL], "type": item["id"],
               "base_url": c.base, "model_map": {MODEL: "public"}}
    result = c.post("/api/admin/channels", json=channel, headers=c.admin)
    assert result.json()["channel"]["key_concurrency"] == 3, result.text
    assert not adapter.model_routes(MODEL)
    path = "/api/admin/channels/mp-test"
    assert c.post(path + "/keys", json={"key": API_KEY}, headers=c.admin).json()["imported"] == 1
    assert c.post(path + "/test", json={"stream": True}, headers=c.admin).json()["ok"]
    assert c.patch(path + "/switch", json={"disabled": False}, headers=c.admin).is_success
    provider_plugins.shutdown()
    portal_state.rebind(c.db)
    channels.reload(c.db)
    assert adapter.model_routes(MODEL) == ["mp-test"]
    reply = c.post("/v1/chat/completions", headers=c.api, json=CHAT)
    assert reply.status_code == 200 and reply.json()["model"] == MODEL
    assert reply.json()["choices"][0]["message"]["content"] == "handled hello"
    reply = c.post("/v1/chat/completions", headers=c.api, json=dict(CHAT, stream=True))
    assert "[DONE]" in reply.text and "tool_calls" in reply.text and "vendor" not in reply.text
    logs = c.db.recent_usage(c.uid)
    assert len(logs) == 2
    assert all((log["channel"], log["input_tokens"], log["output_tokens"], log["token_source"]) ==
               ("mp-test", 6, 3, "upstream") and log["actual_cost"] > 0 for log in logs)
    balance = c.db.get_user(c.uid)["balance"]
    truncated = c.post("/v1/chat/completions", headers=c.api, json={**CHAT, "stream": True,
                       "messages": [{"role": "user", "content": "truncate"}]})
    assert "[DONE]" not in truncated.text and '"finish_reason":"tool_calls"' not in truncated.text
    assert c.db.get_user(c.uid)["balance"] == balance
    assert c.post(api, json={"action": "uninstall"}, headers=c.admin).is_success
    assert not adapter.model_routes(MODEL)
    assert len(c.db.recent_usage(c.uid)) == 3
    assert API_KEY not in str(c.db.list_admin_audit())
    assert PACKAGE in str(c.db.list_admin_audit())
    again, _ = install(c)
    assert again["id"] == item["id"] and adapter.model_routes(MODEL) == ["mp-test"]


def test_worker_account_scope_and_safe_errors(market):
    item, _ = install(market)
    ad = provider_plugins.ProviderAdapter(provider_id=item["id"], name="demo", models=["public"],
                                          base_url=market.base)
    def call(n):
        text = "parallel-" + str(n)
        result = ad.chat({"id": n, "secret": {"api_key": text}}, [{"role": "user", "content": text}])
        return result["raw"]["choices"][0]["message"]["content"]
    with ThreadPoolExecutor(max_workers=8) as executor:
        assert list(executor.map(call, range(16))) == ["handled parallel-" + str(i) for i in range(16)]
    with pytest.raises(UpstreamError) as exc:
        ad.chat({"id": 40, "secret": {"api_key": API_KEY}}, [{"role": "user", "content": "invalid"}])
    assert exc.value.code == 401 and API_KEY not in str(exc.value)
    assert API_KEY not in ad.host.stats()["last_error"]


def test_repair_and_custom_endpoint(market, monkeypatch):
    item, api = install(market)
    assert market.post(api, json={"action":"disable"}, headers=market.admin).is_success
    original = provider_plugins.PROVIDERS[item["id"]]
    original.host.script.unlink()  # The temporary test site lost its installed manifest.
    portal_state.rebind(market.db)
    assert provider_plugins.PROVIDERS[item["id"]].state(market.db)["missing"]
    repaired, _ = install(market)
    assert item["id"] == repaired["id"] and not repaired["missing"]
    # File loss can also happen while the host is still enabled, without a restart.
    active = provider_plugins.PROVIDERS[item["id"]]
    active.host.script.unlink()
    assert active.state(market.db)["missing"]
    recovered, _ = install(market)
    assert recovered["id"] == item["id"] and not active.host.enabled
    assert market.post(api, json={"action":"disable"}, headers=market.admin).is_success
    js = SCRIPT.replace("BASE_URL", market.base).replace('label:"Key"', '''
        label:"Key",prompts:[{type:"text",key:"baseURL",validate:s=>!s.endsWith("/custom")}]
    ''').replace('auth.type !== "api"', '!auth.metadata.baseURL.endsWith("/custom")')
    data = archive(js, version="1.2.4")
    integrity = "sha512-" + base64.b64encode(hashlib.sha512(data).digest()).decode()
    release = packages.Release(PACKAGE, "1.2.4", integrity, "fixture", ())
    monkeypatch.setattr(packages, "release", lambda *_: release)
    monkeypatch.setattr(packages, "_download", lambda *_: data)
    updated, _ = install(market)
    assert updated["version"] == "1.2.4" and updated["id"] == item["id"]
    for suffix, status in [("/custom", 200), ("/wrong", 400)]:
        result = market.post(api+"/models", headers=market.admin,
                             json={"base_url": market.base+suffix, "api_key": API_KEY})
        assert result.status_code == status, result.text


@pytest.mark.parametrize("path,link", [("package/../../escape", False), ("package/src/link", True),
                                         ("package/../file", False), ("package/C:\\outside", False)])
def test_bad_tar_entries(tmp_path, path, link):
    with pytest.raises(packages.PackageError):
        packages._extract(archive("bad", path=path, link=link), Path(tmp_path))


def test_incompatible_or_corrupted_release_keeps_previous(market, monkeypatch):
    item, api = install(market)
    assert market.post(api, json={"action": "disable"}, headers=market.admin).is_success
    for data, expected in [(archive(SCRIPT.replace('type:"api",label', 'type:"oauth",label')), "OAuth"),
                           (archive("export default async()=>({})"), "供应商入口"),
                           (b"wrong integrity", "校验失败")]:
        integrity = "sha512-" + base64.b64encode(hashlib.sha512(data).digest()).decode()
        if data == b"wrong integrity":
            integrity = "sha512-" + "0"*86 + "=="
        release = packages.Release(PACKAGE, VERSION, integrity, "fixture", ())
        monkeypatch.setattr(packages, "release", lambda *_: release)
        monkeypatch.setattr(packages, "_download", lambda *_: data)
        response = market.post(BASE + "/install", headers=market.admin, json=review(market))
        assert response.status_code == 409 and expected in response.text, response.text
        assert provider_plugins.PROVIDERS[item["id"]].integrity == item["integrity"]
    assert market.post(api, json={"action": "enable"}, headers=market.admin).json()["enabled"]
