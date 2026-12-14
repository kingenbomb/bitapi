"""客户与员工共用案件编号。内部消息、文件、只读审计各自校验可见范围。"""

import base64
import binascii
import hashlib
import json
import time
from pathlib import PurePath

from core import workforce
from core.wallet import Conflict, _dump

SCHEMA = """
CREATE TABLE IF NOT EXISTS service_cases(
 id INTEGER PRIMARY KEY,kind TEXT NOT NULL, user_id INTEGER, creator INTEGER NOT NULL,
 title TEXT NOT NULL, category TEXT NOT NULL, statement TEXT NOT NULL, expected TEXT NOT NULL,
 order_no TEXT, request_id TEXT, external_ref TEXT, parent_id INTEGER, evidence TEXT NOT NULL,
 state TEXT NOT NULL, assignee INTEGER, priority TEXT NOT NULL DEFAULT 'normal',
 revision INTEGER NOT NULL DEFAULT 1, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS ix_cases_owner ON service_cases(user_id,kind,id);
CREATE INDEX IF NOT EXISTS ix_cases_queue ON service_cases(kind,state,assignee,id);
CREATE INDEX IF NOT EXISTS ix_cases_request ON service_cases(user_id,request_id);
CREATE INDEX IF NOT EXISTS ix_cases_order ON service_cases(order_no);
CREATE UNIQUE INDEX IF NOT EXISTS ix_cases_external ON service_cases(kind,external_ref) WHERE external_ref IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS ix_disputed_usage ON service_cases(user_id,request_id) WHERE kind='dispute';
CREATE TABLE IF NOT EXISTS service_submissions(
 actor INTEGER NOT NULL, submission TEXT NOT NULL, digest TEXT NOT NULL, ids TEXT NOT NULL,
 PRIMARY KEY(actor,submission));
CREATE TABLE IF NOT EXISTS case_events(
 id INTEGER PRIMARY KEY,case_id INTEGER NOT NULL,actor INTEGER NOT NULL, staff INTEGER NOT NULL,
 private INTEGER NOT NULL, action TEXT NOT NULL, note TEXT NOT NULL, previous TEXT NOT NULL,
 state TEXT NOT NULL, details TEXT NOT NULL, created_at INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS ix_case_events ON case_events(case_id,id);
CREATE TABLE IF NOT EXISTS case_files(
 event_id INTEGER PRIMARY KEY,name TEXT NOT NULL, digest TEXT NOT NULL, size INTEGER NOT NULL, content BLOB NOT NULL);
CREATE TABLE IF NOT EXISTS case_views(
 case_id INTEGER NOT NULL,user_id INTEGER NOT NULL,staff INTEGER NOT NULL,last_event INTEGER NOT NULL,
 PRIMARY KEY(case_id,user_id,staff));
CREATE TABLE IF NOT EXISTS case_topics(
 case_id INTEGER PRIMARY KEY,topic TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS case_notices(
 case_id INTEGER PRIMARY KEY,address_hash TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS case_audit(
 id INTEGER PRIMARY KEY,case_id INTEGER NOT NULL,actor INTEGER NOT NULL,staff INTEGER NOT NULL,
 action TEXT NOT NULL, result TEXT NOT NULL, at INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS ix_case_audit ON case_audit(case_id,id);
"""

PERSONAL = ("ticket", "refund", "invoice", "dispute")
FINANCE = ("refund", "invoice", "dispute", "complaint", "chargeback", "difference")
CLOSED = ("closed", "rejected", "refunded", "issued", "red", "corrected", "won", "lost", "explained")
MESSAGE_STATES = ("open", "working", "waiting", "answered", "resolved")
TOPICS = ("payment", "subscription", "model", "security", "invoice", "exit", "other")


class Forbidden(Exception):
    pass


def check(ok, message):
    if not ok:
        raise Conflict(message)


def caps(c, actor):
    user = c.execute("SELECT role,status FROM users WHERE id=?", (actor,)).fetchone()
    if not user or user["status"] != "active":
        raise Forbidden
    if user["role"] == "admin":
        return workforce.CAPABILITIES | {"case_audit", "review"}
    return set(workforce.access(c, actor)["capabilities"])


def can_handle(perms, kind):
    if "desk" not in perms:
        return False
    if kind == "ticket":
        return "tickets" in perms
    return kind in FINANCE and {"care", "amounts"} <= perms


def require(perms, *needed):
    if not set(needed) <= perms:
        raise Forbidden


def affiliated(c, uid, actor):
    return (uid or 0) < 0 and c.execute(
        "SELECT 1 FROM org_members WHERE org_id=? AND user_id=? AND ended IS NULL",
        (-uid, actor)).fetchone() is not None


