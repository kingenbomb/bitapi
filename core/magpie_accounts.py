"""Admin-owned login workers and encrypted channel accounts for Magpie providers."""
from dataclasses import dataclass, field
import json
import re
import secrets
import threading
import time
from urllib.parse import urlsplit

from cryptography.fernet import InvalidToken
from adapters.openai_compat import UpstreamError
from core import adapter, channels, magpie, model_catalog, pool_state, portal_state
from core import provider_plugins as plugins, verification
from core.db import ST_ACTIVE
from core.magpie_packages import PackageError

_TTL = 300
_sessions = {}
_guard = threading.Lock()
_refresh = [threading.Lock() for _ in range(64)]


def _provider(db, uid, integrity):
    plugin = plugins.PROVIDERS.get(uid)
    if not isinstance(plugin, magpie.MagpieProvider) or plugin.integrity != integrity:
        raise PackageError("插件版本已变化，请刷新页面")
    if not plugin.state(db)["enabled"] or not plugin.host.enabled:
        raise PackageError("请先启用该供应商")
    return plugin


def _cipher(uid, channel):
    return verification._cipher("plugin:" + uid + ":" + channel)


def _seal(uid, channel, auth):
    if not isinstance(auth, dict) or auth.get("type") not in ("oauth", "api", "none"):
        raise PackageError("授权结果无效")
    key = {"oauth": "access", "api": "key"}.get(auth["type"])
    if key and (not isinstance(auth.get(key), str) or not auth[key].strip()):
        raise PackageError("供应商没有返回可用的凭据")
    expires = auth.get("expires")
    if expires is not None and (type(expires) not in (int, float) or not 0 <= expires < 10**16):
        raise PackageError("授权有效期无效")
    data = json.dumps(auth, ensure_ascii=False, allow_nan=False).encode()
    if len(data) > 65536:
        raise PackageError("授权结果过大")
    return _cipher(uid, channel).encrypt(data).decode()


def _read(uid, channel, sealed):
    try:
        return json.loads(_cipher(uid, channel).decrypt(sealed.encode()))
    except (InvalidToken, ValueError, AttributeError):
        raise UpstreamError(401, "账号授权不可用，请在插件商城重新连接") from None


def _renewal_due(auth, lead):
    return (lead is not None and auth["type"] == "oauth" and auth.get("expires", 0)
            and auth["expires"] <= time.time()*1000 + lead)


def credentials(plugin, channel, acct):
    """Bind every credential update to the same account and previous encrypted value."""
    db = pool_state.DB
    aid = acct["id"]
    sealed = acct["secret"]["magpie"]
    auth = _read(plugin.id, channel, sealed)

    def persist(value):
        nonlocal sealed
        try:
            token = _seal(plugin.id, channel, value)
        except (ValueError, TypeError, PackageError):
            raise UpstreamError(502, "插件返回了无效凭据") from None
        with db._conn() as conn:
            changed = conn.execute("""
                UPDATE accounts SET secret=json_set(secret,'$.magpie',?),updated_at=?
                WHERE id=? AND channel=? AND json_extract(secret,'$.magpie')=?
            """, (token, int(time.time()), aid, channel, sealed)).rowcount
            if changed != 1:
                raise UpstreamError(409, "账号已更新，请重试")
        sealed = token

    if _renewal_due(auth, plugin.refresh_lead):
        with _refresh[aid % len(_refresh)]:
            latest = db.get_account(aid)
            if not latest or latest["channel"] != channel or not (latest.get("secret") or {}).get("magpie"):
                raise UpstreamError(409, "账号已变更")
            sealed = latest["secret"]["magpie"]
            auth = _read(plugin.id, channel, sealed)
            if _renewal_due(auth, plugin.refresh_lead):
                try:
                    update = plugin.host.call({"operation":"refresh", "auth":auth, "timeout":15})
                except UpstreamError:
                    if auth["expires"] <= time.time()*1000:
                        raise UpstreamError(401, "授权续期失败，请在插件商城重新连接") from None
                    update = None
                if update:
                    persist(update)
                    auth = update
                if auth.get("expires") and auth["expires"] <= time.time()*1000:
                    raise UpstreamError(401, "授权已过期，请在插件商城重新连接")
    return auth, persist


