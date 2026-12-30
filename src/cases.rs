//! Customer support. Staff access is verified against current roles for every
//! queue, detail, attachment and write, separately from the customer's view.
use crate::{db::*, *};
mod finance;
pub(crate) mod invoice;
use crate::storage::Connection;
use base64::{Engine, engine::general_purpose::STANDARD};
use rusqlite::params;

const PERSONAL: [&str; 4] = ["ticket", "refund", "dispute", "invoice"];
const TOPICS: &[&str] = &[
    "quota",
    "platform",
    "ui",
    "api",
    "refund",
    "account",
    "payment",
    "subscription",
    "model",
    "security",
    "invoice",
    "exit",
    "other",
];
const CHAT: [&str; 5] = ["open", "working", "waiting", "answered", "resolved"];
pub(crate) const FINISHED: [&str; 9] = [
    "closed",
    "rejected",
    "refunded",
    "issued",
    "red",
    "corrected",
    "won",
    "lost",
    "explained",
];
// Customer-facing groups leave the original workflow states and actions intact.
// A customer accepting a resolution is different from withdrawing an open request.
const CUSTOMER_STATUS: &str = "CASE
    WHEN s.state='closed' AND EXISTS(SELECT 1 FROM case_events e
        WHERE e.case_id=s.id AND e.action='close' AND e.staff=0 AND e.previous<>'resolved')
        THEN 'withdrawn'
    WHEN s.state IN ('waiting','answered') THEN 'reply'
    WHEN s.state IN ('resolved','closed','rejected','refunded','issued','red','corrected','won','lost','explained') THEN 'done'
    ELSE 'processing' END";
const UNREAD: &str = "EXISTS(SELECT 1 FROM case_events e WHERE e.case_id=s.id
    AND (?3=1 OR e.private=0) AND e.actor<>?2 AND e.id>
    coalesce((SELECT last_event FROM case_views v WHERE v.case_id=s.id AND v.user_id=?2 AND v.staff=?3),0))";
