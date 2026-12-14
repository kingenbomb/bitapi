"""站点发布、分权归档和恢复。仅使用临时存储与模拟投递。"""

from io import BytesIO
import time
from zipfile import ZipFile

import config
import pytest

from core import backup, delivery, mailer, privacy, site_release, wallet
from core.user_db import UserDB
from tests import test_commerce as commerce

env = commerce.env
shop = commerce.shop
call = commerce.call


def publish(e, **flags):
    site = call(e, "admin/site", admin=True)["current"]
    site.update(name="测试站", company="模拟主体")
    site["features"].update(flags)
    return call(e, "admin/site", site, method="PUT", admin=True)


def test_publish_and_gate_new_actions(shop):
    e = shop
    call(e, "admin/site", status=403)
    assert e.client.get("/api/site/ranking").status_code == 403
    before = call(e, "admin/site", admin=True)["current"]
    q = commerce.quote(e)
    publish(
        e,
        public_models=False,
        public_status=False,
        purchases=False,
        leaderboard=False,
        public_ranking=True,
        invoices=False,
    )
    call(e, "admin/site", before, method="PUT", admin=True, status=409)
    public = e.client.get("/api/site").json()
    assert public["name"] == "测试站" and not public.get("company")
    later = e.client.get("/api/site/ranking?page=2").json()
    assert later["total_users"] == 2 and later["rows"] == []
    assert e.client.get("/api/models").status_code == 403
    assert e.client.get("/api/status").status_code == 403
    call(e, "leaderboard", status=403)
    rows = e.client.get("/api/site/ranking?metric=requests").json()["rows"]
    assert len(rows) == 2 and all(
        r["rank"] is None
        and set(r) == {"rank", "position", "input_tokens", "output_tokens", "requests", "total_tokens"}
        for r in rows
    )
    commerce.confirm(e, q, status=409)
    call(e, "checkout/quotes", dict(provider="balance", kind="purchase", version_id=e.vid), status=409)
    publish(e, home=False, public_ranking=False)
    assert e.client.get("/", follow_redirects=False).headers["location"].endswith("#/login")
    assert "history" not in call(e, "admin/site", admin=True)
    with e.db._conn() as c:
        assert len(site_release.history(c, "site", "main")) == 2


def test_notice_audience_history_and_links(env):
    e = env
    body = dict(title="通知", body="仅分组", audience="group", group_id=e.gid)
    ident = call(e, "admin/announcements", body, admin=True)["announcement"]["id"]
    call(e, "admin/announcements", dict(body, link="//unknown.example"), admin=True, status=400)
    assert not e.client.get("/api/site").json()["notices"]
    call(e, "announcements/read", dict(ids=[ident]))
    assert not call(e, "announcements")["unread"]
    assert call(e, "announcements")["announcements"][0]["id"] == ident
    call(
        e,
        "admin/announcements/" + ident,
        dict(audience="public", body="公开", link="/portal", priority=5),
        admin=True,
        method="PATCH",
    )
    assert call(e, "announcements")["unread"] == 1
    call(e, "announcements/read", dict(ids=[ident]))
    assert not call(e, "announcements")["unread"]
    item = e.client.get("/api/site").json()["notices"][0]
    assert item["body"] == "公开" and item["link"] == "/portal" and "by" not in item
    publish(e, announcements=False)
    assert not call(e, "announcements")["announcements"]
    call(e, "admin/announcements/" + ident, admin=True, method="DELETE")
    assert call(e, "admin/site/notices", admin=True)["items"][0]["title"] == "通知"
    assert [x["action"] for x in call(e, "admin/site/notices?id=" + ident, admin=True)["items"]] == [
        "remove",
        "update",
        "create",
    ]


