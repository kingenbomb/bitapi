"""客服队列、跨业务编号与按岗位授权汇总的待办。"""

import json
import sqlite3

from core import cases, refundable, site_release
from core.cases import check, require

COLUMNS = """s.id,s.kind,s.title,s.category,s.order_no,s.request_id,s.state,s.created_at,s.updated_at"""


def kinds(perms, staff):
    return (
        [k for k in ("ticket", *cases.FINANCE) if cases.can_handle(perms, k)]
        if staff
        else list(cases.PERSONAL)
    )


def queue(c, actor, staff, query):
    perms = cases.caps(c, actor)
    allowed = kinds(perms, staff)
    if staff:
        require(perms, "desk")
    if query.kind and query.kind not in allowed:
        raise cases.Forbidden
    conditions = []
    args = []
    if staff:
        conditions.append("s.kind IN (" + ",".join("?" for _ in allowed) + ")")
        args.extend(allowed)
        conditions.append("s.user_id IS NOT ?")
        args.append(actor)
        conditions.append("NOT EXISTS(SELECT 1 FROM org_members m WHERE m.org_id=-s.user_id AND m.user_id=? AND m.ended IS NULL)")
        args.append(actor)
        if query.owner == "mine":
            conditions.append("s.assignee=?")
            args.append(actor)
        elif query.owner == "unassigned":
            conditions.append("s.assignee IS NULL")
        if query.uid:
            conditions.append("s.user_id=?")
            args.append(query.uid)
        if query.org_id:
            conditions.append("s.user_id=?")
            args.append(-query.org_id)
    else:
        conditions.append("s.user_id=? AND s.kind IN ('ticket','invoice','refund','dispute')")
        args.append(actor)
    for k in ("kind", "state", "category"):
        v = getattr(query, k)
        if v:
            column = (
                "CASE WHEN s.state='draft' THEN 'working' ELSE s.state END"
                if k == "state" and not staff
                else "s." + k
            )
            if staff and k == "category":
                column = "COALESCE((SELECT topic FROM case_topics WHERE case_id=s.id),s.category)"
            conditions.append(column + "=?")
            args.append(v)
    if query.batch:
        check(staff and "difference" in allowed, "无权查看对账批次")
        conditions.append("s.kind='difference' AND json_extract(s.evidence,'$.batch')=?")
        args.append(query.batch)
    text = query.q.strip()
    if text:
        conditions.append("""(CAST(s.id AS TEXT)=? OR instr(lower(s.title),lower(?)) OR s.order_no=? OR
          s.request_id=? OR s.external_ref=? OR EXISTS(SELECT 1 FROM service_locks l JOIN orders o
             ON o.id=l.order_id WHERE l.case_id=s.id AND (o.out_trade_no=? OR l.execution=?))
          OR EXISTS(SELECT 1 FROM service_invoices i WHERE i.case_id=s.id AND (i.document=? OR i.red_document=?)))""")
        args.extend([text] * 9)
    if query.pending:
        conditions.append("s.state NOT IN (" + ",".join("?" for _ in cases.CLOSED) + ")")
        args.extend(cases.CLOSED)
    where = " FROM service_cases s WHERE " + " AND ".join(conditions)
    total = c.execute("SELECT COUNT(*)" + where, args).fetchone()[0]
    cols = (
        COLUMNS + ",s.assignee,s.priority,s.user_id,s.external_ref,s.revision,s.creator"
        if staff
        else COLUMNS.replace("s.state", "CASE WHEN s.state='draft' THEN 'working' ELSE s.state END state")
    )
    items = [
        dict(r)
        for r in c.execute(
            f"""SELECT {cols},
        EXISTS(SELECT 1 FROM case_events e WHERE e.case_id=s.id AND (? OR e.private=0)
         AND e.actor<>? AND e.id>COALESCE((SELECT last_event FROM case_views v
           WHERE v.case_id=s.id AND v.user_id=? AND v.staff=?),0)) unread
        """
            + where
            + " ORDER BY s.id DESC LIMIT 20 OFFSET ?",
            (staff, actor, actor, staff, *args, query.offset),
        )
    ]
    for item in items:
        if staff:
            options = actions(c, item, perms, actor, True)
            item["primary"] = next(
                (a for a in options if a not in ("assign", "note", "priority", "red")), None
            )
            item.pop("creator")
        if item["kind"] == "difference":
            item["batch"] = c.execute(
                "SELECT json_extract(evidence,'$.batch') FROM service_cases WHERE id=?", (item["id"],)
            ).fetchone()[0]
    return {
        "total": total,
        "items": items,
        "kinds": allowed,
        "actor": actor,
        "permissions": sorted(perms) if staff else [],
        "can_notify": not staff and cases.can_notify(c, actor),
    }


def team(c, kind, uid):
    choices = []
    for u in c.execute("""SELECT id FROM users WHERE status='active'
        AND (role='admin' OR id IN (SELECT user_id FROM staff_access)) ORDER BY id"""):
        permissions = cases.caps(c, u[0])
        if (
            u[0] != uid and not cases.affiliated(c, uid, u[0])
            and cases.can_handle(permissions, kind)
            and (kind == "ticket" or "prepare_case" in permissions)
        ):
            choices.append(u[0])
    return choices


