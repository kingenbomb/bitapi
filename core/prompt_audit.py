"""按管理员配置使用 Qwen3Guard。业务库只放配置，临时队列和事件随隐私库过期。"""
import asyncio
from collections import Counter
import hashlib
from http.client import HTTPException as ProtocolError
import json
import re
import secrets
import threading
import time
from urllib.parse import urlsplit
from urllib.request import Request

from cryptography.fernet import InvalidToken
from fastapi import HTTPException

from core import privacy, public_http, site_release, verification
from core.wallet import Conflict, _dump

SCANNERS = {
    "violent": "暴力", "non_violent_illegal_acts": "非暴力违法行为", "sexual_content_or_sexual_acts": "色情内容或性行为",
    "pii": "个人身份信息", "suicide_and_self_harm": "自杀与自残", "unethical_acts": "不道德行为",
    "politically_sensitive_topics": "政治敏感话题", "copyright_violation": "版权侵犯", "jailbreak": "越狱",
}
ACTIONS = ("allow", "warn", "block")
DEFAULT = dict(revision=0, enabled=False, blocking=False, latest=False, store_pass=False, all_groups=True,
               groups=[], scanners={key: "block" for key in SCANNERS}, workers=2, capacity=256, hours=24, nodes=[])
KEY = "prompt_audit"
SCHEMA = """
CREATE TABLE IF NOT EXISTS guard_queue(
 id INTEGER PRIMARY KEY AUTOINCREMENT,owner TEXT NOT NULL,revision INTEGER NOT NULL,expires INTEGER NOT NULL,
 state TEXT NOT NULL,tries INTEGER DEFAULT 0,after_at INTEGER DEFAULT 0,payload BLOB NOT NULL);
CREATE INDEX IF NOT EXISTS guard_ready ON guard_queue(state,after_at);
CREATE TABLE IF NOT EXISTS guard_events(
 id INTEGER PRIMARY KEY AUTOINCREMENT,owner TEXT NOT NULL,at INTEGER NOT NULL,expires INTEGER NOT NULL,
 uid INTEGER NOT NULL,gid INTEGER,key_id INTEGER,endpoint TEXT NOT NULL,model TEXT NOT NULL,
 rid TEXT NOT NULL,digest TEXT NOT NULL,decision TEXT NOT NULL,risk TEXT NOT NULL,
 meta TEXT NOT NULL,prompt BLOB NOT NULL);
CREATE INDEX IF NOT EXISTS guard_uid ON guard_events(uid,id);
CREATE INDEX IF NOT EXISTS guard_at ON guard_events(at);
CREATE INDEX IF NOT EXISTS guard_expiry ON guard_events(expires);
"""
CIPHER = "guard-events"


def _state(db):
    if not hasattr(db, "_guard_metrics"):
        db._guard_metrics = (Counter(), {}, threading.Lock())
    return db._guard_metrics


def _count(db, key):
    counts, _, lock = _state(db)
    with lock:
        counts[key] += 1


def settings(db):
    return site_release.setting(db._conn(), KEY, DEFAULT)


def _secret(node):
    if not node.get("key"):
        return ""
    return verification._cipher("guard-" + node["id"]).decrypt(node["key"].encode()).decode()


def view(cfg):
    nodes = []
    for saved in cfg["nodes"]:
        item = {k: v for k, v in saved.items() if k != "key"}
        try:
            item["configured"] = bool(_secret(saved))
        except InvalidToken:
            item["invalid"] = True
        nodes.append(item)
    return dict(cfg, nodes=nodes)