@dataclass
class Login:
    owner: tuple
    plugin: magpie.MagpieProvider
    base: str
    channel: str
    account: tuple | None = None
    token: str = field(default_factory=lambda: secrets.token_urlsafe(32))
    expires: float = field(default_factory=lambda: time.monotonic()+_TTL)
    lock: object = field(default_factory=threading.Lock)
    mode: str = ""
    auth: dict | None = None

    def __post_init__(self):
        root = self.plugin.host.script.parent.parent
        self.host = magpie._host(root, self.plugin.remote, self.plugin.profile)
        self.host.configure(True)
        self.timer = threading.Timer(_TTL, _end, args=(self,))
        self.timer.daemon = True

    def valid(self):
        with _guard:
            return self.expires > time.monotonic() and _sessions.get(self.token) is self

    def pending(self, **info):
        return {"session": self.token, "mode": self.mode, "remaining": max(0,int(self.expires-time.monotonic())),
                **info}


def _end(login):
    with _guard:
        if _sessions.pop(login.token, None) is None:
            return
    login.timer.cancel()
    login.host.configure(False)


def cancel_all(uid=None):
    with _guard:
        old = [s for s in _sessions.values() if not uid or s.plugin.id == uid]
    for login in old:
        _end(login)


def _find(owner, token):
    with _guard:
        login = _sessions.get(token)
    if not login or login.owner != owner or not login.valid():
        raise PackageError("授权已取消或过期，请重新连接")
    return login


def _models(rows):
    if not isinstance(rows, list):
        raise PackageError("插件未返回有效模型清单")
    return list(dict.fromkeys(name for name in rows[:1000] if magpie.valid_model(name)))


def _bound(db, plugin, channel):
    row = db.get_channel(channel)
    if not row or row["type"] != plugin.id or channel not in adapter.disabled_channels():
        raise PackageError("只能重新连接当前插件的下线渠道")
    accounts = pool_state.DB.list_accounts(channel, limit=2)
    if len(accounts) != 1 or not (accounts[0].get("secret") or {}).get("magpie"):
        raise PackageError("请从号池管理此渠道，或新建连接")
    return row, accounts[0]


def _save(db, login, models):
    plugin = login.plugin
    auth = login.auth
    with model_catalog.write_lock:
        if _provider(db, plugin.id, plugin.integrity) is not plugin or not login.valid():
            raise PackageError("授权已失效，请刷新插件")
        existing = login.channel
        name = existing or ("mp-" + re.sub("[^a-z0-9_-]", "-", plugin.remote.lower())[:18]
                            + "-" + secrets.token_hex(4))
        if existing:
            row, account = _bound(db, plugin, name)
            if login.account != (account["id"], account["secret"]["magpie"]):
                raise PackageError("账号在登录期间已更新，请重新连接")
            if row["base_url"] != login.base or row["model_map"]:
                raise PackageError("请核对渠道地址和模型映射后再连接")
        data = channels.validate({"name":name, "type":plugin.id, "base_url":login.base,
                                  "models":models}, db, editing=existing or None)
        token = _seal(plugin.id, name, auth)
        kind = {"oauth":"oauth","api":"apikey","none":"token"}[auth["type"]]
        with db._conn() as conn:
            if existing:
                aid = account["id"]
                changed = conn.execute("""UPDATE accounts SET secret=?, updated_at=? WHERE id=? AND channel=?
                    AND json_extract(secret,'$.magpie')=?""",
                    (json.dumps({"magpie":token}), int(time.time()), aid, name, account["secret"]["magpie"])).rowcount
                if changed != 1:
                    raise PackageError("账号已变化，请重新连接")
                conn.execute("UPDATE channels SET models=?,updated_at=? WHERE name=?",
                             (json.dumps(models),int(time.time()),name))
            else:
                if conn.execute("SELECT 1 FROM accounts WHERE channel=? LIMIT 1", (name,)).fetchone():
                    raise PackageError("渠道名已占用，请重新连接")
                db.create_channel(transaction=conn, **data)
                offline = sorted(set(adapter.disabled_channels()) | {name})
                db.set_setting("disabled_channels", offline, transaction=conn)
                aid = pool_state.DB.insert_account(name, name, {"magpie":token}, {"magpie":True},
                                                   ST_ACTIVE, transaction=conn)
            conn.execute("UPDATE accounts SET account_type=? WHERE id=?", (kind,aid))
        portal_state.apply_channel_switches()
        channels.reload(db)
        portal_state.BILLING.invalidate()
        return {"mode":"connected", "channel":name, "models":models, "provider":plugin.describe(db)}