def detail(c, r, actor, staff, perms):
    cid = r["id"]
    obj = dict(r)
    obj["evidence"] = json.loads(r["evidence"])
    obj["events"] = cases.messages(c, cid, staff)
    obj["actions"] = []
    obj["files"] = [
        dict(event_id=e["id"], name=e["name"], size=e["size"]) for e in obj["events"] if e["name"]
    ]
    if staff:
        obj["team"] = team(c, r["kind"], r["user_id"])
        if r["kind"] == "refund":
            topic = c.execute("SELECT topic FROM case_topics WHERE case_id=?", (cid,)).fetchone()
            obj["topic"] = topic[0] if topic else r["category"]
    else:
        for k in ("assignee", "priority", "creator", "user_id", "external_ref", "revision"):
            obj.pop(k)
        if obj["state"] == "draft":
            obj["state"] = "working"
    if r["kind"] != "ticket":
        fields = (
            "out_trade_no",
            "amount",
            "unit",
            "paid",
            "state",
            "locked",
            "execution",
            "receipt",
            "ledger_id",
            "provider",
        )
        obj["lines"] = [{k: l[k] for k in fields} for l in refundable.lines(c, cid)]
        if r["kind"] == "invoice":
            obj["invoice"] = dict(
                c.execute("SELECT * FROM service_invoices WHERE case_id=?", (cid,)).fetchone()
            )
        decision = c.execute("SELECT * FROM service_decisions WHERE case_id=?", (cid,)).fetchone()
        if decision and staff and (decision["decision"] or r["state"] in ("draft", "review")):
            obj["decision"] = dict(decision)
        elif decision and decision["decision"]:
            obj["decision"] = {k: decision[k] for k in ("decision", "amount", "reviewed_at", "ledger_id")}
        if r["kind"] == "refund" and staff and r["state"] in (*cases.MESSAGE_STATES, "draft"):
            basis = refundable.facts(c, r["user_id"])
            obj["basis"] = [
                o
                for o in basis["items"]
                if o["kind"] == "recharge" and (not r["order_no"] or r["order_no"] == o["out_trade_no"])
            ]
            obj["limit"] = basis["refundable"]
            if r["order_no"]:
                obj["limit"] = sum(i["refundable"] for i in obj["basis"])
            if obj["evidence"].get("requested"):
                obj["limit"] = min(obj["limit"], obj["evidence"]["requested"])
    obj["actions"] = actions(c, r, perms, actor, staff)
    return obj


def actions(c, r, perms, actor, staff):
    kind, state = r["kind"], r["state"]
    decisions = c.execute("SELECT * FROM service_decisions WHERE case_id=?", (r["id"],)).fetchone()
    if (
        state == "red"
        and kind == "invoice"
        and site_release.enabled(c, "invoices")
        and not c.execute(
            """SELECT id FROM service_cases
      WHERE parent_id=? AND kind='invoice' AND state<>'rejected'""",
            (r["id"],),
        ).fetchone()
    ):
        return ["reissue"] if not staff or ("prepare_case" in perms and actor != r["user_id"] and (r["user_id"] or 0) >= 0) else []
    if not staff:
        return ["reply", "close"] if state in (*cases.MESSAGE_STATES, "draft") and kind != "invoice" else []
    if r["user_id"] == actor:
        return []
    if state == "issued" and "review_case" in perms:
        return ["red"]
    if state in cases.CLOSED:
        return []
    choices = []
    handler = r["assignee"] == actor
    maker = "prepare_case" in perms
    if kind == "ticket" or maker:
        if not r["assignee"]:
            choices.append("claim")
        choices.extend(["assign", "note"])
        if handler and state in cases.MESSAGE_STATES:
            if kind in ("ticket", "refund", "dispute"):
                choices.extend(["reply", "ask"])
            if kind == "ticket":
                choices.extend(["priority", "resolve", "close"])
            if kind == "refund":
                choices.append("classify")
            if kind in ("refund", "complaint", "difference"):
                choices.append("close")
            if kind == "difference":
                choices.append("explain")
        if kind == "refund" and handler and state in (*cases.MESSAGE_STATES, "draft"):
            choices.insert(0, "draft")
            if state == "draft":
                choices.append("withdraw")
                if decisions["maker"] == actor:
                    choices.insert(0, "submit")
        if kind == "chargeback" and state == "evidence":
            choices.insert(0, "evidence")
    if "review_case" in perms:
        if (
            kind in ("invoice", "refund")
            and state == "review"
            and actor != (decisions["maker"] if decisions else r["creator"])
        ):
            choices[:0] = ["approve", "reject"]
        if kind == "dispute" and state in cases.MESSAGE_STATES:
            choices[:0] = ["correct", "reject"]
        if kind == "chargeback" and state == "review" and actor != r["creator"]:
            choices[:0] = ["win", "lose"]
    if "execute_case" in perms and decisions and decisions["reviewer"] != actor:
        if kind == "refund" and state in ("approved", "failed", "unknown", "processing"):
            choices.insert(0, "query" if state in ("unknown", "processing") else "execute")
        if kind == "invoice" and state == "approved":
            choices.insert(0, "issue")
    return choices


