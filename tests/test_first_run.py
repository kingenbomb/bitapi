"""First boot is independent of email delivery and can only create one admin."""
from concurrent.futures import ThreadPoolExecutor
import json
from pathlib import Path
import re

import pytest
from fastapi.testclient import TestClient

import config
import server
from core import auth, first_run, portal_state, preflight
from core.user_db import UserDB
from routers import portal


@pytest.fixture
def site(tmp_path, monkeypatch):
    for name in ("AUTO_SETUP", "ADMIN_EMAIL", "ADMIN_PASSWORD", "ALLOW_DEFAULT_SECRETS"):
        for prefix in ("", "BITAPI_", "POOLGATE_"):
            monkeypatch.delenv(prefix + name, raising=False)
    for name, value in preflight.DEFAULTS.items():
        monkeypatch.setattr(config, name.removeprefix("BITAPI_"), value)
    monkeypatch.setattr(config, "HOST", "0.0.0.0")
    monkeypatch.setattr(config, "SMTP_HOST", "")
    monkeypatch.setattr(config, "DB_PATH", str(tmp_path / "site.db"))
    monkeypatch.setattr(server.app.state, "setup_code", None, raising=False)
    old = portal_state.USER_DB
    db = UserDB(config.DB_PATH)
    monkeypatch.setattr(portal_state, "USER_DB", db)
    monkeypatch.setattr(portal, "USER_DB", db)
    portal_state.rebind(db)
    try:
        yield db, portal_state.ensure_default_group()["id"]
    finally:
        portal_state.rebind(old)
        db._conns.close_all()


def test_automatic_password_and_keys_survive_restart(site, monkeypatch, capsys):
    db, gid = site
    monkeypatch.setenv("AUTO_SETUP", "true")
    monkeypatch.setattr(config, "ADMIN_KEY", "")
    assert first_run.prepare(db)
    assert first_run.initialize(db, gid) is None
    log = capsys.readouterr().out
    assert log.count("admin password:") == 1
    password = re.search(r"admin password: (\S+)", log)[1]
    assert len(password) >= 20
    user = db.get_user_by_email("admin@example.com")
    assert user["role"] == "admin" and user["group_id"] == gid
    assert not user["email_verified_at"] and user["aff_code"]
    assert auth.verify_password(password, user["password_hash"])
    assert not db._conn().execute("SELECT 1 FROM credit_ledger").fetchone()
    keys = Path(db.path + ".secrets.json")
    saved = json.loads(keys.read_text())
    assert set(saved) == set(preflight.DEFAULTS) and len(set(saved.values())) == 3
    assert password not in keys.read_text() and all(v not in log for v in saved.values())
    for name, value in preflight.DEFAULTS.items():
        monkeypatch.setattr(config, name.removeprefix("BITAPI_"), value)
    monkeypatch.setenv("ADMIN_PASSWORD", "replacement")
    assert not first_run.prepare(db)
    assert all(getattr(config, k.removeprefix("BITAPI_")) == v for k, v in saved.items())
    assert first_run.initialize(db, gid) is None
    assert "admin password" not in capsys.readouterr().out
    assert db.get_user(user["id"])["password_hash"] == user["password_hash"]
    monkeypatch.setattr(config, "JWT_SECRET", "")
    keys.write_text("{}")
    with pytest.raises(RuntimeError, match="初始化密钥"):
        first_run.prepare(db)


def test_preset_password_never_logged_and_explicit_key_kept(site, monkeypatch, capsys):
    db, gid = site
    monkeypatch.setenv("AUTO_SETUP", "true")
    monkeypatch.setenv("ADMIN_EMAIL", "Owner@example.com")
    monkeypatch.setenv("ADMIN_PASSWORD", "short")
    monkeypatch.setattr(config, "JWT_SECRET", "explicit" * 6)
    assert first_run.prepare(db)
    with pytest.raises(ValueError, match="密码"):
        first_run.initialize(db, gid)
    assert first_run.pending(db)
    monkeypatch.setenv("ADMIN_PASSWORD", "never-print-this")
    assert first_run.initialize(db, gid) is None
    log = capsys.readouterr().out
    assert "never-print-this" not in log and "admin password" not in log
    assert config.JWT_SECRET == "explicit" * 6
    assert "BITAPI_JWT_SECRET" not in json.loads(Path(db.path + ".secrets.json").read_text())
    assert auth.verify_password("never-print-this", db.get_user_by_email("owner@example.com")["password_hash"])


def test_existing_users_never_open_setup_or_change_roles(site, monkeypatch):
    db, gid = site
    uid = db.create_user("existing@example.com", "hash", "existing", gid)
    assert not first_run.pending(db)
    with pytest.raises(RuntimeError, match="拒绝启动"):
        first_run.prepare(db)
    assert not Path(db.path + ".secrets.json").exists()
    monkeypatch.setattr(config, "HOST", "127.0.0.1")
    assert not first_run.prepare(db)
    assert first_run.create_admin(db, gid, "owner@example.com", "") is None
    assert db.get_user(uid)["role"] == "user" and not db.active_admin_count()


def test_setup_code_origin_and_concurrent_consumption(site):
    db, gid = site
    assert first_run.prepare(db)
    code = server.app.state.setup_code = first_run.initialize(db, gid)
    client = TestClient(server.app, follow_redirects=False)
    try:
        for path in ("/", "/portal", "/portal/"):
            assert client.get(path).headers["location"] == "/setup"
        assert client.get("/setup").status_code == 200
        status = client.get("/api/setup/status")
        assert status.json() == {"needs_setup": True} and status.headers["cache-control"] == "no-store"
        assert client.post("/api/register", json={}).status_code == 409
        assert client.post("/api/register/code", json={}).status_code == 409
        assert client.post("/api/setup", json={"setup_code": "wrong"}).status_code == 403
        payload = {"setup_code": code, "email": "owner@example.com"}
        assert client.post("/api/setup", json=payload, headers={"origin": "https://example.com"}).status_code == 403
        assert client.post("/api/setup", json={**payload, "email": "bad"}).status_code == 400
        assert client.post("/api/setup", json={**payload, "password": "short"}).status_code == 400
        assert first_run.pending(db)
        with ThreadPoolExecutor(max_workers=4) as workers:
            responses = list(workers.map(lambda _: client.post("/api/setup", json=payload), range(4)))
        assert sorted(r.status_code for r in responses) == [200, 409, 409, 409]
        result = next(r for r in responses if r.status_code == 200)
        assert result.headers["cache-control"] == "no-store" and code not in result.text
        login = client.post("/api/login", json={"email": payload["email"],
                                                 "password": result.json()["generated_password"]})
        assert login.status_code == 200 and login.json()["role"] == "admin"
        assert db.active_admin_count() == 1 and db.get_setting("setup_completed") is True
        assert client.get("/api/setup/status").json() == {"needs_setup": False}
        assert client.get("/setup").headers["location"] == "/portal#/login"
        assert client.post("/api/setup", json=payload).status_code == 409
    finally:
        client.close()
