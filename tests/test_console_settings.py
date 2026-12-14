"""Settings must affect the actual consumer, including non-browser clients."""
import json
import time
from unittest.mock import Mock
from urllib.parse import parse_qs

import pytest

import config
from core import auth, backup, mailer, public_http, sms, teams, verification
from tests.test_audit_security import env  # noqa: F401


SETTINGS = "/api/admin/settings"
EMAIL = "signupfixture@gmail.com"
PHONE = "13800000000"
SMS = dict(sms_provider="webhook", sms_enabled=True, sms_url="https://sms.example.com/send",
           sms_secret="fixture-sms-credential")
CF = dict(turnstile_site_key="fixture-site", turnstile_secret="fixture-cf-credential")


def save(env, **changes):
    response = env.client.patch(SETTINGS, headers=env.admin, json=changes)
    assert response.status_code == 200, response.text


def test_admin_only_atomic_settings_secret_rotation_and_simulation(env, monkeypatch):
    network = Mock(side_effect=AssertionError("preview must stay offline"))
    monkeypatch.setattr(public_http, "post_json_response", network)
    assert env.client.patch(SETTINGS, headers=env.headers, json=SMS).status_code == 403
    preview = SETTINGS + "/test/sms"
    assert env.client.post(preview, headers=env.headers, json=SMS).status_code == 403
    assert env.client.post(preview, headers=env.admin, json=SMS).json()["simulated"]
    assert not env.db.get_setting(verification.KEY)
    assert env.client.patch(SETTINGS, headers=env.admin,
                            json={"signup_bonus": 5, "turnstile_login": True}).status_code == 400
    assert env.db.get_setting("signup_bonus") is None
    save(env, **SMS, **CF, turnstile_forgot=True)
    snapshot = env.client.get(SETTINGS, headers=env.admin)
    assert snapshot.json()["sms_secret_set"] and snapshot.json()["turnstile_secret_set"]
    for secret in [SMS["sms_secret"], CF["turnstile_secret"]]:
        assert secret not in snapshot.text + json.dumps(env.db.get_setting(verification.KEY))
    for patch in ({"sms_url": "https://another.example.com/send"}, {"sms_provider": "aliyun"},
                  {"sms_url": "https://127.0.0.1/", "sms_secret": "changed"},
                  {"turnstile_site_key": "another"}, {"signup_bonus": -1}, {"backup_interval": 1}):
        assert env.client.patch(SETTINGS, headers=env.admin, json=patch).status_code == 400
    assert env.client.delete(SETTINGS + "/sms_secret", headers=env.admin).status_code == 400
    save(env, sms_enabled=False, sms_provider="aliyun")
    assert not env.client.get(SETTINGS, headers=env.admin).json()["sms_secret_set"]
    network.assert_not_called()


def test_challenge_scene_hostname_and_fail_closed(env, monkeypatch):
    save(env, **CF, turnstile_login=True)
    post = env.client.post
    login = dict(email="user@example.com", password="password")
    result = Mock(return_value={"success": True, "hostname": "testserver", "action": "register"})
    monkeypatch.setattr(public_http, "post_json_response", result)
    assert post("/api/login", json=login).json()["detail"]["action"] == "login"
    assert post("/api/community/auth/start", json={"purpose": "login"}).status_code == 404
    assert post("/api/password/forgot", json={"email": EMAIL}).status_code != 403
    save(env, turnstile_register=True, turnstile_send_code=True, turnstile_forgot=True,
         registration_closed=False, **SMS)
    for path, payload, scene in (
        ("register/code", {}, "send_code"), ("register/sms-code", {"phone": PHONE}, "send_code"),
        ("email/bind", {}, "send_code"), ("password/forgot", {}, "forgot"),
        ("register", {"password": "password", "verification_code": "123456"}, "register")):
        response = post("/api/" + path, json={"email": EMAIL, **payload}, headers=env.headers)
        assert response.status_code == 403 and response.json()["detail"]["action"] == scene, response.text
    result.assert_not_called()
    headers = {"X-Bitapi-Turnstile": "sample"}
    assert post("/api/login", json=login, headers=headers).status_code == 403
    result.return_value.update(action="login", hostname="other.example.com")
    assert post("/api/login", json=login, headers=headers).status_code == 403
    result.return_value.update(hostname="testserver", success=False)
    assert post("/api/login", json=login, headers=headers).status_code == 403
    result.return_value.update(success=True)
    assert post("/api/login", json=login, headers=headers).status_code == 200
    request = result.call_args.args[0]
    assert request.full_url == "https://challenges.cloudflare.com/turnstile/v0/siteverify"
    assert parse_qs(request.data.decode()) == {"secret": [CF["turnstile_secret"]], "response": ["sample"]}
    result.side_effect = TimeoutError()
    assert post("/api/login", json=login, headers=headers).status_code == 503
    save(env, turnstile_login=False)
    assert post("/api/login", json=login).status_code == 200