def test_retention_and_inspection(env):
    e = env
    path = "admin/site/inspection"
    call(e, path, status=403)
    call(
        e,
        path,
        dict(
            enabled=True,
            groups=[e.gid],
            detector="local/all",
            hours=2,
            minutes=5,
            reason="模拟检查",
            revision=0,
        ),
        method="PUT",
        admin=True,
    )

    def inspect(rid):
        privacy.inspect_request(
            e.db, e.db.get_user(e.uid), {"id": e.gid}, "sample", rid, {"prompt": "alice@example.org"}
        )

    inspect("a")
    call(e, "data/retention", dict(zero=True), method="PUT")
    inspect("b")
    info = call(e, path, admin=True)
    assert info["total"] == 1 and info["items"][0]["flag"] == "contact" and "alice" not in str(info)
    preview = call(
        e, path + "/preview", dict(group_id=e.gid, reason="模拟范围", through=info["now"]), admin=True
    )
    assert preview["counts"] == {"inspection": 1}
    ok = dict(preview_id=preview["preview_id"], phrase="确认清理")
    call(e, "data/cleanup", ok, status=409)
    call(e, path + "/cleanup", ok, admin=True)
    assert call(e, path, admin=True)["total"] == 0


def test_package_access_cleanup_and_restore(env, tmp_path, monkeypatch):
    e = env
    folder = tmp_path / "media"
    monkeypatch.setattr(config, "MEDIA_DIR", str(folder))
    owner = privacy.identity(e.db.get_user(e.uid))
    name = privacy.managed_file(e.db, owner, b"stub", "png")
    assert e.client.get("/media/gen/" + name).content == b"stub"
    ident = call(e, "data/export", {})["id"]
    path = "data/files/" + ident
    job = call(e, "data")["jobs"][0]
    assert job["state"] == "ready", job
    call(e, path, admin=True, status=409)
    with ZipFile(BytesIO(e.client.get("/api/" + path, headers=e.headers).content)) as z:
        assert z.read("media/1.png") == b"stub"
        data = b"".join(z.read(i) for i in z.namelist())
        assert b"user@example.com" in data and b"sk-security" not in data and b"admin@example.com" not in data
    with privacy.vault(e.db) as c:
        assert (
            b"PK\x03\x04" not in c.execute("SELECT payload FROM jobs WHERE id=?", (ident,)).fetchone()[0][:4]
        )
    copy = backup.backup_once(e.db.path, dest_dir=str(tmp_path / "backups"))

    def confirm():
        preview = call(e, "data/preview", dict(media=True))
        assert preview["counts"]["packages"] == 1
        return dict(preview_id=preview["preview_id"], phrase="确认清理")

    stale = confirm()
    privacy.managed_file(e.db, owner, b"more", "png")
    call(e, "data/cleanup", stale, status=409)
    ok = confirm()
    call(e, "data/cleanup", dict(ok, phrase=""), status=409)
    call(e, "data/cleanup", ok, admin=True, status=409)
    call(e, "data/cleanup", ok)
    call(e, "data/cleanup", ok, status=409)
    call(e, path, status=409)
    assert not (folder / name).exists()
    (folder / name).write_bytes(b"stub")
    restored = UserDB(copy["path"])
    assert not privacy.media_visible(restored, name)
    assert e.client.get("/media/gen/" + name).status_code == 404
    assert call(e, "data")["jobs"][0]["state"] == "done"
    assert e.db.get_user(e.uid)["balance"] == 100


def test_archive_separate_and_expired(env):
    e = env
    path = "admin/site/archives"
    call(e, path, {}, status=404)
    call(e, path, {}, admin=True, status=404)
    admin = e.db.get_user(e.aid)
    ident = privacy.enqueue(e.db, admin, "audit")
    privacy.build(e.db, e.aid, ident)
    url = "/api/" + path + "/" + ident
    call(e, "data/files/" + ident, admin=True, status=409)
    assert e.client.get(url, headers=e.headers).status_code == 404
    assert e.client.get(url, headers=e.admin).status_code == 404
    with ZipFile(BytesIO(privacy.download(e.db, admin, ident, "audit"))) as z:
        assert "profile.jsonl" not in z.namelist() and "service_access.jsonl" in z.namelist()
    with privacy.vault(e.db, True) as c:
        c.execute("UPDATE jobs SET expires=? WHERE id=?", (int(time.time()) - 1, ident))
    with pytest.raises(wallet.Conflict):
        privacy.download(e.db, admin, ident, "audit")
    privacy.maintain(e.db)
    with privacy.vault(e.db) as c:
        assert c.execute("SELECT payload FROM jobs WHERE id=?", (ident,)).fetchone()[0] is None


