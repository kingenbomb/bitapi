"""Offline registry + package archives, real workers, in-process portal and loopback upstream."""
import base64
import hashlib
import io
import json
import tarfile
from urllib.parse import parse_qs, urlsplit

import pytest

from core import magpie_discovery as discovery, magpie_extensions as extensions, magpie_packages as pkg
from tests.test_magpie import BASE, VERSION, gateway, market  # noqa: F401
from tests.test_provider_plugins import CHAT, MODEL, connect

DIST = "https://raw.githubusercontent.com/magpie-community/plugins/dist/"
CUSTOM = "https://raw.githubusercontent.com/sample/market/main/registry.json"
SCRIPTS = {
    "agent": """
        export const agent={id:"app",config:"config.json",model:"model",prefix:"openai/"};
        export function connect({gateway}) {return {base:gateway.v1,key:gateway.key}}
    """,
    "middleware": """
        export function onRequest(body,ctx) {
            ctx.state.original=body.model;
            body.model=ctx.options.model;
        }
        export function onResponse(body,ctx) {body.model=ctx.state.original}
        export function onEvent(body,ctx) {body.model=ctx.state.original}
    """,
    "tools": """
        export const tool={double:{args:{type:"object",required:["n"],properties:{n:{type:"number"}}},
            execute:async ({n})=>2*n}};
    """,
    "page": '<p>Usage report</p><script src="_magpie/bridge.js"></script>',
}


def bundle(name, kind):
    meta = {"kind": kind}
    if kind == "page":
        meta.update(page={"file": "index.html"}, permissions=["usage:summary"])
    manifest = {"name": name, "version": VERSION, "type": "module", "magpie": meta}
    buf = io.BytesIO()
    path = "index.html" if kind == "page" else "index.js"
    with tarfile.open(mode="w:gz", fileobj=buf) as tf:
        for file, content in {"package.json": json.dumps(manifest), path: SCRIPTS[kind]}.items():
            member = tarfile.TarInfo("package/" + file)
            member.size = len(content.encode())
            tf.addfile(member, io.BytesIO(content.encode()))
    data = buf.getvalue()
    integrity = "sha512-" + base64.b64encode(hashlib.sha512(data).digest()).decode()
    return data, manifest, integrity


@pytest.fixture
def registry(market, monkeypatch):
    entries, dist, store = [], {}, {}
    for kind in SCRIPTS:
        name = "@magpie-community/fixture-" + kind
        data, manifest, digest = bundle(name, kind)
        path = f"tgz/magpie-community-fixture-{kind}-{VERSION}.tgz"
        store[DIST + path] = data
        entries.append({"package": name, "kind": kind})
        dist[name] = {"latest": VERSION, "versions": {VERSION: {
            "file": path, "manifest": manifest, "integrity": digest}}}
    store[DIST + "index.json"] = json.dumps({"packages": dist}).encode()
    store[pkg.REGISTRY] = json.dumps({"plugins": entries}).encode()
    custom = "magpie-other"
    data, manifest, digest = bundle(custom, "agent")
    tar = pkg.NPM + custom + "/-/" + custom + "-" + VERSION + ".tgz"
    store[tar] = data
    store[pkg.NPM + custom] = json.dumps({"dist-tags": {"latest": VERSION}, "versions": {
        VERSION: dict(manifest, dist={"tarball": tar, "integrity": digest})}}).encode()
    store[CUSTOM] = json.dumps({"plugins": [{"package": custom, "kind": "agent"},
        {"package": entries[0]["package"], "kind": "tools"}]}).encode()

    def fetch(url, limit, progress=None):
        if url.startswith(pkg.NPM + "-/v1/search?"):
            offset = parse_qs(urlsplit(url).query)["from"][0]
            return json.dumps({"objects": [{"package": {"name": "magpie-search-" + offset}}],
                               "total": 120}).encode()
        if url.startswith("https://api.github.com/search/repositories?"):
            return b'{"items":[{"full_name":"test/repository"},{"full_name":"test/fork","fork":true}]}'
        if url not in store:
            raise pkg.PackageError("missing")
        return store[url]

    monkeypatch.setattr(pkg, "_download", fetch)
    monkeypatch.setattr(pkg, "bun", lambda: None)
    monkeypatch.setattr(discovery, "_dist", (0, {}))
    monkeypatch.setattr(discovery, "_custom", {})
    discovery._cached.cache_clear()
    yield market
    discovery._cached.cache_clear()