@pytest.mark.parametrize("provider,host", [
    ("aliyun", "dysmsapi.aliyuncs.com"), ("aliyun_pnvs", "dypnsapi.aliyuncs.com"),
    ("tencent", "sms.tencentcloudapi.com"), ("twilio", "api.twilio.com"),
    ("webhook", "sms.example.com"),
])
def test_provider_wire_format_and_acceptance(provider, host, monkeypatch):
    cfg = dict(verification.DEFAULTS | SMS, sms_provider=provider, sms_include_minutes=True,
               sms_access_id="AC" + "0"*32, sms_app_id="10001", sms_sign="Fixture", sms_template="SMS_123")
    result = Mock(return_value={"Code": "OK", "Response": {"SendStatusSet": [{"Code": "Ok"}]},
                                "sid": "SM123", "status": "queued", "success": True})
    monkeypatch.setattr(public_http, "post_json_response", result)
    assert sms.send(cfg, "+86" + PHONE, "012345")
    req = result.call_args.args[0]
    assert req.host == host and req.type == "https" and req.get_method() == "POST"
    assert req.get_header("Authorization") and b"012345" in req.data
    if provider.startswith("aliyun"):
        form = parse_qs(req.data.decode())
        assert form["PhoneNumbers" if provider == "aliyun" else "PhoneNumber"] == [PHONE]
        assert json.loads(form["TemplateParam"][0]) == {"code": "012345", "min": "5"}
        assert req.get_header("Authorization").startswith("ACS3-HMAC-SHA256 ")
    elif provider == "tencent":
        assert json.loads(req.data)["TemplateParamSet"] == ["012345", "5"]
        assert req.get_header("Authorization").startswith("TC3-HMAC-SHA256 ")
    elif provider == "twilio":
        assert parse_qs(req.data.decode())["To"] == ["+86" + PHONE]
    else:
        assert json.loads(req.data)["expires_in"] == 300
    result.return_value = {"success": False, "status": "failed"}
    assert not sms.send(cfg, "+86" + PHONE, "012345")


def test_registration_proof_bound_rate_limited_rolls_back_and_consumes_once(env, monkeypatch):
    save(env, registration_closed=False, require_invite=True,
         code_minutes=7, code_cooldown=90, code_attempts=2, sms_minutes=3, signup_bonus=1.25,
         smtp_host="smtp.example.com", smtp_from="sender@example.com", mail_enabled=True, **SMS)
    monkeypatch.setattr(mailer, "send", Mock())
    monkeypatch.setattr(auth, "generate_email_code", lambda: "012345")
    send = Mock(return_value=False)
    monkeypatch.setattr(sms, "send", send)
    post = env.client.post
    assert env.client.get("/api/registration-policy").json()["sms_required"]
    assert post("/api/register/code", json={"email": EMAIL}).json()["expires_in"] == 420
    body = dict(email=EMAIL, password="password", verification_code="012345")
    assert post("/api/register", json=body).status_code == 400
    request = {"phone": PHONE, "email": EMAIL}
    assert post("/api/register/sms-code", json=request).status_code == 502
    send.return_value = True
    sms_result = post("/api/register/sms-code", json=request)
    assert sms_result.json() == {"ok": True, "sent": True, "expires_in": 180, "retry_after": 90}
    assert post("/api/register/sms-code", json=dict(request, phone="+86"+PHONE)).status_code == 429
    assert send.call_count == 2
    row = dict(env.db._conn().execute("SELECT * FROM registration_sms").fetchone())
    assert PHONE not in str(row) and "012345" not in str(row)
    body.update(phone=PHONE, sms_code="000000")
    assert post("/api/register", json=body).status_code == 400
    body["sms_code"] = "012345"
    assert post("/api/register", json=body).status_code == 403  # invite missing, keep both proofs
    save(env, require_invite=False)
    assert post("/api/register", json=body).status_code == 200
    assert env.db.get_user_by_email(EMAIL)["balance"] == 1.25
    assert env.db._conn().execute("SELECT count(*) FROM registration_sms").fetchone()[0] == 0
    save(env, mail_enabled=False)
    assert not mailer.configured()
    assert post("/api/register/code", json={"email": "other@gmail.com"}).status_code == 503


