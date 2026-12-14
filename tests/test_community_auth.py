"""已退役的社区 OAuth 不得重新启用，也不能用旧回调绕开邮箱验证。"""
import pytest

from core import auth
from core.billing import RateLimitError
from core.user_db import UserDB
from tests.test_audit_security import env  # noqa: F401
from tests.registration_fixture import verified_registration_body


@pytest.mark.parametrize("path", ["/api/community/auth/start", "/api/community/auth/finish",
                                   "/oauth/baipiao-community"])
def test_community_authorization_removed(env, path):
    client = env.client
    before = env.db.count_users()
    for headers in ({}, env.admin, env.headers):
        if path.startswith("/oauth"):
            result = client.get(path + "?code=test&state=abc", headers=headers, follow_redirects=False)
        else:
            result = client.post(path, headers=headers, json={"purpose":"login", "token":"test"})
        assert result.status_code == 404
    assert env.db.count_users() == before
    assert "community" not in client.get("/api/me", headers=env.headers).json()
    assert "community_only" not in client.get("/api/registration-policy").json()
    for key, val in (("community_registration_only", True), ("community_min_level", 0)):
        assert client.patch("/api/admin/settings", headers=env.admin, json={key: val}).status_code == 422
        assert client.delete("/api/admin/settings/"+key, headers=env.admin).status_code == 400


def test_legacy_identity_and_authorization_remain_inert(env):
    with env.db._conn() as c:
        c.execute("CREATE TABLE community_auth_flows(id INTEGER PRIMARY KEY, status TEXT)")
        c.execute("INSERT INTO community_auth_flows VALUES(1,'ready')")
        c.execute("CREATE TABLE community_identities(subject TEXT PRIMARY KEY, user_id INTEGER)")
        c.execute("INSERT INTO community_identities VALUES('prior',?)", (env.uid,))
    db = UserDB(env.db.path)
    try:
        row = db._conn().execute("SELECT * FROM community_auth_flows").fetchone()
        assert row["status"] == "ready" and row["community_level"] is None and row["referral_code"] is None
        assert db._conn().execute("SELECT user_id FROM community_identities").fetchone()[0] == env.uid
        assert env.client.post("/api/community/auth/finish", json={}).status_code == 404
    finally:
        db._conns.close_current()


def test_registration_defaults_only_apply_to_new_users_and_all_keys_share_limits(env):
    e = env
    path = "/api/admin/settings"
    defaults = dict(email_domains=["sample.org"], require_invite=False, registration_closed=False,
                    default_group="audit", signup_concurrency=1, signup_rpm=1, signup_bonus=2.25)
    assert e.client.patch(path, json=defaults, headers=e.headers).status_code == 403
    assert e.client.patch(path, json=defaults, headers=e.admin).status_code == 200
    assert e.client.post("/api/register/code", json={"email":"first@gmail.com"}).status_code == 400
    payload = verified_registration_body(e.db, dict(email="new@sample.org", password="safe-test-pass"))
    assert e.client.post("/api/register", json=payload).status_code == 200
    uid = e.db.get_user_by_email("new@sample.org")["id"]
    assert e.client.patch(path, headers=e.admin, json={"signup_concurrency":0,"signup_rpm":0}).status_code == 200
    assert e.db.get_user(e.uid)["signup_rpm"] is None
    new = e.db.get_user(uid)
    assert new["signup_concurrency"] == new["signup_rpm"] == 1
    assert new["group_id"] == e.gid and new["balance"] == 2.25
    release = e.billing.acquire_concurrency(new,{})
    with pytest.raises(RateLimitError, match="concurrent"):
        e.billing.acquire_concurrency(e.db.get_user(uid),{})
    release()
    with pytest.raises(RateLimitError, match="request rate"):
        e.billing.acquire_concurrency(new,{})


def test_signup_domain_validation_and_password_login_not_coupled(env):
    e = env
    for domain in ("", "*.org","https://invalid.com", "u@example.com"):
        result = e.client.patch("/api/admin/settings", headers=e.admin, json={"email_domains":[domain]})
        assert result.status_code == 400
    assert e.client.patch("/api/admin/settings", headers=e.admin, json={"registration_closed":True}).status_code == 200
    assert e.client.post("/api/login", json={"email":"user@example.com","password":"password"}).status_code == 200
    assert auth.verify_password("password", e.db.get_user(e.uid)["password_hash"])