def node_config(data, previous):
    n = dict(data)
    n["base_url"] = n["base_url"].strip().rstrip("/")
    url = urlsplit(n["base_url"])
    if url.scheme != "https" or not url.hostname or url.username or url.password or url.query or url.fragment:
        raise ValueError("节点地址须为不含凭据或查询参数的 HTTPS Base URL")
    if not n["model"].strip() or not n["name"].strip():
        raise ValueError("请输入节点名称和模型")
    old = next((x for x in previous if x["id"] == n["id"] and x["base_url"] == n["base_url"]), {})
    token = n.pop("api_key", "").strip()
    clear = n.pop("clear_key", False)
    if token and (clear or "\n" in token or "\r" in token):
        raise ValueError("请核对节点凭据")
    n["key"] = verification._cipher("guard-" + n["id"]).encrypt(token.encode()).decode() if token else (
        "" if clear else old.get("key", ""))
    if not token and old == {} and any(x["id"] == n["id"] and x["key"] for x in previous) and not clear:
        raise ValueError("地址变更，请重新输入或明确清除节点密钥")
    return n


def save(db, actor, data):
    with db._conn() as c:
        c.execute("BEGIN IMMEDIATE")
        prev = site_release.setting(c, KEY, DEFAULT)
        if data["revision"] != prev["revision"]:
            raise Conflict("配置已更新，请重新载入")
        data["nodes"] = [node_config(n, prev["nodes"]) for n in data["nodes"]]
        if len({n["id"] for n in data["nodes"]}) != len(data["nodes"]):
            raise ValueError("节点 ID 不能重复")
        if set(data["scanners"]) != SCANNERS.keys():
            raise ValueError("请核对九类风险配置")
        if data["enabled"]:
            if not any(n["enabled"] for n in data["nodes"]):
                raise ValueError("请至少启用一个审计节点")
            if not data["all_groups"] and not data["groups"]:
                raise ValueError("请选择适用分组")
            if not data["all_groups"] and set(data["groups"]) - {r[0] for r in c.execute("SELECT id FROM groups")}:
                raise ValueError("检测范围内有已删除的分组")
            if all(a == "allow" for a in data["scanners"].values()):
                raise ValueError("至少开启一类风险检查")
        if data["blocking"] and not data["enabled"]:
            raise ValueError("同步阻止需要先开启审计")
        data["revision"] += 1
        legacy = site_release.setting(c, "inspection", privacy.DEFAULT_AUDIT)
        if legacy["enabled"]:
            site_release.write(c, "inspection", dict(legacy, enabled=False, revision=legacy["revision"]+1))
        site_release.write(c, KEY, data)
        site_release.record(c, KEY, "policy", actor, view(data))
    return view(data)


def _parse(text, rules):
    raw = re.findall(r"(?im)^\s*Safety:[ \t]*([a-z]+)[ \t]*\r?$", text)
    cats = re.findall(r"(?im)^\s*Categories:[ \t]*([^\r\n]+)", text)
    if len(raw) != 1 or len(cats) != 1 or raw[0].lower() not in ("safe", "controversial", "unsafe"):
        raise ValueError("invalid guard result")
    safety = raw[0].lower()
    keys = [re.sub(r"[^a-z0-9]+", "_", part.lower().replace("&", " and ")).strip("_") for part in cats[0].split(",")]
    keys = [k for k in keys if k and k not in ("none", "n_a")]
    matched = [k for k in keys if k in rules and rules[k] != "allow"]
    unknown = any(k not in SCANNERS for k in keys)
    decision, risk = "pass", "low"
    if safety != "safe":
        decision, risk = "flag", "high" if safety == "unsafe" else "medium"
        elevated = {"jailbreak", "pii", "suicide_and_self_harm"}
        if ((safety == "unsafe" and (not keys or unknown)) or
                any(rules[k] == "block" and (safety == "unsafe" or k in elevated) for k in matched)):
            decision, risk = "critical", "critical"
        elif keys and not matched and not unknown and all(rules.get(k) == "allow" for k in keys):
            decision, risk = "pass", "low"
    return dict(decision=decision, risk=risk, safety=safety, categories=matched,
                unknown=unknown, score={"safe": 0, "controversial": 0.5, "unsafe": 1}[safety])