def test_retired_community_signup_cannot_skip_sms_or_reuse_other_email_proof(env, monkeypatch):
    save(env, registration_closed=False, require_invite=False, **SMS)
    monkeypatch.setattr(auth, "generate_email_code", lambda: "012345")
    monkeypatch.setattr(sms, "send", Mock(return_value=True))
    from tests.registration_fixture import verified_registration_body
    post = env.client.post
    assert post("/api/community/auth/finish", json={}).status_code == 404
    assert post("/api/register/sms-code", json={"community":True, "phone":PHONE}).status_code == 422
    assert post("/api/register/sms-code", json={"email":EMAIL, "phone":PHONE}).status_code == 200
    proof = {"phone": PHONE, "sms_code": "012345", "password": "strong-password"}
    assert post("/api/register", json=verified_registration_body(env.db, dict(proof, email="other@gmail.com"))).status_code == 400
    assert post("/api/register", json=verified_registration_body(env.db, dict(proof, email=EMAIL))).status_code == 200
    assert env.db.get_user_by_email("other@gmail.com") is None


def test_feature_switches_preserve_team_stop_new_calls_and_restore(env):
    http = env.client
    tid = http.post("/api/teams", json={"name": "Test"}, headers=env.headers).json()["id"]
    key = http.post(f"/api/teams/{tid}/keys", json={"name": "Test"}, headers=env.headers).json()["key"]
    site = http.get("/api/admin/site", headers=env.admin).json()["current"]
    assert teams.resolve(env.db, key)
    for enabled in (False, True):
        site["features"].update(teams=enabled, playground=enabled, media=enabled, checkin=enabled)
        response = http.put("/api/admin/site", json=site, headers=env.admin)
        assert response.status_code == 200, response.text
        site = response.json()
        if not enabled:
            assert not teams.resolve(env.db, key)
            for path in ("teams", "media/models"):
                assert http.get("/api/" + path, headers=env.headers).status_code == 403
            for path, data in (("checkin", {}), ("playground/chat", {}),
                               ("playground/media", {"model":"sample", "kind":"image", "prompt":"sample"})):
                assert http.post("/api/" + path, headers=env.headers, json=data).status_code == 403
    assert teams.resolve(env.db, key)
    assert http.get("/api/teams", headers=env.headers).json()["items"][0]["id"] == tid


def test_backup_schedule_and_manual_retention_share_runtime_settings(env, tmp_path, monkeypatch):
    monkeypatch.setattr(config, "DB_PATH", env.db.path)
    monkeypatch.setattr(config, "BACKUP_DIR", str(tmp_path / "backups"))
    save(env, backup_interval=0, backup_keep=1)
    assert backup.run_if_due() is None
    save(env, backup_interval=600)
    assert backup.run_if_due()
    assert backup.run_if_due() is None
    status = env.client.post("/api/admin/backup", headers=env.admin).json()["status"]
    assert status["count"] == 1 and status["interval"] == 600 and status["keep"] == 1
    assert env.client.delete(SETTINGS + "/backup_interval", headers=env.admin).status_code == 200
    assert backup.current_status()["interval"] == config.BACKUP_INTERVAL