fn denied() -> Error {
    Error::forbidden("没有访问此记录的权限")
}
fn yes(s: &str) -> bool {
    matches!(s, "1" | "true")
}
fn field<'a>(data: &'a Value, name: &str, limit: usize) -> Result<&'a str> {
    let s = text(&data[name]).trim();
    if s.chars().count() > limit {
        return Err(Error::bad(format!("{name} 超过长度限制")));
    }
    Ok(s)
}
fn actor_row(c: &Connection, uid: i64) -> Result<Value> {
    let u = one(
        c,
        "SELECT id,role,email,email_verified_at FROM users WHERE id=? AND status='active'",
        [uid],
    )?;
    if u.is_null() {
        return Err(denied());
    }
    Ok(u)
}
struct Access {
    actor: i64,
    staff: bool,
    rights: Value,
    kinds: Vec<&'static str>,
}
impl Access {
    fn get(c: &Connection, actor: i64, staff: bool) -> Result<Self> {
        let u = actor_row(c, actor)?;
        let rights = if staff {
            staff::permissions(c, &u)?
        } else {
            json!([])
        };
        let mut kinds = vec![];
        if !staff {
            kinds.extend(PERSONAL);
        } else {
            if !api_fields::has(&rights, "desk") {
                return Err(denied());
            }
            if api_fields::has(&rights, "tickets") {
                kinds.push("ticket");
            }
            if api_fields::has(&rights, "care") && api_fields::has(&rights, "amounts") {
                kinds.extend([
                    "refund",
                    "dispute",
                    "invoice",
                    "difference",
                    "complaint",
                    "chargeback",
                ]);
            }
        }
        Ok(Self {
            actor,
            staff,
            rights,
            kinds,
        })
    }
    fn visible(&self, c: &Connection, cid: i64) -> Result<Value> {
        let item = one(
            c,
            &format!("SELECT s.*,{CUSTOMER_STATUS} status FROM service_cases s WHERE s.id=?"),
            [cid],
        )?;
        if !self.kinds.contains(&text(&item["kind"]))
            || (int(&item["user_id"]) == self.actor) == self.staff
            || (int(&item["user_id"]) <= 0
                && !(self.staff && item["kind"] == "difference" && item["user_id"].is_null()))
        {
            return Err(denied());
        }
        Ok(item)
    }
    fn actions(&self, c: &Connection, r: &Value) -> Result<Vec<&'static str>> {
        if r["kind"] == "invoice" {
            return invoice::actions(c, self, r);
        }
        let state = text(&r["state"]);
        if !self.staff {
            return Ok(if CHAT.contains(&state) || state == "draft" {
                vec!["reply", "close"]
            } else {
                vec![]
            });
        }
        if FINISHED.contains(&state) {
            return Ok(vec![]);
        }
        let maker = api_fields::has(&self.rights, "prepare_case");
        let reviewer = api_fields::has(&self.rights, "review_case");
        let ticket = r["kind"] == "ticket";
        let handler = int(&r["assignee"]) == self.actor;
        let mut result = vec![];
        if ticket || maker {
            if r["assignee"].is_null() {
                result.push("claim");
            }
            result.extend(["assign", "note"]);
            if handler && CHAT.contains(&state) {
                if matches!(text(&r["kind"]), "ticket" | "refund" | "dispute") {
                    result.extend(["reply", "ask"]);
                }
                if ticket {
                    result.extend(["priority", "resolve", "close"]);
                }
                if r["kind"] == "refund" {
                    result.extend(["classify", "close"]);
                }
                if matches!(text(&r["kind"]), "complaint" | "difference") {
                    result.push("close");
                    if r["kind"] == "difference" {
                        result.push("explain");
                    }
                }
            }
        }
        if r["kind"] == "chargeback" {
            if maker && state == "evidence" {
                result.insert(0, "evidence");
            }
            if reviewer && state == "review" && int(&r["creator"]) != self.actor {
                result.splice(0..0, ["win", "lose"]);
            }
        }
        if reviewer && r["kind"] == "dispute" && CHAT.contains(&state) {
            result.splice(0..0, ["correct", "reject"]);
        }
        if r["kind"] == "refund" {
            let d = one(
                c,
                "SELECT maker,reviewer,decision FROM service_decisions WHERE case_id=?",
                [int(&r["id"])],
            )?;
            if maker && handler && (CHAT.contains(&state) || state == "draft") {
                result.insert(0, "draft");
                if state == "draft" {
                    result.push("withdraw");
                    if int(&d["maker"]) == self.actor {
                        result.insert(0, "submit");
                    }
                }
            }
            if reviewer && state == "review" && !d.is_null() && int(&d["maker"]) != self.actor {
                result.splice(0..0, ["approve", "reject"]);
            }
            if api_fields::has(&self.rights, "execute_case")
                && d["decision"] == "approve"
                && int(&d["reviewer"]) != self.actor
            {
                match state {
                    "approved" | "failed" => result.insert(0, "execute"),
                    "unknown" | "processing" => result.insert(0, "query"),
                    _ => (),
                }
            }
        }
        Ok(result)
    }
    fn seen(&self, c: &Connection, cid: i64, eid: i64) -> Result<()> {
        c.execute("INSERT INTO case_views VALUES(?,?,?,?) ON CONFLICT(case_id,user_id,staff) DO UPDATE SET last_event=max(last_event,excluded.last_event)",
            params![cid,self.actor,self.staff,eid])?;
        Ok(())
    }
}
fn audit(
    c: &Connection,
    actor: i64,
    staff: bool,
    cid: i64,
    action: &str,
    result: &str,
) -> Result<()> {
    c.execute(
        "INSERT INTO case_audit(case_id,actor,staff,action,result,at) VALUES(?,?,?,?,?,?)",
        params![cid, actor, staff, action, result, now()],
    )?;
    Ok(())
}
fn checked<T>(
    c: &Connection,
    actor: i64,
    staff: bool,
    cid: i64,
    action: &str,
    f: impl FnOnce(&Connection, &Access, Value) -> Result<T>,
) -> Result<T> {
    let res = write(c, |tx| {
        let access = Access::get(tx, actor, staff)?;
        let r = access.visible(tx, cid)?;
        f(tx, &access, r)
    });
    if let Err(err) = &res
        && matches!(err.0, StatusCode::CONFLICT | StatusCode::FORBIDDEN)
    {
        audit(
            c,
            actor,
            staff,
            cid,
            action,
            if err.0 == StatusCode::FORBIDDEN {
                "denied"
            } else {
                "conflict"
            },
        )?;
    }
    res
}
fn notify_address(c: &Connection, u: &Value) -> Result<Option<String>> {
    Ok(
        if mail::can_notify(c, u)? && !text(&mail::config(c)?["site_url"]).is_empty() {
            Some(text(&u["email"]).into())
        } else {
            None
        },
    )
}
fn desk_scope(cx: &Call) -> Result<Option<&'static [&'static str]>> {
    if !yes(cx.query("staff")) {
        return Ok(None);
    }
    match cx.query("scope") {
        "" => Ok(None),
        "tickets" => Ok(Some(&["ticket", "refund", "dispute"])),
        "invoices" => Ok(Some(&["invoice"])),
        _ => Err(Error::bad("未知业务范围")),
    }
}
fn queue(c: &Connection, cx: &Call, mut access: Access) -> Result<Value> {
    let actor = access.actor;
    let staff = access.staff;
    if let Some(scope) = desk_scope(cx)? {
        access.kinds.retain(|kind| scope.contains(kind));
        if access.kinds.is_empty() {
            return Err(denied());
        }
    }
    let invoices = staff && cx.query("scope") == "invoices";
    let kind = match cx.query("kind") {
        "all" => "",
        s => s,
    };
    if !kind.is_empty() && !access.kinds.contains(&kind) {
        return Err(denied());
    }
    let owner = cx.query("owner");
    let mut clause = String::from(" FROM service_cases s");
    if invoices {
        clause.push_str(" LEFT JOIN service_invoices inv ON inv.case_id=s.id");
    }
    clause.push_str(" WHERE s.kind IN (SELECT value FROM json_each(?1))");
    let mut args = vec![json!(access.kinds), json!(actor), json!(staff)];
    if staff {
        clause.push_str(
            " AND ?3=1 AND ((s.user_id>0 AND s.user_id<>?2) OR (s.kind='difference' AND s.user_id IS NULL))",
        );
        match owner {
            "mine" => clause.push_str(" AND s.assignee=?2"),
            "unassigned" => clause.push_str(" AND s.assignee IS NULL"),
            _ => (),
        }
        if !cx.query("uid").is_empty() {
            clause.push_str(" AND s.user_id=?");
            args.push(json!(cx.n("uid", -1)));
        }
        if !cx.query("org_id").is_empty() {
            clause.push_str(" AND 1=0");
        }
    } else {
        // Keep the owner lookup directly indexable in both count and page queries.
        clause.push_str(" AND ?3=0 AND s.user_id=?2 AND s.user_id>0");
        if yes(cx.query("exclude_invoice")) {
            clause.push_str(" AND s.kind<>'invoice'");
        }
        let status = cx.query("status");
        if !status.is_empty() && status != "all" {
            if !matches!(status, "processing" | "reply" | "done" | "withdrawn") {
                return Err(Error::bad("未知工单状态"));
            }
            clause.push_str(&format!(" AND ({CUSTOMER_STATUS})=?"));
            args.push(json!(status));
        }
        let title = cx.query("title").trim();
        if !title.is_empty() {
            clause.push_str(" AND instr(lower(s.title),lower(?))>0");
            args.push(json!(title));
        }
    }
    if yes(cx.query("unread")) {
        clause.push_str(&format!(" AND {UNREAD}"));
    }
    if !cx.query("batch").is_empty() {
        if !staff || !access.kinds.contains(&"difference") {
            return Err(denied());
        }
        clause.push_str(" AND s.kind='difference' AND json_extract(s.evidence,'$.batch')=?");
        args.push(json!(cx.query("batch")));
    }
    let state = if staff {
        "s.state"
    } else {
        "CASE WHEN s.state='draft' THEN 'working' ELSE s.state END"
    };
    let category = if staff {
        "coalesce((SELECT topic FROM case_topics WHERE case_id=s.id),s.category)"
    } else {
        "s.category"
    };
    for (expr, val) in [
        ("s.kind", kind),
        (category, cx.query("category")),
        (state, cx.query("state")),
    ] {
        if !val.is_empty() {
            clause.push_str(&format!(" AND {expr}=?"));
            args.push(json!(val));
        }
    }
    let q = cx.query("q").trim();
    if !q.is_empty() {
        clause.push_str(" AND (CAST(s.id AS TEXT)=? OR instr(lower(s.title),lower(?))>0 OR s.order_no=? OR s.request_id=? OR s.external_ref=?
        OR EXISTS(SELECT 1 FROM service_locks l JOIN orders o ON o.id=l.order_id WHERE l.case_id=s.id AND (o.out_trade_no=? OR l.execution=?))
        OR EXISTS(SELECT 1 FROM service_invoices i WHERE i.case_id=s.id AND (i.document=? OR i.red_document=?))");
        args.extend(vec![json!(q); 9]);
        if invoices {
            clause.push_str(" OR instr(lower(inv.buyer),lower(?))>0");
            args.push(json!(q));
        }
        clause.push(')');
    }
    if yes(cx.query("pending")) {
        clause.push_str(" AND s.state NOT IN (SELECT value FROM json_each(?))");
        args.push(json!(FINISHED));
    }
    let total = scalar(
        c,
        &format!("SELECT count(*) {clause}"),
        crate::storage::params_from_iter(args.iter().map(bind)),
    )?;
    let extra = if staff {
        ",s.assignee,s.priority,s.user_id,s.external_ref,s.revision,s.creator,json_extract(s.evidence,'$.batch') batch"
    } else {
        ""
    };
    let invoice_fields = if invoices {
        ",inv.buyer,inv.total invoice_total,inv.unit,inv.document,inv.red_document"
    } else {
        ""
    };
    let sql=format!("SELECT s.id,s.kind,s.title,s.category,s.order_no,s.request_id,{state} state,s.created_at,s.updated_at{extra}{invoice_fields},
        {CUSTOMER_STATUS} status,{UNREAD} unread
        {clause} ORDER BY s.id DESC LIMIT 20 OFFSET ?");
    args.push(json!(cx.page().1));
    let mut items = rows(
        c,
        &sql,
        crate::storage::params_from_iter(args.iter().map(bind)),
    )?;
    if staff {
        for item in &mut items {
            item["primary"] = json!(
                access
                    .actions(c, item)?
                    .into_iter()
                    .find(|k| !matches!(*k, "assign" | "note" | "priority"))
            );
        }
    }
    let mut result = json!({"total":total,"items":items,"kinds":access.kinds,"actor":actor,
        "permissions":access.rights,"can_notify":false});
    if !staff {
        let user = actor_row(c, actor)?;
        if int(&user["email_verified_at"]) > 0 {
            result["email"] = user["email"].clone();
            result["can_notify"] = json!(notify_address(c, &user)?.is_some());
        }
    }
    Ok(result)
}
fn team(c: &Connection, r: &Value) -> Result<Vec<i64>> {
    let mut ids = vec![];
    for u in rows(
        c,
        "SELECT id,role FROM users WHERE status='active' AND id<>? AND (role='admin' OR id IN (SELECT user_id FROM staff_access)) ORDER BY id",
        [int(&r["user_id"])],
    )? {
        let id = int(&u["id"]);
        let rights = staff::permissions(c, &u)?;
        let needed: &[&str] = if r["kind"] == "ticket" {
            &["desk", "tickets"]
        } else {
            &["desk", "care", "amounts", "prepare_case"]
        };
        if needed.iter().all(|p| api_fields::has(&rights, p)) {
            ids.push(id);
        }
    }
    Ok(ids)
}
fn remove(obj: &mut Value, keys: &[&str]) {
    if let Some(map) = obj.as_object_mut() {
        for k in keys {
            map.remove(*k);
        }
    }
}
fn detail(c: &Connection, a: &Access, mut item: Value) -> Result<Value> {
    let cid = int(&item["id"]);
    let uid = int(&item["user_id"]);
    item["actions"] = json!(a.actions(c, &item)?);
    item["evidence"] = decode(&item["evidence"], json!({}));
    let history=rows(c,"SELECT e.id,e.actor,e.staff,e.action,e.note,e.private,e.previous,e.state,e.details,e.created_at,f.name,f.size,f.digest
        FROM case_events e LEFT JOIN case_files f ON e.id=f.event_id WHERE e.case_id=? AND (? OR e.private=0) ORDER BY e.id",params![cid,a.staff])?;
    let mut events: Vec<Value> = Vec::with_capacity(history.len());
    let mut files = vec![];
    if let Some(last) = history.last() {
        a.seen(c, cid, int(&last["id"]))?;
    }
    for mut event in history {
        event["files"] = json!([]);
        if event["name"].is_string() {
            files.push(json!({"event_id":event["id"],"name":event["name"],"size":event["size"]}));
            let file = json!({"id":event["id"],"name":event["name"],"size":event["size"]});
            if event["action"] == "attachment" {
                let parent = &decode(&event["details"], json!({}))["parent"];
                let message = events
                    .last_mut()
                    .filter(|m| m["id"] == *parent)
                    .ok_or_else(Error::internal)?;
                message["files"].as_array_mut().unwrap().push(file);
                continue;
            }
            event["files"] = json!([file]);
        }
        if a.staff {
            event["details"] = decode(&event["details"], json!({}));
        } else {
            remove(&mut event, &["actor", "details"]);
            for k in ["state", "previous"] {
                if event[k] == "draft" {
                    event[k] = json!("working");
                }
            }
        }
        events.push(event);
    }
    if a.staff {
        item["team"] = json!(team(c, &item)?);
        if item["kind"] == "refund" {
            let tag = one(c, "SELECT topic FROM case_topics WHERE case_id=?", [cid])?;
            item["topic"] = tag.get("topic").unwrap_or(&item["category"]).clone();
            if CHAT.contains(&text(&item["state"])) || item["state"] == "draft" {
                let basis = principal::facts(c, uid)?;
                let selected: Vec<_> = basis["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|r| {
                        r["kind"] == "recharge"
                            && (item["order_no"].is_null() || r["out_trade_no"] == item["order_no"])
                    })
                    .collect();
                let mut max = num(&basis["refundable"]);
                if item["order_no"].is_string() {
                    max = wallet::total(selected.iter().map(|r| num(&r["refundable"])));
                }
                item["limit"] = json!(
                    item["evidence"]["requested"]
                        .as_f64()
                        .unwrap_or(max)
                        .min(max)
                );
                item["basis"] = json!(selected);
            }
        }
    } else {
        remove(
            &mut item,
            &[
                "assignee",
                "priority",
                "creator",
                "user_id",
                "external_ref",
                "revision",
            ],
        );
        if item["state"] == "draft" {
            item["state"] = json!("working");
        }
    }
    if item["kind"] == "invoice" {
        item["invoice"] = one(c, "SELECT * FROM service_invoices WHERE case_id=?", [cid])?;
    }
    if item["kind"] != "ticket" {
        item["lines"] = json!(rows(
            c,
            "SELECT o.out_trade_no,l.amount,l.unit,l.paid,l.state,l.locked,l.execution,l.receipt,l.ledger_id,o.provider FROM service_locks l JOIN orders o ON o.id=l.order_id WHERE l.case_id=? ORDER BY l.order_id",
            [cid]
        )?);
        let mut d = one(c, "SELECT * FROM service_decisions WHERE case_id=?", [cid])?;
        if !d.is_null() && (a.staff || !d["decision"].is_null()) {
            if !a.staff {
                d.as_object_mut().unwrap().retain(|k, _| {
                    matches!(
                        k.as_str(),
                        "decision" | "amount" | "reviewed_at" | "ledger_id"
                    )
                });
            }
            item["decision"] = d;
        }
    }
    item["events"] = json!(events);
    item["files"] = json!(files);
    audit(c, a.actor, a.staff, cid, "view", "ok")?;
    Ok(item)
}
// Keep the original single-file request for legacy and staff workflows.
fn attachments(b: &Value, images_allowed: bool) -> Result<&Value> {
    if !b["file"].is_null() && !b["file"].is_object() {
        return Err(Error::bad("附件格式无效"));
    }
    if b["files"].is_null() {
        return Ok(&b["file"]);
    }
    let files = b["files"]
        .as_array()
        .ok_or_else(|| Error::bad("附件列表无效"))?;
    if files.is_empty() {
        return Ok(&b["file"]);
    }
    if !images_allowed || !b["file"].is_null() || files.len() > 5 {
        return Err(Error::bad("此操作不支持附件或图片超过 5 张"));
    }
    for file in files {
        let ext = required(file, "name")?
            .rsplit_once('.')
            .map(|(_, ext)| ext.to_ascii_lowercase());
        if !matches!(ext.as_deref(), Some("png" | "jpg" | "jpeg" | "webp")) {
            return Err(Error::bad("请上传 PNG、JPG 或 WebP 图片"));
        }
    }
    Ok(&b["files"])
}
fn upload(c: &Connection, eid: i64, v: &Value, limit: u64) -> Result<()> {
    let name = required(v, "name")?;
    if name.chars().count() > 120
        || name.contains(['/', '\\', ':'])
        || name.chars().any(char::is_control)
    {
        return Err(Error::bad("附件名称无效"));
    }
    let raw = required(v, "content")?;
    if raw.len() > 2796204 {
        return Err(Error::bad("附件超过 2 MB"));
    }
    let bytes = STANDARD
        .decode(raw)
        .map_err(|_| Error::bad("附件编码无效"))?;
    let matches = match name
        .rsplit_once('.')
        .map(|p| p.1.to_ascii_lowercase())
        .as_deref()
    {
        Some("jpg" | "jpeg") => bytes.starts_with(&[255, 216, 255]),
        Some("png") => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        Some("webp") => bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"),
        Some("pdf") => bytes.starts_with(b"%PDF-"),
        Some("txt") => std::str::from_utf8(&bytes).is_ok() && !bytes.contains(&0),
        _ => false,
    };
    if !matches || bytes.is_empty() || bytes.len() > 2097152 {
        return Err(Error::bad("请上传不超过 2 MB 的图片、PDF 或纯文本"));
    }
    // Case creation and replies hold the same write lock through this insert.
    // Count decoded bytes across all cases, including private staff attachments.
    let used = u64::try_from(scalar(
        c,
        "SELECT coalesce(sum(size),0) FROM case_files",
        [],
    )?)
    .map_err(|_| Error::internal())?;
    let size = bytes.len() as u64;
    if size > limit.saturating_sub(used) {
        return Err(Error::new(
            StatusCode::INSUFFICIENT_STORAGE,
            "工单附件容量已满，请移除附件或联系管理员".into(),
        ));
    }
    disk::ensure_local(c, size)?;
    c.execute(
        "INSERT INTO case_files(event_id,name,digest,size,content) VALUES(?,?,?,?,?)",
        params![eid, name, crate::sha256_hex(&bytes), bytes.len(), bytes],
    )?;
    Ok(())
}
pub fn download(c: &Connection, cx: &Call, uid: i64, cid: i64, eid: i64) -> Result<Response> {
    let action = format!("download:{eid}");
    checked(c, uid, yes(cx.query("staff")), cid, &action, |tx, a, _| {
        let (name,body)=tx.query_optional("SELECT f.name,f.content FROM case_files f JOIN case_events e ON e.id=f.event_id WHERE e.case_id=? AND e.id=? AND (? OR e.private=0)",
            params![cid,eid,a.staff],|r|Ok((r.get::<String>(0)?,r.get::<Vec<u8>>(1)?)))?.ok_or_else(denied)?;
        audit(tx, uid, a.staff, cid, &action, "ok")?;
        let encoded: String = url::form_urlencoded::byte_serialize(name.as_bytes()).collect();
        Ok((
            [
                (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
                (header::CACHE_CONTROL, "private, no-store".to_owned()),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
                (
                    header::CONTENT_DISPOSITION,
                    format!(
                        "attachment; filename*=UTF-8''{}",
                        encoded.replace('+', "%20")
                    ),
                ),
            ],
            body,
        )
            .into_response())
    })
}

struct Message<'a> {
    action: &'a str,
    note: &'a str,
    state: &'a str,
    private: bool,
    details: Value,
    file: &'a Value,
}
fn emit(c: &Connection, access: &Access, r: &Value, m: Message<'_>) -> Result<i64> {
    let cid = int(&r["id"]);
    let at = now();
    c.execute("INSERT INTO case_events(case_id,actor,staff,private,action,note,previous,state,details,created_at) VALUES(?,?,?,?,?,?,?,?,?,?)",
        params![cid,access.actor,access.staff,m.private,m.action,m.note,text(&r["state"]),m.state,m.details.to_string(),at])?;
    let eid = c.last_insert_rowid();
    let mut last = eid;
    if !m.file.is_null() {
        let limit = disk::budget("CASE_FILES", 2 * 1024 * 1024 * 1024);
        let files = match m.file {
            Value::Array(files) => files.as_slice(),
            one => std::slice::from_ref(one),
        };
        for (index, file) in files.iter().enumerate() {
            // Files are keyed by event ID. Sibling records share the message's visibility
            // and commit together, without changing its revision or old download URLs.
            if index > 0 {
                c.execute("INSERT INTO case_events(case_id,actor,staff,private,action,note,previous,state,details,created_at)
                    VALUES(?,?,?,?,'attachment','',?,?,?,?)",
                    params![cid,access.actor,access.staff,m.private,m.state,m.state,json!({"parent":eid}).to_string(),at])?;
                last = c.last_insert_rowid();
            }
            upload(c, last, file, limit)?;
        }
    }
    if m.action != "create" {
        c.execute("UPDATE service_cases SET state=?,revision=revision+1,updated_at=CASE WHEN ? THEN updated_at ELSE ? END WHERE id=?",params![m.state,m.private,at,cid])?;
    }
    access.seen(c, cid, last)?;
    audit(c, access.actor, access.staff, cid, m.action, "ok")?;
    Ok(eid)
}
fn request_evidence(c: &Connection, uid: i64, rid: &str, full: bool) -> Result<Value> {
    let mut list=rows(c,usage_id_sql!("SELECT id,model,input_tokens,output_tokens,created_at,actual_cost,cost,pricing_snapshot,token_source FROM usage_logs
        WHERE user_id=? AND (", ")=? LIMIT 2"),params![uid,rid])?;
    if list.len() != 1 {
        return Err(Error::conflict("未找到唯一的本人调用记录，请核对请求编号"));
    }
    let mut data = list.pop().unwrap();
    if !full {
        return Ok(json!({"model":data["model"],"usage_id":data["id"]}));
    }
    let mut snap = decode(&data["pricing_snapshot"], json!({}));
    remove(&mut data, &["pricing_snapshot"]);
    let key = snap["ledger_key"]
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| format!("usage:{rid}"));
    if let Some(map) = snap.as_object_mut() {
        map.retain(|k, _| {
            k.ends_with("_price")
                || matches!(
                    k.as_str(),
                    "rate_multiplier"
                        | "tier"
                        | "mode"
                        | "policy"
                        | "units"
                        | "pricing_id"
                        | "model_pattern"
                        | "source"
                        | "pricing_model"
                        | "total_ctx"
                        | "long_threshold"
                        | "cache_write_12h_tokens"
                        | "cache_write_30m_tokens"
                        | "cache_write_5m_tokens"
                        | "cache_write_1h_tokens"
                        | "cache_write_unclassified_tokens"
                        | "cache_write_ttl_source"
                        | "cache_write_ttl_valid"
                        | "cache_read_tokens"
                        | "cache_write_tokens"
                        | "subscription"
                        | "end_reason"
                )
        });
    }
    data["pricing"] = snap;
    let hold = one(
        c,
        "SELECT id,gift_used FROM wallet_holds WHERE user_id=? AND request_id=? AND usage_id=? AND state='settled'",
        params![uid, rid, int(&data["id"])],
    )?;
    if !hold.is_null() {
        data["hold_id"] = hold["id"].clone();
        data["gift"] = json!(num(&hold["gift_used"]));
    }
    let ledger = one(
        c,
        "SELECT id,amount FROM credit_ledger WHERE user_id=? AND reason='usage' AND idem_key=?",
        params![uid, key],
    )?;
    if !ledger.is_null() {
        data["ledger_id"] = ledger["id"].clone();
        data["debit"] = json!(-num(&ledger["amount"]));
    }
    Ok(data)
}
fn submit(c: &Connection, uid: i64, b: &Value, ops: bool) -> Result<Value> {
    let a = Access::get(c, uid, ops)?;
    let token = field(b, "submission", 80)?;
    let kind = required(b, "kind")?;
    let files = attachments(b, !ops && kind != "invoice")?;
    if token.chars().count() < 8
        || (!ops && !b["uid"].is_null())
        || (ops && !matches!(kind, "invoice" | "difference" | "complaint" | "chargeback"))
        || !a.kinds.contains(&kind)
    {
        return Err(Error::bad("请从个人入口提交并核对诉求类型"));
    }
    let hash = crate::sha256_hex(b.to_string().as_bytes());
    let old = one(
        c,
        "SELECT digest,ids FROM service_submissions WHERE actor=? AND submission=?",
        params![uid, token],
    )?;
    if !old.is_null() {
        if old["digest"] != hash {
            return Err(Error::conflict("此提交编号已用于其他内容"));
        }
        let ids = decode(&old["ids"], json!([]));
        return Ok(json!({"id":ids[0],"ids":ids}));
    }
    if ops || kind == "invoice" {
        let ids = if kind == "invoice" {
            invoice::submit(c, &a, b)?
        } else {
            vec![finance::register(c, &a, b)?]
        };
        c.execute(
            "INSERT INTO service_submissions VALUES(?,?,?,?)",
            params![uid, token, hash, json!(ids).to_string()],
        )?;
        return Ok(json!({"id":ids[0],"ids":ids}));
    }
    let title = field(b, "title", 140)?;
    let note = field(b, "note", 3000)?;
    let expected = field(b, "expected", 600)?;
    let category = b["category"].as_str().unwrap_or("other");
    if title.is_empty() || note.is_empty() || !TOPICS.contains(&category) {
        return Err(Error::conflict("请填写主题、说明和问题类型"));
    }
    let order = field(b, "order_no", 180)?;
    let rid = field(b, "request_id", 180)?;
    if !order.is_empty()
        && scalar(
            c,
            "SELECT count(*) FROM orders WHERE out_trade_no=? AND user_id=?",
            params![order, uid],
        )? == 0
    {
        return Err(Error::conflict("未找到本人订单"));
    }
    if kind == "dispute" && (rid.is_empty() || !order.is_empty()) {
        return Err(Error::conflict("计费争议需绑定一笔本人调用"));
    }
    let mut evidence = if rid.is_empty() {
        json!({})
    } else {
        request_evidence(c, uid, rid, kind == "dispute")?
    };
    if kind == "refund" {
        let balance = b["balance"] == true;
        if expected.is_empty() || order.is_empty() != balance {
            return Err(Error::conflict(
                "请填写期望结果，并选择原充值订单或未消费余额",
            ));
        }
        let amount = num(&b["amount"]);
        if !b["amount"].is_null()
            && (!(0.0..1e12).contains(&amount)
                || amount == 0.0
                || (amount * 1e8).round() / 1e8 != amount)
        {
            return Err(Error::bad("无效的退款金额"));
        }
        evidence["requested"] = b["amount"].clone();
        evidence["balance"] = json!(balance);
    }
    let at = now();
    c.execute("INSERT INTO service_cases(kind,user_id,creator,title,category,statement,expected,order_no,request_id,evidence,state,created_at,updated_at)
        VALUES(?,?,?,?,?,?,?,nullif(?,''),nullif(?,''),?,'open',?,?)",params![kind,uid,uid,title,category,note,expected,order,rid,evidence.to_string(),at,at])?;
    let id = c.last_insert_rowid();
    emit(
        c,
        &a,
        &json!({"id":id,"state":"open"}),
        Message {
            action: "create",
            note,
            state: "open",
            private: false,
            details: json!({}),
            file: files,
        },
    )?;
    if b["notify"] == true {
        let email = notify_address(c, &actor_row(c, uid)?)?
            .ok_or_else(|| Error::conflict("请先验证邮箱并确认已配置邮件服务"))?;
        c.execute(
            "INSERT INTO case_notices VALUES(?,?)",
            params![id, crate::sha256_hex(email.as_bytes())],
        )?;
    }
    c.execute(
        "INSERT INTO service_submissions VALUES(?,?,?,?)",
        params![uid, token, hash, json!([id]).to_string()],
    )?;
    Ok(json!({"id":id,"ids":[id]}))
}

fn change(c: &Connection, a: &Access, r: &Value, b: &Value) -> Result<Value> {
    let cid = int(&r["id"]);
    let action = required(b, "action")?;
    let files = attachments(b, !a.staff && action == "reply" && r["kind"] != "invoice")?;
    if a.staff && b["revision"] != r["revision"] {
        return Err(Error::conflict("案件有变更，请刷新后核对"));
    }
    if !a.actions(c, r)?.contains(&action) {
        return Err(Error::conflict("请核对权限、处理人和当前案件状态"));
    }
    if r["kind"] == "invoice" {
        return invoice::act(c, a, r, b);
    }
    if a.staff && matches!(action, "win" | "lose" | "evidence") {
        return finance::chargeback(c, a, r, b);
    }
    if a.staff
        && matches!(
            action,
            "draft" | "withdraw" | "submit" | "approve" | "reject" | "correct"
        )
    {
        return finance::decide(c, a, r, b);
    }
    let mut note = field(b, "note", 3000)?;
    let mut next = text(&r["state"]);
    let mut private = false;
    let mut details = json!({});
    if a.staff {
        if note.is_empty() {
            if action != "claim" {
                return Err(Error::conflict("请填写处理依据或回复"));
            }
            note = "已由专员受理";
        }
        private = matches!(
            action,
            "note" | "assign" | "priority" | "classify" | "claim"
        );
        match action {
            "claim" | "assign" => {
                let uid = if action == "claim" {
                    a.actor
                } else {
                    int(&b["assignee"])
                };
                if uid == int(&r["assignee"]) || !team(c, r)?.contains(&uid) {
                    return Err(Error::conflict("请选择有权处理此类案件的其他员工"));
                }
                details = json!({"before":r["assignee"],"after":uid});
                c.execute(
                    "UPDATE service_cases SET assignee=? WHERE id=?",
                    params![uid, cid],
                )?;
                if action == "claim" && next == "open" {
                    private = false;
                    next = "working";
                }
            }
            "priority" => {
                let priority = required(b, "priority")?;
                if !matches!(priority, "low" | "normal" | "high" | "urgent") {
                    return Err(Error::bad("请选择工单优先级"));
                }
                details = json!({"before":r["priority"],"after":priority});
                c.execute(
                    "UPDATE service_cases SET priority=? WHERE id=?",
                    params![priority, cid],
                )?;
            }
            "classify" => {
                let topic = required(b, "topic")?;
                if !TOPICS.contains(&topic) {
                    return Err(Error::bad("请选择问题类型"));
                }
                let old = one(c, "SELECT topic FROM case_topics WHERE case_id=?", [cid])?;
                details =
                    json!({"before":old.get("topic").unwrap_or(&r["category"]),"after":topic});
                c.execute("INSERT INTO case_topics VALUES(?,?) ON CONFLICT(case_id) DO UPDATE SET topic=excluded.topic",params![cid,topic])?;
            }
            "reply" => next = "answered",
            "ask" => next = "waiting",
            "resolve" => next = "resolved",
            "explain" => next = "explained",
            "close" => next = "closed",
            "note" => (),
            _ => return Err(Error::bad("不支持此操作")),
        }
    } else if action == "close" {
        if !b["file"].is_null() {
            return Err(Error::bad("关闭工单时不可上传附件"));
        }
        next = "closed";
        if note.is_empty() {
            note = "客户确认关闭";
        }
    } else {
        if note.is_empty() {
            return Err(Error::bad("请填写补充说明"));
        }
        next = if r["assignee"].is_null() {
            "open"
        } else {
            "working"
        };
    }
    emit(
        c,
        a,
        r,
        Message {
            action,
            note,
            state: next,
            private,
            details,
            file: files,
        },
    )?;
    Ok(json!({"id":cid}))
}
fn notify_reply(c: &Connection, cid: i64) -> Result<()> {
    let v = one(
        c,
        "SELECT s.user_id,n.address_hash FROM service_cases s JOIN case_notices n ON s.id=n.case_id WHERE s.id=?",
        [cid],
    )?;
    if let Some(uid) = v["user_id"].as_i64()
        && let Some(email) = notify_address(c, &actor_row(c, uid)?)?
        && crate::sha256_hex(email.as_bytes()) == v["address_hash"]
        && mail::preferences(c)?["reminders"]["ticket"] == true
    {
        let cfg = mail::config(c)?;
        let link = format!(
            "{}/portal#/support?id={cid}",
            text(&cfg["site_url"]).trim_end_matches('/')
        );
        mail::deliver(c, &email, "ticket", &json!({"link":link,"target_id":cid}))?;
    }
    Ok(())
}
pub fn handle(c: &Connection, cx: &Call, uid: i64, ops: bool, tail: &[&str]) -> Result<Value> {
    let parse = |s: &str| {
        s.parse::<i64>()
            .ok()
            .filter(|i| *i > 0)
            .ok_or_else(Error::missing)
    };
    let staff = ops || yes(cx.query("staff"));
    match (cx.method.as_str(), tail) {
        ("GET", ["basis"]) if !ops => {
            let tx = c.unchecked_transaction()?;
            let data = principal::facts(&tx, uid)?;
            tx.commit()?;
            Ok(data)
        }
        ("GET", ["basis"]) => write(c, |tx| {
            let target = if ops {
                let u = actor_row(tx, uid)?;
                staff::require(tx, &u, &["desk", "care", "amounts", "prepare_case"])?;
                let id = parse(cx.query("uid"))?;
                if id == uid {
                    return Err(Error::conflict("请从个人入口申请"));
                }
                audit(tx, uid, true, 0, &format!("basis:{id}"), "ok")?;
                id
            } else {
                uid
            };
            principal::facts(tx, target)
        }),
        ("GET", ["audit", id]) if ops => read_snapshot(c, |tx| {
            if actor_row(tx, uid)?["role"] != "admin" {
                return Err(denied());
            }
            let cid = parse(id)?;
            let total = scalar(tx, "SELECT count(*) FROM case_audit WHERE case_id=?", [cid])?;
            let items = rows(
                tx,
                "SELECT * FROM case_audit WHERE case_id=? ORDER BY id DESC LIMIT 50 OFFSET ?",
                params![cid, cx.page().1],
            )?;
            Ok(json!({"total":total,"items":items}))
        }),
        ("GET", ["cases"]) if !ops => {
            let tx = c.unchecked_transaction()?;
            let result = queue(&tx, cx, Access::get(&tx, uid, staff)?)?;
            tx.commit()?;
            Ok(result)
        }
        ("GET", ["cases", id]) if !ops => {
            checked(c, uid, staff, parse(id)?, "view", |tx, a, item| {
                if let Some(scope) = desk_scope(cx)?
                    && !scope.contains(&text(&item["kind"]))
                {
                    return Err(denied());
                }
                detail(tx, a, item)
            })
        }
        ("POST", ["cases"]) => write(c, |tx| submit(tx, uid, &cx.body, ops)),
        ("POST", ["cases", id, "actions"]) => {
            let action = field(&cx.body, "action", 24)?;
            let cid = parse(id)?;
            if ops && matches!(action, "execute" | "query") {
                return finance::execute(c, uid, cid, &cx.body);
            }
            let result = checked(c, uid, ops, cid, action, |tx, a, r| {
                change(tx, a, &r, &cx.body)
            })?;
            if ops && matches!(action, "reply" | "ask" | "resolve") && notify_reply(c, cid).is_err()
            {
                eprintln!("Case notification failed for case {cid}");
            }
            Ok(result)
        }
        _ => Err(Error::missing()),
    }
}

#[cfg(test)]
#[test]
fn invoice_approval_does_not_drop_an_attachment_and_proceed() -> Result<()> {
    let c = Connection::open_in_memory()?;
    c.execute_batch(include_str!("schema.sql"))?;
    let reviewer = Access {
        actor: 7,
        staff: true,
        rights: json!(["review_case"]),
        kinds: vec!["invoice"],
    };
    let invoice = json!({"id":1,"creator":2,"kind":"invoice","state":"review","revision":1});
    let body = json!({"action":"approve","revision":1,"note":"reviewed","file":{"name":"order.txt","content":"YQ=="}});
    let err = write(&c, |tx| change(tx, &reviewer, &invoice, &body)).unwrap_err();
    assert_eq!(err.0, StatusCode::CONFLICT);
    assert_eq!(scalar(&c, "SELECT count(*) FROM case_events", [])?, 0);
    Ok(())
}

#[cfg(test)]
#[test]
fn dispute_correction_with_spaces_never_falls_through_to_rejection() -> Result<()> {
    let c = Connection::open_in_memory()?;
    c.execute_batch(include_str!("schema.sql"))?;
    let reviewer = Access {
        actor: 7,
        staff: true,
        rights: json!(["review_case"]),
        kinds: vec!["dispute"],
    };
    let dispute = json!({"id":1,"creator":2,"kind":"dispute","state":"open","revision":1});
    let body = json!({"action":" correct ","revision":1,"note":"reviewed"});
    let err = write(&c, |tx| change(tx, &reviewer, &dispute, &body)).unwrap_err();
    assert_eq!(err.0, StatusCode::BAD_REQUEST);
    assert!(err.1.contains("request_id"));
    assert_eq!(scalar(&c, "SELECT count(*) FROM service_decisions", [])?, 0);
    Ok(())
}

#[cfg(test)]
#[test]
fn attachment_budget_counts_decoded_bytes_and_preserves_existing_files() -> Result<()> {
    let c = Connection::open_in_memory()?;
    c.execute_batch(include_str!("schema.sql"))?;
    let file = json!({"name":"sample.txt","content":STANDARD.encode("a")});
    write(&c, |tx| upload(tx, 1, &file, 2))?;
    let err = write(&c, |tx| {
        upload(tx, 2, &file, 2)?;
        upload(tx, 3, &file, 2)
    })
    .unwrap_err();
    assert_eq!(err.0, StatusCode::INSUFFICIENT_STORAGE);
    assert_eq!(scalar(&c, "SELECT count(*) FROM case_files", [])?, 1);
    let original: Vec<u8> =
        c.query_row("SELECT content FROM case_files WHERE event_id=1", [], |r| {
            r.get(0)
        })?;
    assert_eq!(original, b"a");
    write(&c, |tx| upload(tx, 2, &file, 2))?;
    assert_eq!(scalar(&c, "SELECT sum(size) FROM case_files", [])?, 2);
    let blocked = write(&c, |tx| upload(tx, 3, &file, 0)).unwrap_err();
    assert_eq!(blocked.0, StatusCode::INSUFFICIENT_STORAGE);
    Ok(())
}