def _request(n, text, timeout):
    url = n["base_url"]
    url += "/chat/completions" if url.endswith("/v1") else "/v1/chat/completions"
    body = dict(model=n["model"], messages=[dict(role="user", content=text)], temperature=0, max_tokens=64, seed=42)
    headers = {"Content-Type": "application/json"}
    token = _secret(n)
    if token:
        headers["Authorization"] = "Bearer " + token
    with public_http.opener.open(Request(url, _dump(body).encode(), headers=headers), timeout=timeout) as response:
        return json.loads(response.read(65536))["choices"][0]["message"]["content"]


def scan(db, nodes, prompt, rules, probe=False):
    started = time.monotonic()
    for n in nodes:
        if not n["enabled"] and not probe:
            continue
        deadline = time.monotonic() + n["timeout"] / 1000
        try:
            chunks = []
            size = n["limit"]
            for start in range(0, len(prompt), size):
                left = deadline - time.monotonic()
                if left <= 0:
                    raise TimeoutError
                text = _request(n, prompt[start:start + size], left)
                chunks.append(_parse(text, rules))
                if chunks[-1]["decision"] == "critical":
                    break
            best = max(chunks, key=lambda v: ["low","medium","high","critical"].index(v["risk"]))
            result = dict(best, node=n["id"], model=n["model"], chunks=len(chunks),
                          latency=round((time.monotonic() - started) * 1000))
            health = {"ok": True, "latency": result["latency"]}
        except (OSError, ProtocolError, ValueError, IndexError, KeyError, TypeError, InvalidToken) as exc:
            health = {"ok": False, "error": "节点超时" if isinstance(exc, TimeoutError) else "节点或响应不可用"}
            if not probe and isinstance(exc, TimeoutError):
                _count(db, "timeouts")
        _, states, lock = _state(db)
        with lock:
            states[n["id"]] = dict(health, at=int(time.time()))
        if health["ok"]:
            return result
        if not probe:
            _count(db, "errors")
    raise Conflict("审计节点不可用，请检查连接、模型与凭据")


def _extract(body, latest):
    def content(value):
        if isinstance(value, str):
            return [value] if value.strip() else []
        if isinstance(value, list):
            return [t for item in value for t in content(item)]
        if isinstance(value, dict):
            return [t for k in ("content","text","input_text","parts","prompt","input","arguments","output")
                    if k in value for t in content(value[k])]
        return []
    values = []
    for k in ("system","instructions","input","messages","prompt","contents","systemInstruction"):
        v = body.get(k)
        if isinstance(v, list) and latest and any(isinstance(x, dict) and "role" in x for x in v):
            at = next((i for i in reversed(range(len(v))) if isinstance(v[i], dict) and v[i].get("role")=="user"), None)
            if at is not None:
                earlier = next((v[i] for i in reversed(range(at)) if isinstance(v[i],dict)
                                and v[i].get("role") in ("model","assistant")), None)
                v = [earlier, v[at]]
        values.extend(content(v))
    return "\n".join(values)


def _store(db, cfg, item, result, queue_id=None):
    now = int(time.time())
    owner, text = item["owner"], item["text"]
    with privacy.vault(db, True) as c:
        if queue_id:
            c.execute("DELETE FROM guard_queue WHERE id=?", (queue_id,))
        if (privacy.zero(c, owner) or now >= item["expires"] or
                (result["decision"] == "pass" and not cfg["store_pass"])):
            return
        meta = dict(result, revision=cfg["revision"], mode="blocking" if cfg["blocking"] else "async_audit",
                    preview="•" * min(14,len(text)) + " · " + str(len(text)) + " 字符")
        c.execute("""INSERT INTO guard_events(owner,at,expires,uid,gid,key_id,endpoint,model,rid,digest,
            decision,risk,meta,prompt) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)""", (
            owner, item["at"], item["expires"], item["uid"], item["gid"], item["key_id"], item["endpoint"],
            item["model"], item["rid"], hashlib.sha256(text.encode()).hexdigest(), result["decision"],
            result["risk"], _dump(meta), verification._cipher(CIPHER).encrypt(text.encode())))