def test_mail_history_uses_fingerprint_and_retry_is_once(env, monkeypatch):
    e = env
    path = "admin/site/mail"
    prefs = call(e, path, admin=True)["current"]
    prefs["recipients"] = ["test@example.org"]
    call(e, path, prefs, admin=True, method="PUT")

    def failed(*_):
        raise mailer.MailError("test")

    monkeypatch.setattr(mailer, "send", failed)
    delivery.alert(e.db, 41)
    row = call(e, path, admin=True)["history"][0]
    assert row["retry"] and "@" not in str(row)
    sent = []
    monkeypatch.setattr(mailer, "send", lambda *a: sent.append(a))
    retry = path + "/" + str(row["id"]) + "/retry"
    call(e, retry, {}, admin=True)
    call(e, retry, {}, admin=True, status=409)
    delivery.alert(e.db, 41)
    assert len(sent) == 1 and sent[0][0] == "test@example.org"
    assert call(e, path, admin=True)["history"][0]["attempts"] == 2


def test_preview_does_not_overwrite_browser_session(env):
    from core import auth, session

    client = env.client
    signed = auth.issue_token(env.uid)
    csrf = session._csrf_for(signed)
    client.cookies.set(session.SESSION_COOKIE, signed)
    client.cookies.set(session.CSRF_COOKIE, csrf)
    headers = {"X-Bitapi-Session": "cookie", "X-CSRF-Token": csrf}
    call(env, "data/export", {}, headers=headers)
    preview = call(env, "data/preview", {"packages": True}, headers=headers)
    assert "token" not in preview and "authenticated" not in preview
    call(env, "data/cleanup", dict(preview_id=preview["preview_id"], phrase="确认清理"), headers=headers)
    assert call(env, "data", headers=headers)["packages"] == 0


def test_closed_new_business_existing_order_still_settles(shop):
    from core import orders
    from urllib.parse import parse_qsl, urlsplit

    e = shop
    order = commerce.confirm(e, commerce.quote(e, "mock"))
    publish(e, recharge=False, redeem=False, purchases=False, probes=False)
    call(e, "redeem", {"code": "dummy-code"}, status=403)
    call(e, "orders", {"provider": "mock", "amount": 5}, status=403)
    call(e, "plans/purchase", dict(group_id=e.gid), status=403)
    call(e, "ops/probe", {}, admin=True, status=403)
    assert not call(e, "payment/providers")["recharge"]
    params = dict(parse_qsl(urlsplit(order["pay_url"]).query))
    assert orders.settle_query(e.db, e.db.get_order(order["id"]), dict(params, status="paid", amount=10.0))
    assert len(call(e, "subscriptions")["items"]) == 1


def test_cleanup_replayed_after_restart_while_link_already_revoked(env, tmp_path, monkeypatch):
    from pathlib import Path

    e = env
    monkeypatch.setattr(config, "MEDIA_DIR", str(tmp_path / "files"))
    user = e.db.get_user(e.uid)
    name = privacy.managed_file(e.db, privacy.identity(user), b"raw", "png")
    path = Path(config.MEDIA_DIR) / name
    preview = call(e, "data/preview", dict(media=True))
    with monkeypatch.context() as blocked:
        unlink = Path.unlink

        def lock_one(file, *a, **kw):
            if file == path:
                raise PermissionError()
            return unlink(file, *a, **kw)

        blocked.setattr(Path, "unlink", lock_one)
        call(e, "data/cleanup", dict(preview_id=preview["preview_id"], phrase="确认清理"))
    assert path.exists() and not privacy.media_visible(e.db, name)
    assert call(e, "data")["jobs"][0]["state"] == "partial"
    privacy.maintain(e.db, startup=True)
    assert not path.exists() and call(e, "data")["jobs"][0]["state"] == "done"


def test_pause_purchase_preserves_overage_controls_without_renewing(shop):
    from core import subscriptions

    e = shop
    sid = commerce.confirm(e, commerce.quote(e))["subscription_id"]
    sub = commerce.active(e)
    commerce.prefs(e, sub, renew=True, over=True)
    publish(e, purchases=False)
    commerce.prefs(e, sub, renew=True, over=False)
    assert not commerce.active(e)["overage"]
    assert not subscriptions.renew(e.db, sid, sub["ends_at"])
    assert not commerce.active(e)["auto_renew"]
    assert e.db.get_user(e.uid)["balance"] == 90