def visible(c, cid, actor, staff):
    r = c.execute("SELECT * FROM service_cases WHERE id=?", (cid,)).fetchone()
    permissions = caps(c, actor)
    if (
        not r
        or (staff and (r["user_id"] == actor or not can_handle(permissions, r["kind"])))
        or (staff and affiliated(c, r["user_id"], actor))
        or (not staff and (r["user_id"] != actor or r["kind"] not in PERSONAL))
    ):
        raise Forbidden
    return dict(r), permissions


def audit(c, cid, actor, staff, action, result="ok"):
    c.execute(
        "INSERT INTO case_audit(case_id,actor,staff,action,result,at) VALUES(?,?,?,?,?,?)",
        (cid, actor, staff, action, result, int(time.time())),
    )


def attachment(c, event, file):
    name = file.name
    check(not any(t in name for t in ("/", "\\", ":", "\x00", "\r", "\n")), "附件名称无效")
    ext = PurePath(name).suffix.lower()
    try:
        raw = base64.b64decode(file.content, validate=True)
    except (binascii.Error, ValueError) as exc:
        raise Conflict("附件编码无效") from exc
    check(0 < len(raw) <= 2 * 1024 * 1024, "单个附件须在 2 MB 以内且不能为空")
    signatures = {
        ".pdf": b"%PDF-",
        ".png": b"\x89PNG\r\n\x1a\n",
        ".jpg": b"\xff\xd8\xff",
        ".jpeg": b"\xff\xd8\xff",
    }
    if ext == ".txt":
        try:
            raw.decode("utf8")
        except UnicodeError as exc:
            raise Conflict("请上传 UTF-8 文本") from exc
        check(b"\0" not in raw, "请上传纯文本")
    else:
        check(ext in signatures and raw.startswith(signatures[ext]), "文件内容与支持的图片、PDF 格式不符")
    c.execute(
        "INSERT INTO case_files VALUES(?,?,?,?,?)",
        (event, name, hashlib.sha256(raw).hexdigest(), len(raw), raw),
    )


def seen(c, cid, actor, staff, event):
    c.execute(
        """INSERT INTO case_views VALUES(?,?,?,?) ON CONFLICT(case_id,user_id,staff)
      DO UPDATE SET last_event=MAX(last_event,excluded.last_event)""",
        (cid, actor, staff, event),
    )


def emit(c, r, actor, staff, action, note, *, state=None, private=False, details=None, file=None):
    now = int(time.time())
    new = state or r["state"]
    eid = c.execute(
        """INSERT INTO case_events(case_id,actor,staff,private,action,note,previous,state,details,created_at)
       VALUES(?,?,?,?,?,?,?,?,?,?)""",
        (r["id"], actor, staff, private, action, note, r["state"], new, _dump(details or {}), now),
    ).lastrowid
    if file:
        attachment(c, eid, file)
    if action != "create":
        c.execute(
            """UPDATE service_cases SET state=?,revision=revision+1,
              updated_at=CASE WHEN ? THEN updated_at ELSE ? END WHERE id=?""",
            (new, private, now, r["id"]),
        )
    seen(c, r["id"], actor, staff, eid)
    audit(c, r["id"], actor, staff, action)
    return eid


def create(
    c,
    actor,
    staff,
    uid,
    kind,
    title,
    text,
    *,
    category="",
    expected="",
    order=None,
    rid=None,
    evidence=None,
    external=None,
    parent=None,
    state="open",
    file=None,
):
    now = int(time.time())
    if external:
        check(
            not c.execute(
                "SELECT 1 FROM service_cases WHERE kind=? AND external_ref=?", (kind, external)
            ).fetchone(),
            "此外部编号已登记",
        )
    cid = c.execute(
        """INSERT INTO service_cases(kind,user_id,creator,title,category,statement,expected,order_no,
      request_id,external_ref,parent_id,evidence,state,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)""",
        (
            kind,
            uid,
            actor,
            title,
            category,
            text,
            expected,
            order,
            rid,
            external,
            parent,
            _dump(evidence or {}),
            state,
            now,
            now,
        ),
    ).lastrowid
    emit(c, {"id": cid, "state": state}, actor, staff, "create", text, file=file)
    return cid