def _complete(db, login, result, manual=None):
    if manual is not None:
        models = _models(manual)
        if not models:
            raise PackageError("请填写有效的模型名")
    else:
        auth = result.get("auth")
        if not auth:
            login.mode = result.get("mode")
            if login.mode not in ("auto", "redirect", "code"):
                raise PackageError("登录方式不受支持")
            url = result.get("url") or ""
            parts = urlsplit(url)
            if parts.scheme != "https" or not parts.hostname or parts.username is not None:
                raise PackageError("无效的登录地址")
            return login.pending(url=url, instructions=str(result.get("instructions") or "")[:600])
        data = login.host.call({"operation":"models", "connect":True, "auth":auth,
                                "base_url":login.base, "timeout":20})
        login.auth = data["auth"]
        models = _models(data["models"])
        if not models:
            login.mode = "models"
            return login.pending()
    response = _save(db, login, models)
    _end(login)
    return response


def begin(db, owner, req, local):
    plugin = _provider(db, req.provider, req.integrity)
    method = next((m for m in plugin.methods if m["id"] == req.method), None)
    if not method:
        raise PackageError("请选择可用的登录方式")
    base = plugins.endpoint(req.inputs.get("baseURL") or plugin.base_url)
    if not plugin.accepts(base):
        raise PackageError("请使用供应商声明的上游地址")
    login = Login(owner, plugin, base, req.channel)
    if req.channel:
        row, account = _bound(db, plugin, req.channel)
        if row["base_url"] != base or row["model_map"]:
            raise PackageError("请核对渠道地址和模型映射后再连接")
        login.account = (account["id"], account["secret"]["magpie"])
    with _guard:
        if len(_sessions) >= 16:
            raise PackageError("等待授权的账号过多，请稍后重试")
        _sessions[login.token] = login
    login.timer.start()
    try:
        data = login.host.call({"operation":"begin", "method":req.method, "inputs":req.inputs,
                                "local":local, "key":req.key, "timeout":25})
        return _complete(db, login, data)
    except Exception:
        _end(login)
        raise


def check(owner, session):
    login = _find(owner, session)
    with login.lock:
        if login.mode != "auto":
            raise PackageError("当前登录无需轮询")
        if not login.auth:
            try:
                result = login.host.call({"operation":"finish", "timeout":5})
                login.auth = result.get("auth")
            except Exception:
                _end(login)
                raise
        return {"ready":bool(login.auth)}


def finish(db, owner, req):
    login = _find(owner, req.session)
    with login.lock:
        if not login.valid():
            raise PackageError("授权已结束")
        if req.cancel:
            _end(login)
            return {"mode":"cancelled"}
        try:
            if login.mode == "models":
                return _complete(db, login, {}, req.models)
            if login.mode == "auto" and not login.auth:
                raise PackageError("请先完成登录")
            data = {"auth":login.auth} if login.auth else login.host.call(
                {"operation":"finish", "code":req.code, "timeout":30})
            return _complete(db, login, data)
        except Exception:
            _end(login)
            raise