def test_registry_search_pagination_and_approval(registry):
    c = registry
    sources, search = BASE + "/sources", BASE + "/search"
    assert c.get(search, params={"source": "github"}, headers=c.member).status_code == 403
    assert c.post(sources, json={"urls": []}, headers=c.member).status_code == 403
    assert c.post(sources, json={"urls": ["https://localhost/market.json"]}, headers=c.admin).status_code == 400
    assert c.post(sources, json={"urls": [CUSTOM, CUSTOM]}, headers=c.admin).json()["sources"] == [CUSTOM]
    rows = c.get(BASE, headers=c.admin).json()["extensions"]
    assert len(rows) == 6 and rows[0]["kind"] == "agent"
    for page, offset in [(1, "0"), (2, "60")]:
        result = c.get(search, params={"q": "sample", "source": "npm", "page": page}, headers=c.admin).json()
        assert [row["package"] for row in result["items"]] == ["magpie-search-" + offset]
        assert result["items"][0]["blocked"] and result["more"] == (page == 1)
    github = c.get(search, params={"source": "github"}, headers=c.admin).json()["items"]
    assert len(github) == 1 and github[0]["repository"] == "https://github.com/test/repository"
    assert github[0]["package"] == "github:test/repository" and github[0]["kind"] == "github"
    # A search hit can now be reviewed, but cannot be installed without a pinned commit and consent.
    body = {"package": github[0]["package"], "integrity": "x"*95, "version": VERSION, "trusted": True}
    assert c.post(BASE + "/install", headers=c.admin, json=body).status_code == 409
    assert not c.db.get_setting("magpie_packages")
    body = {"package": "magpie-other"}
    preview = c.post(BASE + "/preview", headers=c.admin, json=body).json()
    assert preview["source"] == "npm"
    assert c.post(sources, json={"urls": []}, headers=c.admin).is_success
    body.update(version=VERSION, trusted=True, integrity=preview["integrity"])
    assert c.post(BASE + "/install", headers=c.admin, json=body).status_code == 409


@pytest.mark.parametrize("kind", SCRIPTS)
def test_extension_install_enable_run_disable(registry, kind, monkeypatch):
    c = registry
    name = "@magpie-community/fixture-" + kind
    body = {"package": name}
    info = c.post(BASE + "/preview", json=body, headers=c.admin).json()
    assert info["kind"] == kind and info["source"] == "community"
    body["integrity"] = info["integrity"]
    installed = c.post(BASE + "/install", json=dict(body, version=VERSION, trusted=True), headers=c.admin)
    assert installed.is_success, installed.text
    assert not installed.json()["extension"]["enabled"]

    def op(action, data=None, *, gateway=False, status=200, headers=None):
        result = c.post(BASE + "/extension", json=dict(body, action=action, data=data or {}, gateway=gateway),
                        headers=headers or c.admin)
        assert result.status_code == status, result.text
        return result.json()

    op("run", status=409)
    op("enable", headers=c.member, status=403)
    assert op("enable")["extension"]["enabled"]
    op("uninstall", status=409)
    if kind == "tools":
        assert op("run", {"name": "double", "arguments": {"n": 12}})["result"] == 24
        op("run", {"name": "double", "arguments": {"n": "no"}}, status=409)
    elif kind == "agent":
        result = op("run", {"url": "https://example.test/v1", "model": "demo"})["result"]
        assert result["keys"] == {"base": "https://example.test/v1", "model": "openai/demo",
                                  "key": "$" + "{BITAPI_API_KEY}"}
    elif kind == "page":
        document = op("run")["result"]["document"]
        assert "Usage report" in document and "connect-src 'none'" in document
    else:
        connect(c)
        chat = dict(CHAT, model="virtual-model")
        op("options", {"model": MODEL})
        assert op("run", {"body": chat})["result"]["body"]["model"] == MODEL
        assert not extensions.before_chat(chat.copy())
        op("options", {"model": MODEL}, gateway=True)
        extensions.restore(c.db)
        with monkeypatch.context() as patch:
            import server
            patch.setattr(server.BILLING, "check_model_allowed", lambda group, model, key: model != MODEL)
            assert c.post("/v1/chat/completions", json=chat, headers=c.api).status_code == 403
            assert not c.upstream.requests
        response = c.post("/v1/chat/completions", json=chat, headers=c.api)
        assert response.status_code == 200, response.text
        assert response.json()["model"] == chat["model"]
        assert c.upstream.requests[0][0]["model"] == "private"
        streamed = c.post("/v1/chat/completions", json=dict(chat, stream=True), headers=c.api)
        assert "virtual-model" in streamed.text and "data: [DONE]" in streamed.text
    op("disable")
    assert not extensions.before_chat({})
    op("run", status=409)
    assert op("uninstall")["extension"] is None


def test_page_summary_includes_cache_and_preserves_old_logs(market):
    from core.magpie_documents import _summary

    db = market.db
    for days, snap in [(0, {"total_ctx": 10, "cache_read_tokens": 7}), (1, None),
                       (7, {"end_reason": "error"}), (30, None)]:
        row = db.add_usage(market.uid, model="demo", channel="fixture", input_tokens=3,
                           output_tokens=2, pricing_snapshot=snap)
        with db._conn() as conn:
            conn.execute("UPDATE usage_logs SET created_at=created_at-? WHERE id=?", (days * 86400, row))
    stats = _summary(db)
    assert stats["today"]["input"] == 10 and stats["today"]["cacheRead"] == 7
    assert stats["7d"]["input"] == 13 and stats["7d"]["calls"] == 2
    assert stats["30d"]["models"][0]["input"] == 16 and stats["30d"]["errors"] == 1
    assert stats["30d"]["calls"] == 3


def test_page_capability_limits():
    for meta in [{"page": {"file": "index.html", "service": {"main": "service.js"}}},
                 {"page": {"file": "index.html"}, "permissions": ["accounts:read"]}]:
        with pytest.raises(pkg.PackageError):
            pkg.extension_manifest({"magpie": meta}, "page")
