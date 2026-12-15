"""Existing flow fixtures model a delivered email code in their isolated SQLite DB.

Registration delivery/validation tests use the unmodified FastAPI TestClient.
No production flag or email policy override is used.
"""
from fastapi.testclient import TestClient as FastAPITestClient

from core import auth


def verified_registration_body(db, body):
    body = dict(body)
    if "verification_code" in body:
        return body
    email = str(body.get("email", "")).strip().lower()
    body["verification_code"] = "123456"
    if email and not db.get_user_by_email(email):
        with db._conn() as conn:
            proof = conn.execute("SELECT 1 FROM registration_codes WHERE email=?", (email,)).fetchone()
        if not proof:
            digest = auth.hash_password(body["verification_code"])
            db.reserve_registration_code(email, digest)
            db.finish_registration_mail(email, digest, True)
    return body


class TestClient(FastAPITestClient):
    __test__ = False

    def setup_admin(self, email="root@gmail.com", password="secret123"):
        """Explicitly bootstrap an isolated database, then use the real login handler."""
        from core import first_run, portal_state
        group = portal_state.ensure_default_group()
        assert first_run.create_admin(portal_state.USER_DB, group["id"], email, password)
        response = self.post("/api/login", json={"email": email, "password": password})
        assert response.status_code == 200 and response.json()["role"] == "admin"
        return response

    def post(self, url, **kwargs):
        if str(url).endswith("/api/register") and isinstance(kwargs.get("json"), dict):
            from routers import portal
            kwargs["json"] = verified_registration_body(portal.USER_DB, kwargs["json"])
        return super().post(url, **kwargs)