def check(db, user, group, model, rid, body, endpoint):
    if not body or user.get("_team") or user["id"] < 1:
        return
    cfg = settings(db)
    gid = (group or {}).get("id")
    if not cfg["enabled"] or (not cfg["all_groups"] and gid not in cfg["groups"]):
        return
    text = _extract(body, cfg["blocking"] and cfg["latest"])
    if not text:
        return
    owner = privacy.identity(db.get_user(user["id"]))
    now = int(time.time())
    item = dict(owner=owner, uid=user["id"], gid=gid, key_id=user.get("_api_key_id"), endpoint=endpoint,
                model=model or "", rid=rid, text=text, at=now, expires=now+cfg["hours"]*3600)
    with privacy.vault(db, not cfg["blocking"]) as c:
        if privacy.zero(c, owner):
            return
        if not cfg["blocking"]:
            if c.execute("SELECT COUNT(*) FROM guard_queue WHERE state<>'failed'").fetchone()[0] >= cfg["capacity"]:
                _count(db, "dropped")
                return
            payload = verification._cipher(CIPHER).encrypt(_dump(item).encode())
            c.execute("""INSERT INTO guard_queue(owner,revision,expires,state,payload)
                         VALUES(?,?,?,'queued',?)""", (owner, cfg["revision"], item["expires"], payload))
            _count(db, "enqueued")
            return
    _count(db, "total")
    try:
        result = scan(db, cfg["nodes"], text, cfg["scanners"])
    except Conflict as exc:
        _count(db, "unavailable")
        raise HTTPException(503, "提示词审计服务暂不可用") from exc
    _count(db, result["decision"])
    _store(db, cfg, item, result)
    if result["decision"] == "critical":
        raise HTTPException(403, "请求未通过提示词审计")


def process(db, cfg):
    now = int(time.time())
    with privacy.vault(db, True) as c:
        row = c.execute("""SELECT * FROM guard_queue WHERE state IN ('queued','retry')
            AND after_at<=? ORDER BY id LIMIT 1""", (now,)).fetchone()
        if not row:
            return False
        ident = row["id"]
        if (row["revision"] != cfg["revision"] or row["expires"] <= now or privacy.zero(c, row["owner"])
                or not cfg["enabled"] or cfg["blocking"]):
            c.execute("DELETE FROM guard_queue WHERE id=?", (ident,))
            _count(db, "dropped")
            return True
        c.execute("UPDATE guard_queue SET state='processing' WHERE id=?", (ident,))
    try:
        item = json.loads(verification._cipher(CIPHER).decrypt(row["payload"]))
        result = scan(db, cfg["nodes"], item["text"], cfg["scanners"])
        _store(db, cfg, item, result, ident)
        _count(db, "processed")
    except (Conflict, InvalidToken, ValueError):
        failed = row["tries"] >= 2
        with privacy.vault(db, True) as c:
            c.execute("""UPDATE guard_queue SET state=?,tries=tries+1,after_at=?,
                payload=CASE WHEN ? THEN X'' ELSE payload END WHERE id=?""",
                ("failed" if failed else "retry", now + 3, failed, ident))
        if failed:
            _count(db, "failed")
    return True


async def worker_loop():
    from core import portal_state
    tasks = set()
    try:
        while True:
            db = portal_state.USER_DB
            cfg = settings(db)
            if cfg["enabled"] and not cfg["blocking"]:
                with privacy.vault(db) as c:
                    count = c.execute("""SELECT count(*) FROM guard_queue WHERE state IN ('queued','retry')
                                       AND after_at<=?""", (int(time.time()),)).fetchone()[0]
                for _ in range(min(count, cfg["workers"] - len(tasks))):
                    task = asyncio.create_task(asyncio.to_thread(process, db, cfg))
                    tasks.add(task)
                    task.add_done_callback(tasks.discard)
            await asyncio.sleep(0.2 if cfg["enabled"] else 1)
    finally:
        await asyncio.gather(*tasks, return_exceptions=True)


