"""Channel discovery never sends a real key or makes an external request."""
import io
import json
import sqlite3
from contextlib import closing
from unittest.mock import Mock
from urllib.error import HTTPError

import pytest
from fastapi.testclient import TestClient

import config
import server
from core import auth, channels, pool_state, portal_state, public_http
from core.db import DB
from core.user_db import UserDB

URL = "/api/admin/channels"
BASE = "https://api.example.test/v1"
KEY = "fake-channel-test-key"
SOURCE = {"base_url": BASE, "api_key": KEY, "headers": "X-Org=org"}
CHANNEL = {**SOURCE, "name": "sample", "models": ["vendor/model-1"]}


def catalog():
    items = [{"id": name} for name in ("vendor/model-1", "model-2", "model-2", None, "*", "a b", KEY)]
    return io.BytesIO(json.dumps({"data": items}).encode())


@pytest.fixture
def client(tmp_path, monkeypatch):
    old_db = portal_state.USER_DB
    path = str(tmp_path / "channels.db")
    db, accounts = UserDB(path), DB(path)
    with monkeypatch.context() as patch, closing(TestClient(server.app)) as c:
        patch.setattr(config, "JWT_SECRET", "test-secret-12345678901234567890123456")
        patch.setattr(portal_state, "USER_DB", db)
        patch.setattr(pool_state, "DB", accounts)
        c.upstream = Mock(side_effect=lambda *a, **kw: catalog())
        patch.setattr(public_http.opener, "open", c.upstream)
        portal_state.rebind(db)
        channels.reload(db)
        admin = db.create_user("a@example.test", "fixture", "MA1", role="admin")
        user = db.create_user("u@example.test", "fixture", "MU1")
        c.headers["authorization"] = "Bearer " + auth.issue_token(admin, role="admin")
        c.member = {"authorization": "Bearer " + auth.issue_token(user)}
        c.db = db
        try:
            yield c
        finally:
            db._conns.close_all()
            accounts._conns.close_all()
    portal_state.rebind(old_db)
    channels.reload(old_db)
    portal_state.apply_channel_switches()


def test_discover_create_and_refresh(client):
    assert client.post(URL + "/discover", json=SOURCE, headers=client.member).status_code == 403
    client.upstream.assert_not_called()
    result = client.post(URL + "/discover", json={**SOURCE, "base_url": BASE[:-3], "try_v1": True})
    assert result.json() == {"base_url": BASE, "models": ["vendor/model-1", "model-2"]}
    request = client.upstream.call_args.args[0]
    assert request.full_url == BASE + "/models" and request.get_method() == "GET"
    assert request.get_header("Authorization") == "Bearer " + KEY
    assert request.get_header("X-org") == "org"
    assert client.db.list_channels() == [] and not pool_state.DB.stats()

    created = client.post(URL, json=CHANNEL)
    assert created.status_code == 200 and KEY not in created.text
    assert created.json()["channel"]["models"] == CHANNEL["models"]
    assert pool_state.DB.pick_active("sample")["secret"]["api_key"] == KEY
    assert client.post(URL + "/sample/keys", json={"key": KEY}).json()["skipped"] == 1
    assert KEY not in client.get(URL).text
    assert client.post(URL + "/discover", json={"channel": "sample"}).json() == result.json()
    replay = client.upstream.call_args.args[0]
    assert replay.full_url == request.full_url and replay.headers == request.headers
    assert KEY not in str(client.db.list_admin_audit())
    for override in ({"base_url": "https://elsewhere.test"}, {"headers": "X-Org=other"}, {"try_v1": True}):
        assert client.post(URL + "/discover", json={"channel": "sample", **override}).status_code == 400
    assert client.upstream.call_count == 2


def test_media_discovery_respects_account_restrictions(client):
    created = client.post(URL, json={**CHANNEL, "type": "image", "models": ["image-1", "image-1"]})
    assert created.json()["channel"]["models"] == ["image-1"]
    accounts = pool_state.DB
    first = accounts.pick_active("sample")
    accounts.update_account(first["id"], proxy_id=88)
    assert client.post(URL + "/discover", json={"channel": "sample"}).status_code == 400
    client.upstream.assert_not_called()
    client.post(URL + "/sample/keys", json={"key": "second-local-key"}).raise_for_status()
    client.post(URL + "/discover", json={"channel": "sample"}).raise_for_status()
    assert client.upstream.call_args.args[0].get_header("Authorization") == "Bearer second-local-key"


def test_atomic_import(client, monkeypatch):
    assert client.post(URL, json={**CHANNEL, "api_key": "first,second"}).status_code == 400
    monkeypatch.setattr(pool_state.DB, "insert_account", Mock(side_effect=sqlite3.IntegrityError()))
    assert client.post(URL, json=CHANNEL).status_code == 400
    assert not client.db.get_channel("sample") and not channels.is_data_channel("sample")


def test_catalog_failures_and_root_fallback(client):
    for bad in ({"base_url": "https://user:password@example.test"}, {"base_url": BASE + "?key=bad"},
                {"api_key": "one\ntwo"}, {"headers": "Host=private"}, {"headers": "authorization=other"}):
        assert client.post(URL + "/discover", json={**SOURCE, **bad}).status_code == 400
    client.upstream.assert_not_called()
    client.upstream.side_effect = [HTTPError(BASE, 404, "", {}, None), catalog()]
    assert client.post(URL + "/discover", json={"base_url": BASE[:-3], "try_v1": True}).json()["base_url"] == BASE[:-3]
    assert client.upstream.call_args.args[0].get_header("Authorization") is None
    for failure in (HTTPError(BASE, 401, KEY, {}, io.BytesIO(KEY.encode())), TimeoutError(KEY),
                    io.BytesIO(b"<html>"), io.BytesIO(b"x" * (2 * 1024 * 1024 + 1))):
        client.upstream.side_effect = [failure]
        result = client.post(URL + "/discover", json=SOURCE)
        assert result.status_code == 400 and KEY not in result.text
    assert client.db.list_channels() == []