def owned_request(c, uid, rid):
    from core.user_db import USAGE_REQUEST_SQL

    rows = c.execute(
        f"""SELECT id,model,input_tokens,output_tokens,created_at,actual_cost,cost,pricing_snapshot,
       token_source FROM usage_logs WHERE user_id=? AND ({USAGE_REQUEST_SQL})=? LIMIT 2""",
        (uid, rid),
    ).fetchall()
    check(len(rows) == 1, "未找到唯一的本人调用记录，请核对请求编号")
    r = dict(rows[0])
    snap = json.loads(r.pop("pricing_snapshot") or "{}")
    r["pricing"] = {
        k: v
        for k, v in snap.items()
        if k.endswith("_price")
        or k
        in (
            "rate_multiplier",
            "tier",
            "mode",
            "policy",
            "units",
            "pricing_id",
            "model_pattern",
            "source",
            "pricing_model",
            "total_ctx",
            "long_threshold",
            "cache_write_12h_tokens",
            "cache_write_30m_tokens",
            "cache_read_tokens",
            "cache_write_tokens",
            "subscription",
            "end_reason",
        )
    }
    hold = c.execute(
        """SELECT id,paid,gift_used,policy FROM wallet_holds WHERE user_id=? AND request_id=?
       AND usage_id=? AND state='settled'""",
        (uid, rid, r["id"]),
    ).fetchone()
    ledger = c.execute(
        """SELECT id,amount FROM credit_ledger WHERE user_id=? AND reason='usage'
        AND idem_key=?""",
        (uid, snap.get("ledger_key") or f"usage:{rid}"),
    ).fetchone()
    if ledger:
        r.update(ledger_id=ledger["id"], debit=-ledger["amount"])
    if hold:
        r.update(hold_id=hold["id"], gift=hold["gift_used"] or 0)
    return r


def open_personal(c, uid, req, *, actor=None):
    check(req.kind in ("ticket", "refund", "dispute"), "不支持的诉求")
    check(req.title and req.note, "请填写主题和原始说明")
    check(req.category in TOPICS, "请选择问题类型")
    evidence = {}
    if req.order_no:
        check(
            c.execute(
                "SELECT 1 FROM orders WHERE user_id=? AND out_trade_no=?", (uid, req.order_no)
            ).fetchone(),
            "未找到本人订单",
        )
    if req.request_id:
        usage = owned_request(c, uid, req.request_id)
        if req.kind == "dispute":
            check(
                not c.execute(
                    """SELECT 1 FROM service_cases WHERE kind='dispute' AND user_id=? AND request_id=?""",
                    (uid, req.request_id),
                ).fetchone(),
                "该请求已有争议，请查看原记录",
            )
            evidence = usage
        else:
            evidence = {"model": usage["model"], "usage_id": usage["id"]}
    if req.kind == "dispute":
        check(req.request_id and not req.order_no, "计费争议需绑定一笔本人调用")
    if req.kind == "refund":
        check(req.expected, "请说明期望的处理结果")
        check(req.order_no or req.balance, "请指定原充值订单或选择未消费余额退款")
        check(not (req.order_no and req.balance), "请选择一种退款范围")
        evidence.update(balance=req.balance, requested=req.amount)
    cid = create(
        c,
        actor or uid,
        False,
        uid,
        req.kind,
        req.title,
        req.note,
        category=req.category,
        expected=req.expected,
        order=req.order_no,
        rid=req.request_id,
        evidence=evidence,
        file=req.file,
    )
    if req.notify:
        check(can_notify(c, uid), "请先验证邮箱并确认站点已配置邮件服务")
        email = c.execute("SELECT email FROM users WHERE id=?", (uid,)).fetchone()[0]
        c.execute("INSERT INTO case_notices VALUES(?,?)", (cid, hashlib.sha256(email.encode()).hexdigest()))
    return cid


def can_notify(c, uid):
    from core import mailer, site_settings

    contact = c.execute(
        """SELECT email FROM users WHERE id=? AND status='active'
          AND email_verified_at>0""",
        (uid,),
    ).fetchone()
    return bool(contact and contact[0] and site_settings.site_url() and mailer.configured())


def notify_reply(db, cid, uid, eid):
    """公开回复已提交后再读取订阅。收件地址变更后不沿用旧授权。"""
    from core import delivery, mailer

    with db._conn() as c:
        row = c.execute(
            """SELECT u.email,n.address_hash FROM case_notices n
            JOIN service_cases s ON s.id=n.case_id JOIN users u ON u.id=s.user_id
            WHERE n.case_id=? AND s.user_id=?""",
            (cid, uid),
        ).fetchone()
        if (
            not row
            or not can_notify(c, uid)
            or hashlib.sha256(row["email"].encode()).hexdigest() != row["address_hash"]
        ):
            return
    try:
        delivery.deliver(db,"ticket",row["email"],ref="event:"+str(eid),target=cid)
    except mailer.MailError:
        # 提醒失败不改变已提交的回复，也不能让经办人误以为需重发回复。
        return