def runtime(db):
    counts, states, lock = _state(db)
    with privacy.vault(db) as c:
        queue = dict(c.execute("SELECT state,count(*) FROM guard_queue GROUP BY state"))
    with lock:
        return dict(metrics=dict(counts), nodes=dict(states), queue=queue)


def _where(filters):
    sql, args = ["expires>?"], [int(time.time())]
    for k in ("uid", "gid", "key_id", "decision", "risk", "endpoint"):
        if filters.get(k) is not None:
            sql.append(k + "=?")
            args.append(filters[k])
    for name, op in (("start", ">="), ("end", "<=")):
        if filters.get(name):
            sql.append("at" + op + "?")
            args.append(filters[name])
    if filters.get("q"):
        sql.append("(instr(rid,?) OR instr(digest,?) OR instr(model,?) OR instr(meta,?))")
        args += [filters["q"]] * 4
    return " WHERE " + " AND ".join(sql), args


def events(db, filters, offset):
    where, args = _where(filters)
    with privacy.vault(db) as c:
        total = c.execute("SELECT count(*) FROM guard_events" + where, args).fetchone()[0]
        rows = c.execute("""SELECT id,at,uid,gid,key_id,endpoint,model,rid,digest,decision,risk,meta,owner
                        FROM guard_events""" + where + " ORDER BY id DESC LIMIT 20 OFFSET ?", (*args, offset))
        items = [dict(r) for r in rows]
    c = db._conn()
    for item in items:
        item["meta"] = json.loads(item["meta"])
        account = c.execute("SELECT id,created_at,aff_code,display_name,email FROM users WHERE id=?", (item["uid"],)).fetchone()
        owner = item.pop("owner")
        if account and privacy.identity(account) == owner:
            item.update(name=account["display_name"], email=account["email"])
            key = c.execute("SELECT name FROM api_keys WHERE user_id=? AND id=?", (item["uid"], item["key_id"])).fetchone()
            item["key_name"] = key[0] if key else None
    return {"items": items, "total": total}


def detail(db, actor, ident):
    with privacy.vault(db, True) as c:
        row = c.execute("SELECT prompt,meta FROM guard_events WHERE id=? AND expires>?",
                        (ident, int(time.time()))).fetchone()
        if not row:
            raise HTTPException(404, "事件不存在或已到期")
        try:
            prompt = verification._cipher(CIPHER).decrypt(row["prompt"]).decode()
        except InvalidToken as exc:
            raise Conflict("事件无法解密，请核对站点密钥") from exc
        privacy.log(c, privacy.identity(actor), "guard_detail", str(ident))
    return {"prompt": prompt, "meta": json.loads(row["meta"])}


def delete_events(db, actor, filters, ids, token=None):
    owner = privacy.identity(actor)
    where, args = _where(filters)
    if ids:
        where += " AND id IN (" + ",".join("?" for _ in ids) + ")"
        args += ids
    now = int(time.time())
    scope = _dump([filters, ids])
    with privacy.vault(db, True) as c:
        if not token:
            count, high = c.execute("SELECT count(*),coalesce(max(id),0) FROM guard_events"+where, args).fetchone()
            token = secrets.token_urlsafe(24)
            c.execute("INSERT INTO approvals VALUES(?,?,?,'guard',?,?)", (token, owner, now+300, scope, str(high)))
            return {"count": count, "high": high, "preview_id": token, "expires": now+300}
        row = c.execute("""SELECT targets FROM approvals WHERE token=? AND owner=? AND operation='guard'
            AND scope=? AND expires>?""", (token, owner, scope, now)).fetchone()
        if not row:
            raise Conflict("筛选条件已变化或确认已过期，请重新预览")
        deleted = c.execute("DELETE FROM guard_events"+where+" AND id<=?", (*args, int(row[0]))).rowcount
        c.execute("DELETE FROM approvals WHERE token=?", (token,))
        privacy.log(c, owner, "guard_delete", str(deleted))
        return {"deleted": deleted}