def sources(c, actor, text, offset):
    """每个来源单独查权限和错误。只导出来源编号、状态及可进入的路径。"""
    from core.user_db import USAGE_REQUEST_SQL

    perms = cases.caps(c, actor)
    require(perms, "desk")
    results = []
    unavailable = []
    total = 0

    def fetch(label, sql, params=()):
        nonlocal total
        try:
            count = c.execute("SELECT COUNT(*) FROM (" + sql + ")", params).fetchone()[0]
            if total + count > offset and len(results) < 20:
                page = c.execute(
                    sql + " LIMIT ? OFFSET ?", (*params, 20 - len(results), max(0, offset - total))
                )
                results.extend([dict(row, source=label) for row in page])
            total += count
        except sqlite3.OperationalError:
            unavailable.append(label)

    allowed = kinds(perms, True)
    if allowed:
        sql = (
            "SELECT id,title,state,user_id,assignee FROM service_cases x WHERE kind IN ("
            + ",".join("?" for _ in allowed)
            + ")"
        )
        sql += " AND x.user_id IS NOT ?"
        sql += " AND NOT EXISTS(SELECT 1 FROM org_members m WHERE m.org_id=-x.user_id AND m.user_id=? AND m.ended IS NULL)"
        args = [*allowed, actor, actor]
        if text:
            sql += " AND (CAST(id AS TEXT)=? OR order_no=? OR request_id=? OR external_ref=?"
            args.extend([text] * 4)
            if {"care", "amounts"} <= perms:
                sql += """ OR (kind<>'ticket' AND (
                    id IN (SELECT case_id FROM service_locks l JOIN orders o ON l.order_id=o.id
                        WHERE o.out_trade_no=? OR l.execution=? OR o.payment_trade_no=? OR l.receipt=?) OR
                    id IN (SELECT case_id FROM service_invoices WHERE document=? OR red_document=?)
                    OR order_no IN (SELECT out_trade_no FROM orders WHERE payment_trade_no=?)))"""
                args.extend([text] * 7)
            sql += ")"
        else:
            sql += " AND state NOT IN (" + ",".join("?" for _ in cases.CLOSED) + ")"
            args.extend(cases.CLOSED)
        fetch("case", sql + " ORDER BY id DESC", args)
    if {"finance", "amounts"} <= perms:
        fetch(
            "receipt",
            "SELECT id,out_trade_no title,reason state FROM payment_checks WHERE reason<>'matched' AND "
            + ("(out_trade_no=? OR trade_no=?)" if text else "reviewer IS NULL")
            + " ORDER BY id DESC",
            [text, text] if text else [],
        )
        fetch(
            "order",
            "SELECT id,out_trade_no title,status state,user_id FROM orders WHERE "
            + ("(out_trade_no=? OR payment_trade_no=?)" if text else "status IN ('paid','recharging')")
            + " ORDER BY id DESC",
            [text, text] if text else [],
        )
        fetch(
            "renewal",
            """SELECT s.id,p.business_key title,r.result state,s.user_id FROM subscription_renewals r
             JOIN subscription_periods p ON p.id=r.period_id JOIN customer_subscriptions s ON s.id=p.subscription_id
             WHERE """
            + ("p.business_key=?" if text else "r.result<>'completed' AND p.id=s.current_period")
            + " ORDER BY p.id DESC",
            [text] if text else [],
        )
        if "funds" in perms:
            fetch(
                "fund",
                """SELECT id,action title,state,user_id FROM wallet_changes WHERE """
                + ("CAST(id AS TEXT)=?" if text else "state='pending'")
                + " ORDER BY id DESC",
                [text] if text else [],
            )
    if text and "traces" in perms:
        fetch(
            "usage",
            f"""SELECT id,model title,'settled' state,user_id FROM usage_logs
            WHERE ({USAGE_REQUEST_SQL})=? ORDER BY id DESC""",
            (text,),
        )
    if "incidents" in perms:
        fetch(
            "incident",
            "SELECT id,model title,state,owner assignee FROM service_incidents WHERE "
            + ("CAST(id AS TEXT)=?" if text else "closed_at IS NULL")
            + " ORDER BY id DESC",
            [text] if text else [],
        )
    if "requests" in perms or "review" in perms:
        sql = "SELECT id,action title,state,target_id user_id,actor_id assignee FROM staff_requests WHERE "
        sql += "CAST(id AS TEXT)=?" if text else "state='pending'"
        params = [text] if text else []
        if "review" not in perms:
            sql += " AND actor_id=?"
            params.append(actor)
        fetch("request", sql + " ORDER BY id DESC", params)
    return {"total": total, "items": results, "unavailable": unavailable}