def customer_action(c, r, actor, req):
    check(r["state"] in (*MESSAGE_STATES, "draft"), "此阶段无法追加或关闭，请查看处理结果")
    if req.action == "close":
        check(r["kind"] in ("ticket", "refund", "dispute") and not req.file, "当前不可关闭")
        state = "closed"
    else:
        check(req.action == "reply" and req.note, "请填写补充说明")
        state = "working" if r["assignee"] else "open"
    emit(c, r, actor, False, req.action, req.note or "客户确认关闭", state=state, file=req.file)


def staff_action(c, r, actor, perms, req):
    """通用的队列和沟通动作。资金决定由各领域单独处理。"""
    a = req.action
    if a not in (
        "claim",
        "assign",
        "priority",
        "note",
        "reply",
        "ask",
        "resolve",
        "close",
        "explain",
        "classify",
    ):
        return False
    kind = r["kind"]
    check(r["state"] not in CLOSED, "案件已结束")
    if kind != "ticket":
        require(perms, "prepare_case")
    check(a == "claim" or req.note, "请填写处理依据或回复")
    state = None
    details = {}
    private = a in ("claim", "assign", "note", "priority", "classify")
    if a in ("claim", "assign"):
        target = actor if a == "claim" else req.assignee
        if a == "claim":
            check(not r["assignee"], "已有处理人，请使用转派")
        check(
            target and target not in (r["assignee"], r["user_id"]) and not affiliated(c, r["user_id"], target) and can_handle(caps(c, target), kind),
            "请选择有权处理此类案件的其他员工",
        )
        if kind != "ticket":
            require(caps(c, target), "prepare_case")
        details = {"before": r["assignee"], "after": target}
        c.execute("UPDATE service_cases SET assignee=? WHERE id=?", (target, r["id"]))
        if a == "claim" and r["state"] == "open":
            state = "working"
            private = False
    elif a == "note":
        pass
    else:
        check(r["assignee"] == actor, "仅当前处理人可执行，请先认领")
        check(r["state"] in MESSAGE_STATES, "当前阶段不可执行此操作")
        if a == "classify":
            check(kind == "refund" and req.topic in TOPICS, "请选择核实后的退款问题分类")
            before = c.execute("SELECT topic FROM case_topics WHERE case_id=?", (r["id"],)).fetchone()
            details = {"before": before[0] if before else r["category"], "after": req.topic}
            c.execute(
                """INSERT INTO case_topics VALUES(?,?) ON CONFLICT(case_id)
                   DO UPDATE SET topic=excluded.topic""",
                (r["id"], req.topic),
            )
        elif a == "priority":
            check(
                kind == "ticket" and req.priority in ("low", "normal", "high", "urgent"), "请选择工单优先级"
            )
            details = {"before": r["priority"], "after": req.priority}
            c.execute("UPDATE service_cases SET priority=? WHERE id=?", (req.priority, r["id"]))
        elif a in ("reply", "ask", "resolve"):
            check(
                kind in ("ticket", "refund", "dispute") and (kind == "ticket" or a != "resolve"),
                "此类案件不能通过回复裁决",
            )
            state = {"reply": "answered", "ask": "waiting", "resolve": "resolved"}[a]
        else:
            check(
                kind in ("ticket", "complaint", "difference", "refund")
                and (a != "explain" or kind == "difference"),
                "需要走专门的审核流程",
            )
            state = "explained" if a == "explain" else "closed"
    emit(
        c,
        r,
        actor,
        True,
        a,
        req.note or "已由专员受理",
        state=state,
        private=private,
        details=details,
        file=req.file,
    )
    return True


def messages(c, cid, staff):
    rows = c.execute(
        """SELECT e.id,e.actor,e.staff,e.action,e.note,e.private,e.previous,e.state,e.details,e.created_at,
        f.name,f.size,f.digest FROM case_events e LEFT JOIN case_files f ON e.id=f.event_id
        WHERE e.case_id=? AND (? OR e.private=0) ORDER BY e.id""",
        (cid, staff),
    )
    events = []
    for row in rows:
        item = dict(row)
        details = json.loads(item.pop("details"))
        if staff:
            item["details"] = details
        else:
            item.pop("actor")
            for field in ("previous", "state"):
                if item[field] == "draft":
                    item[field] = "working"
        events.append(item)
    return events


def read_file(c, r, event, actor, staff):
    file = c.execute(
        """SELECT f.* FROM case_files f JOIN case_events e ON e.id=f.event_id
        WHERE e.case_id=? AND e.id=? AND (? OR e.private=0)""",
        (r["id"], event, staff),
    ).fetchone()
    if not file:
        raise Forbidden
    audit(c, r["id"], actor, staff, "download:" + str(event))
    return file
