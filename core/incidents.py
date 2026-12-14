"""以模型巡检事实维护软件事件，公开信息只包含型号和固定状态。"""
import time

import config

SCHEMA = """
CREATE TABLE IF NOT EXISTS service_incidents (
    id INTEGER PRIMARY KEY, channel TEXT NOT NULL, model TEXT NOT NULL, state TEXT NOT NULL,
    signal TEXT NOT NULL, started_at INTEGER NOT NULL, last_at INTEGER NOT NULL, last_probe INTEGER NOT NULL,
    occurrences INTEGER NOT NULL, owner INTEGER, revision INTEGER NOT NULL, closed_at INTEGER);
CREATE UNIQUE INDEX IF NOT EXISTS ux_service_open ON service_incidents(channel,model) WHERE closed_at IS NULL;
CREATE TABLE IF NOT EXISTS incident_events (
    id INTEGER PRIMARY KEY, incident_id INTEGER NOT NULL, action TEXT NOT NULL, at INTEGER NOT NULL,
    actor_id INTEGER, note TEXT NOT NULL DEFAULT '', delivery TEXT);
CREATE INDEX IF NOT EXISTS ix_incident_events ON incident_events(incident_id,id);
CREATE TABLE IF NOT EXISTS status_publications (
    id INTEGER PRIMARY KEY, model TEXT NOT NULL, state TEXT NOT NULL, at INTEGER NOT NULL,
    actor_id INTEGER NOT NULL, incident_id INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS ix_status_model ON status_publications(model,id);
"""


def append(c, incident, action, at, actor=None, note="", delivery=None):
    return c.execute("""INSERT INTO incident_events(incident_id,action,at,actor_id,note,delivery)
                        VALUES(?,?,?,?,?,?)""", (incident, action, at, actor, note, delivery)).lastrowid


def signal(ok, latency, ttft):
    if ok is None:
        return "unknown"
    if ok != 1:
        return "empty" if ok == -1 else "failed"
    return "slow" if (ttft or latency or 0) > config.MODEL_STATUS_SLOW_MS else "ok"


def observe(c, channel, model, probe_id, checked_at, ok, latency, ttft):
    # 旧检测补录依然保留历史，但不能覆盖当前状态。
    if c.execute("""SELECT 1 FROM model_status WHERE channel=? AND model=? AND checked_at>? LIMIT 1""",
                 (channel, model, checked_at)).fetchone():
        return None
    kind = signal(ok, latency, ttft)
    row = c.execute("""SELECT * FROM service_incidents WHERE channel=? AND model=? AND closed_at IS NULL""",
                    (channel, model)).fetchone()
    if not row:
        if kind == "ok":
            return None
        ident = c.execute("""INSERT INTO service_incidents(channel,model,state,signal,started_at,last_at,
            last_probe,occurrences,revision) VALUES(?,?,'open',?,?,?,?,1,1)""",
            (channel, model, kind, checked_at, checked_at, probe_id)).lastrowid
        return append(c, ident, kind, checked_at)
    state = row["state"]
    if kind == "ok":
        state = "verifying"
    elif state == "verifying":
        state = "ack" if row["owner"] else "open"
    changed = row["signal"] != kind
    c.execute("""UPDATE service_incidents SET signal=?, state=?, last_at=?, last_probe=?,
        occurrences=occurrences+?, revision=revision+? WHERE id=?""",
        (kind, state, checked_at, probe_id, int(kind != "ok"), int(changed), row["id"]))
    if changed:
        return append(c, row["id"], kind, checked_at)
    return None


def publication_state(c, model):
    active = c.execute("SELECT signal FROM service_incidents WHERE model=? AND closed_at IS NULL",
                       (model,)).fetchall()
    if not active:
        return "restored"
    if any(r["signal"] in ("empty", "failed") for r in active):
        return "disruption"
    return "degraded" if any(r["signal"] == "slow" for r in active) else "verifying"


def transition(c, row, actor, action, note, assignee=None, expected=None):
    now = int(time.time())
    state, owner, closed = row["state"], row["owner"], row["closed_at"]
    if action == "publish":
        current = publication_state(c, row["model"])
        if current != expected:
            raise ValueError("公开状态已变化，请刷新预览")
        c.execute("""INSERT INTO status_publications(model,state,at,actor_id,incident_id)
                     VALUES (?,?,?,?,?)""", (row["model"], current, now, actor, row["id"]))
        note = current
    elif closed is not None:
        raise ValueError("该事件已关闭")
    elif action == "ack":
        if state != "open":
            raise ValueError("该事件不在待确认状态")
        state, owner = "ack", actor
    elif action == "assign":
        owner = assignee
        if state == "open":
            state = "ack"
        note = f"#{assignee} {note}"
    elif action == "resolve":
        if state != "verifying" or not note:
            raise ValueError("须等待巡检恢复，并填写用户侧复核结果")
        if now - row["last_at"] > freshness():
            raise ValueError("恢复探测已过期，请重新检测")
        state, closed = "closed", now
    elif action != "note" or not note:
        raise ValueError("请填写处理记录")
    c.execute("UPDATE service_incidents SET state=?,owner=?,closed_at=?,revision=revision+1 WHERE id=?",
              (state, owner, closed, row["id"]))
    append(c, row["id"], action, now, actor, note)


def freshness():
    return max(300, int(config.MODEL_STATUS_INTERVAL or 0) * 2)


def public_rows(db, names, *, latest=None, options=None):
    from core import adapter, model_status
    enabled = adapter.enabled_adapters()
    options = options or model_status.settings(db)
    probes = {(n, m) for n, ad in enabled.items() if getattr(ad, "kind", "") != "generation"
              for m in model_status.monitored_models(ad, options["models"]) if adapter.route_enabled(n, m)}
    by_model = {}
    for row in db.latest_model_status() if latest is None else latest:
        if (row["channel"], row["model"]) in probes:
            by_model.setdefault(row["model"], []).append(row)
    now = int(time.time())
    with db._conn() as c:
        published = {r["model"]: r for r in c.execute("""SELECT * FROM status_publications
            WHERE id IN (SELECT max(id) FROM status_publications GROUP BY model)""")}
    result = []
    for model in sorted(names):
        rows = by_model.get(model, [])
        checked = max((r["checked_at"] for r in rows), default=None)
        grades = [signal(r["ok"], r["latency_ms"], r["ttft_ms"]) for r in rows
                  if now - r["checked_at"] <= max(300, options["interval"] * 2)]
        grade = next((s for s in ("ok", "slow", "failed", "empty") if s in grades),
                     "stale" if checked else "unknown")
        release = published.get(model)
        result.append({"model": model, "status": grade, "checked_at": checked,
                       "notice": release["state"] if release else None,
                       "published_at": release["at"] if release else None})
    return result
