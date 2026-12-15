"""Offline GitHub archive and metadata fixtures. No GitHub credentials or external server."""
import io
import json
import tarfile

import pytest

from core import magpie, magpie_github as gh, magpie_packages as pkg
from tests.test_magpie import BASE, VERSION, gateway, market  # noqa: F401

REPO = "sample/magpie-example"
SHA = "ab" * 20
URL = "https://github.com/" + REPO
PROVIDER = """
export const plugin = async () => ({
  auth: {provider:"example", methods:[{type:"api"}]},
  config(cfg) {cfg.provider.example = {name:"Example", api:"https://example.test/v1",models:{test:{}}}}
});
"""
TOOL = """export const tools={hello:{execute:async()=> "hello"}};"""


def archive(files, commit=SHA):
    out = io.BytesIO()
    with tarfile.open(fileobj=out, mode="w:gz", format=tarfile.PAX_FORMAT, pax_headers={"comment":commit}) as tar:
        for path, raw in files.items():
            member = tarfile.TarInfo("Magpie-Example-" + SHA + "/" + path)
            member.size = len(raw)
            tar.addfile(member, io.BytesIO(raw))
    return out.getvalue()


def sources(script=PROVIDER, kind="provider"):
    meta = {"providers": {"example": {}}} if kind == "provider" else {"kind":kind}
    info = {"name": "magpie-example", "version": VERSION, "main": "./index.mjs", "magpie":meta}
    raw = json.dumps(info).encode()
    return {"package.json": raw, "index.mjs": script.encode()}


def mock_repo(monkeypatch, files):
    downloads = []

    def fetch(url, limit, progress=None):
        if url == gh._RAW + REPO + "/" + SHA + "/package.json":
            return files["package.json"]
        assert url == gh._CODE + REPO + "/tar.gz/" + SHA
        downloads.append(url)
        return archive(files)

    def header(url):
        assert url == gh._CODE + REPO + "/tar.gz/HEAD"
        return io.BytesIO(archive(files))

    monkeypatch.setattr(pkg, "_download", fetch)
    monkeypatch.setattr(gh.transfer, "_open", header)
    return downloads


def check(c, downloads):
    link = {"source":"github", "q": URL + ".git?tab=readme-ov-file#readme"}
    assert c.get(BASE + "/search", params=link, headers=c.member).status_code == 403
    response = c.get(BASE + "/search", params=link, headers=c.admin)
    assert response.status_code == 200, response.text
    row = response.json()["items"][0]
    assert row["revision"] == SHA and row["package"] == "github:" + REPO
    body = {k:row[k] for k in ("package","revision","version")}
    response = c.post(BASE + "/preview", json=body, headers=c.admin)
    assert response.status_code == 200, response.text
    info = response.json()
    assert info["source"] == "github" and info["repository"] == URL
    assert info["npm_name"] == "magpie-example"
    body.update(integrity=info["integrity"], previous=info["previous"], trusted=True)
    assert c.post(BASE + "/install", json=body, headers=c.member).status_code == 403
    assert c.post(BASE + "/install", json=dict(body, trusted=False), headers=c.admin).status_code == 400
    assert c.post(BASE + "/install", json=dict(body, mirror=True), headers=c.admin).status_code == 409
    assert not downloads
    return body


@pytest.mark.parametrize("mode", ["provider", "tools", "oauth"])
def test_github_install_lifecycle(market, monkeypatch, mode):
    c = market
    files = (sources(TOOL, "tools") if mode == "tools" else
             sources(PROVIDER.replace('type:"api"', 'type:"oauth"') if mode == "oauth" else PROVIDER))
    downloads = mock_repo(monkeypatch, files)
    body = check(c, downloads)
    # Expired preview metadata can be read again at the same immutable commit.
    monkeypatch.setattr(magpie, "_previewed", None)
    response = c.post(BASE + "/install", headers=c.admin, json=body)
    assert response.status_code == 200, response.text
    data = response.json()
    item = data.get("extension") or data["providers"][0]
    assert item["revision"] == SHA and item["installed"] and not item["enabled"]
    assert len(downloads) == 1
    assert (magpie._store(c.db)).is_dir()
    if mode == "provider":
        endpoint = "/api/admin/plugins/providers/" + item["id"]
        assert not data.get("extension")
        assert c.post(endpoint, headers=c.admin, json={"action":"enable"}).json()["enabled"]
        assert c.post(endpoint, headers=c.admin, json={"action":"disable"}).is_success
        assert c.post(endpoint, headers=c.admin, json={"action":"uninstall"}).is_success
        return

    def op(action):
        return c.post(BASE + "/extension", headers=c.admin, json={
            "action":action, "package":body["package"], "integrity":body["integrity"], "data":{"name":"hello"}})

    if mode == "oauth":
        assert "OAuth" in item["pending"] and not data["providers"]
        assert not c.db.get_setting("magpie_packages")
        for action in ("enable", "options", "run"):
            assert op(action).status_code == 409
    else:
        assert op("enable").is_success
        assert op("run").json() == {"result":"hello"}
        assert op("disable").is_success
    assert op("uninstall").json() == {"extension":None}


def test_reject_changed_or_unsafe_github_archive(market, monkeypatch):
    files = sources()
    body = check(market, mock_repo(monkeypatch, files))
    for data in (archive(files, commit="f"*40), archive(dict(files, **{"package.json":b"{}"})),
                 archive(dict(files, **{"../outside":b"x"})), archive(dict(files, **{"node_modules/other":b"x"}))):
        monkeypatch.setattr(pkg, "_download", lambda *args: data)
        assert market.post(BASE + "/install", headers=market.admin, json=body).status_code == 409
    assert not market.db.get_setting("magpie_packages")
    assert not market.db.get_setting("magpie_extensions")


def test_input_only_accepts_repository_references():
    for ref in (REPO, URL+"/", "github:"+REPO, REPO+".git"):
        assert gh.parse(ref) == (REPO, "HEAD")
    assert gh.parse(URL + "/commit/" + SHA) == (REPO,SHA)
    assert gh.parse(URL + "/tree/v1.0") == (REPO,"v1.0")
    assert gh.parse("search term") is None
    for ref in ("https://example.org/" + REPO, "https://github.com@example.org/" + REPO,
                "https://github.com:443/" + REPO, "http://github.com/" + REPO, "owner/..",
                "github:owner/%2f", "x/y/tree/../../other", URL + "/blob/main/file"):
        with pytest.raises(pkg.PackageError):
            gh.parse(ref)
