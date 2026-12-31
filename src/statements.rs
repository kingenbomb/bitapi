//! Account statements never expose a raw quote, payment URL, API key or metering payload.
use crate::storage::Connection;
use crate::wallet::observation;
use crate::{db::*, *};
use rusqlite::params;

fn summary(c: &Connection, uid: i64) -> Result<(Value, principal::HistoryStamp)> {
    let mut s = wallet::funds(c, uid)?;
    let mut extra=one(c,"SELECT coalesce(sum(amount)+sum(amount_err),0) ledger_balance,
        coalesce(sum(amount) FILTER(WHERE reason IN ('recharge','offline_recharge'))+sum(amount_err) FILTER(WHERE reason IN ('recharge','offline_recharge')),0) recharged,
        coalesce(sum(amount) FILTER(WHERE reason='admin_gift')+sum(amount_err) FILTER(WHERE reason='admin_gift'),0) admin_gift,
        coalesce(sum(amount) FILTER(WHERE reason='compensate')+sum(amount_err) FILTER(WHERE reason='compensate'),0) compensated,
        coalesce(sum(amount) FILTER(WHERE reason='grant')+sum(amount_err) FILTER(WHERE reason='grant'),0) granted,
        CAST(coalesce(sum(entries),0) AS BIGINT) entries,
        coalesce((SELECT revision FROM ledger_revisions WHERE user_id=?1),0) revision,
        (SELECT count(*) FROM wallet_holds WHERE user_id=?1 AND state='pending') pending,
        coalesce((SELECT warning FROM wallet_preferences WHERE user_id=?1),0) warning FROM ledger_daily WHERE user_id=?1",[uid])?;
    let stamp = principal::HistoryStamp {
        entries: int(&extra["entries"]),
        revision: int(&extra["revision"]),
    };
    let fields = extra.as_object_mut().unwrap();
    fields.remove("entries");
    fields.remove("revision");
    s.as_object_mut().unwrap().append(fields);
    s["user_id"] = json!(uid);
    s["currency"] = json!("USD");
    s["difference"] = json!(num(&s["balance"]) - num(&s["ledger_balance"]));
    s["receipts"] = one(
        c,
        "SELECT sum(pay_amount) FILTER(WHERE pay_amount_cny IS NOT NULL) cny,sum(pay_amount) FILTER(WHERE pay_amount_mao IS NOT NULL) mao FROM orders WHERE user_id=? AND status='completed'",
        [uid],
    )?;
    let start = calendar::today() - 6 * calendar::DAY;
    let mut trend: Vec<Value> = (0..7_i64)
        .map(|i| json!({"day":start+i*86400,"net":0,"reserved":0,"paid":0,"released":0}))
        .collect();
    let first = (start + calendar::OFFSET) / calendar::DAY;
    for row in rows(
        c,
        "SELECT day_no,sum(amount)+sum(amount_err) net FROM ledger_daily
         WHERE user_id=? AND day_no>=? AND day_no<? GROUP BY day_no",
        params![uid, first, first + 7],
    )? {
        trend[(int(&row["day_no"]) - first) as usize]["net"] = row["net"].clone();
    }
    for (tbl, stamp, field, key) in [
        ("wallet_holds", "created_at", "reserved", "reserved"),
        ("wallet_holds", "settled_at", "paid", "paid"),
        ("wallet_holds", "released_at", "released", "released"),
    ] {
        // Seven disjoint index ranges avoid sorting every event by a computed day.
        // A day with settlements of unknown value must still report NULL.
        let sql = format!(
            "WITH days(i) AS (VALUES (0),(1),(2),(3),(4),(5),(6))
             SELECT i AS day,(SELECT CASE WHEN count(*)=0 THEN 0 ELSE sum({field}) END
               FROM {tbl} WHERE user_id=?2 AND {stamp}>=CAST(?1 AS BIGINT)+i*86400
               AND {stamp}<CAST(?1 AS BIGINT)+(i+1)*86400) AS total FROM days"
        );
        for r in rows(c, &sql, params![start, uid])? {
            trend[int(&r["day"]) as usize][key] = r["total"].clone();
        }
    }
    s["trend"] = json!(trend);
    Ok((s, stamp))
}
const HOLD_COLUMNS:&str=concat!("h.id,h.request_id,h.model,h.policy,h.created_at,h.input_estimate,
    CASE WHEN ",wallet::missing_meter_sql!()," THEN 1 ELSE 0 END meter_missing,
    CASE WHEN ",wallet::missing_meter_sql!()," AND ",wallet::remote_wait_sql!()," THEN 1 ELSE 0 END remote_pending,
    CASE WHEN ",wallet::missing_meter_sql!()," AND CAST(json_extract(h.quote,'$.remote_conflict') AS TEXT)='1' THEN 1 ELSE 0 END remote_conflict,
    CASE WHEN CAST(json_extract(h.quote,'$.remote_recovered') AS TEXT)='1' THEN 1 ELSE 0 END remote_recovered,
    CASE WHEN h.state='held' AND json_extract(h.quote,'$.lookup.nonce') IS NOT NULL THEN 1 ELSE 0 END meter_lookup,
    CASE WHEN json_extract(h.quote,'$.default_output_tokens') IS NULL THEN h.output_limit END output_limit,
    h.output_limit output_estimate,json_extract(h.quote,'$.default_output_tokens') default_output_tokens,h.units,h.estimate,
    json_extract(h.quote,'$.unbounded_native') unbounded_native,json_extract(h.quote,'$.ignored_output_limit') ignored_output_limit,
    h.reserved,h.gift_reserved,h.state,h.released,h.release_reason,h.released_at,h.settled_at,h.usage_id,h.paid,h.gift_used,h.debt,
    json_extract(h.quote,'$.reconciliation.outcome') reconciliation_outcome,
    json_extract(h.quote,'$.multiplier') multiplier,json_extract(h.quote,'$.subscription.subscription_id') subscription_id,
    json_extract(h.quote,'$.subscription.source') subscription_source,json_extract(h.quote,'$.price.billing_mode') mode,
    json_extract(h.quote,'$.price.per_request_price') unit_price,json_extract(h.quote,'$.price.input_price') input_price,
    json_extract(h.quote,'$.price.cache_read_price') cache_read_price,
    coalesce(json_extract(u.pricing_snapshot,'$.cache_write_1h_tokens'),json_extract(h.payload,'$.pricing_snapshot.cache_write_1h_tokens')) cache_write_1h_tokens,
    coalesce(json_extract(u.pricing_snapshot,'$.cache_write_1h_price'),json_extract(h.payload,'$.pricing_snapshot.cache_write_1h_price')) cache_write_1h_price,
    json_extract(u.pricing_snapshot,'$.before_subsidy_cost') before_subsidy_cost,
    json_extract(u.pricing_snapshot,'$.cache_switch_subsidy') cache_switch_subsidy,
    json_extract(u.pricing_snapshot,'$.debt_increase') debt_increase,
    json_extract(h.quote,'$.price.price_rules.image_tokens.input_price') image_input_price,
    json_extract(h.quote,'$.price.price_rules.image_tokens.cache_read_price') image_cache_read_price,
    json_extract(h.quote,'$.price.output_price') output_price,coalesce(u.cost,json_extract(h.payload,'$.cost')) original,
    coalesce(u.actual_cost,json_extract(h.payload,'$.actual_cost')) rated,coalesce(u.token_source,json_extract(h.payload,'$.token_source')) token_source,
    coalesce(u.input_tokens,json_extract(h.payload,'$.input_tokens')) input_tokens,coalesce(u.output_tokens,json_extract(h.payload,'$.output_tokens')) output_tokens,
    coalesce(json_extract(u.pricing_snapshot,'$.units'),json_extract(h.payload,'$.pricing_snapshot.units')) actual_units");

// Progress is advisory. Never forward the stored object or reuse it as a bill.
fn native_progress(raw: &Value) -> Option<Value> {
    let v = decode(raw, Value::Null);
    let mut out = json!({});
    if v["at"].is_i64() {
        out["at"] = v["at"].clone();
    }
    for key in ["channel", "upstream_request_id", "response_id"] {
        if v[key].is_string() && (key == "channel" || observation::valid_upstream_id(text(&v[key])))
        {
            out[key] = v[key].clone();
        }
    }
    if let Some(id) = v["account_id"]
        .as_i64()
        .or_else(|| text(&v["account_id"]).parse().ok())
    {
        out["account_id"] = if api_fields::needs_id_text(id) {
            json!(id.to_string())
        } else {
            json!(id)
        };
    }
    if observation::valid_phase(text(&v["phase"])) {
        out["phase"] = v["phase"].clone();
    }
    if let Some(usage) = observation::native_progress_usage(&v["usage"]) {
        out["usage"] = usage;
    }
    (!out.as_object()?.is_empty()).then_some(out)
}

pub fn read(c: &Connection, cx: &Call, uid: i64, actor: Option<i64>) -> Result<Value> {
    let staff = actor.is_some();
    let view = match cx.query("view") {
        "" => "holds",
        v => v,
    };
    let query = cx.query("query").trim();
    let offset = cx.n("offset", 0).max(0);
    let credits = matches!(view, "gifts" | "redemptions");
    if credits || view == "recharges" {
        if staff {
            return Err(Error::bad("无效的账单类型"));
        }
    } else {
        wallet::expire(c, Some(uid))?;
    }
    let tx = c.unchecked_transaction()?;
    let hold_filter = if query.is_empty() {
        "h.user_id=?1 AND ?2=''"
    } else {
        "h.user_id=?1 AND h.request_id=?2"
    };
    let holds = format!(
        "wallet_holds h LEFT JOIN usage_logs u ON h.usage_id=u.id AND u.user_id=h.user_id WHERE {hold_filter}"
    );
    let (mut cols,extra,mut from)=match view{
        "holds"|"pending"|"missing"=>(HOLD_COLUMNS,",h.recovered_by",holds.as_str()),
        "changes"=>("id,action,amount,model,expires_at,reason,state,created_at,reviewed_at,ledger_id,
            CASE WHEN action='gift_plan' THEN (
                SELECT json_object('version_id',g.version_id,'name',v.name,'starts_at',g.starts_at)
                FROM subscription_gifts g JOIN sales_versions v ON v.id=g.version_id
                WHERE g.change_id=wallet_changes.id
            ) END gift",",actor,reviewer,decision",
            "wallet_changes WHERE user_id=?1 AND (?2='' OR CAST(id AS TEXT)=?2)"),
        "grants"=>("g.id,g.amount,g.remaining,g.expires_at,g.model,g.reason,g.ledger_id,coalesce((SELECT sum(spent) FROM wallet_allocations WHERE grant_id=g.id),0) spent","",
            "wallet_grants g WHERE user_id=?1 AND (?2='' OR CAST(id AS TEXT)=?2)"),
        "orders"|"recharges"=>("o.id,o.out_trade_no,o.provider,o.status,o.amount,o.created_at,o.expires_at,o.paid_at,o.completed_at,o.pay_amount,o.pay_amount_cny,o.pay_amount_mao,
            q.kind,q.version_id,v.name,json_extract(q.terms,'$.seat_user_id') seat_user_id,length(trim(q.pay_url)) resumable",",o.payment_trade_no",
            "orders o LEFT JOIN checkout_quotes q ON q.order_id=o.id LEFT JOIN sales_versions v ON v.id=q.version_id WHERE o.user_id=?1 AND (?2='' OR o.out_trade_no=?2)"),
        "gifts"=>("l.id,l.created_at,l.amount,l.reason,g.id grant_id,g.model,g.remaining,g.expires_at","",
            "credit_ledger l LEFT JOIN wallet_grants g ON g.ledger_id=l.id AND g.user_id=l.user_id
             WHERE l.user_id=?1 AND (?2='' OR CAST(l.id AS TEXT)=?2) AND l.amount>0
             AND l.reason IN ('grant','admin_gift','compensate','signup','checkin','affiliate','share_key')"),
        "redemptions"=>("id,created_at,amount,balance_after","",
            "credit_ledger WHERE user_id=?1 AND (?2='' OR CAST(id AS TEXT)=?2) AND reason='redeem'"),
        "ledger"=>(if staff{"id,created_at,amount,balance_after,reason,meta"}else{"id,created_at,amount,balance_after,reason,meta,idem_key"},"",
            "credit_ledger WHERE user_id=?1 AND ?2 IS NOT NULL"),
        _=>return Err(Error::bad("无效的账单类型"))
    };
    let mut extra = if staff { extra } else { "" };
    let mut condition = match view {
        "pending" => " AND h.state='pending'",
        "missing" => concat!(" AND ", wallet::missing_meter_sql!()),
        "changes" if !staff => " AND state='approved'",
        "recharges" => " AND coalesce(q.kind,'recharge')='recharge'",
        _ => "",
    };
    let count = |f: &str, w: &str| {
        scalar(
            &tx,
            &format!("SELECT count(*) FROM {f}{w}"),
            params![uid, query],
        )
    };
    // The ledger view is unfiltered. Its entry count is already computed
    // alongside the statement amounts in this same snapshot.
    let mut total = if view == "ledger" {
        0
    } else if matches!(view, "holds" | "pending" | "missing") {
        count(&format!("wallet_holds h WHERE {hold_filter}"), condition)?
    } else {
        count(from, condition)?
    };
    let legacy = total == 0 && view == "holds" && !query.is_empty();
    if legacy {
        from = usage_id_sql!(
            "usage_logs WHERE user_id=?1 AND coalesce(billing_mode,'')<>'unmetered' AND (",
            ")=?2"
        );
        cols = "id,id usage_id,model,input_tokens,output_tokens,created_at,cost original,actual_cost rated,token_source,billing_mode mode,?2 request_id,'legacy' state";
        condition = "";
        extra = "";
        total = count(from, condition)?;
    } else if matches!(view, "holds" | "missing")
        && let Some(actor) = actor
        && scalar(
            &tx,
            "SELECT count(*) FROM users WHERE id=? AND role='admin' AND status='active'",
            [actor],
        )? == 1
    {
        extra = concat!(
            ",h.recovered_by,CASE WHEN ",
            wallet::missing_meter_sql!(),
            " THEN json_extract(h.quote,'$.native_progress') END progress_json"
        );
    }
    let sql =
        format!("SELECT {cols}{extra} FROM {from}{condition} ORDER BY 1 DESC LIMIT 20 OFFSET ?3");
    let mut items = rows(&tx, &sql, params![uid, query, offset])?;
    for r in &mut items {
        if let Some(raw) = r.as_object_mut().unwrap().remove("progress_json")
            && let Some(progress) = native_progress(&raw)
        {
            r["native_progress"] = progress;
        }
        match view {
            "ledger" => {
                let meta = decode(
                    &r.as_object_mut()
                        .unwrap()
                        .remove("meta")
                        .unwrap_or_default(),
                    Value::Null,
                );
                for k in [
                    "request_id",
                    "out_trade_no",
                    "change_id",
                    "grant_id",
                    "case_id",
                    "seat_user_id",
                ] {
                    if k == "case_id"
                        && !staff
                        && !matches!(text(&r["reason"]), "refund" | "usage_correction")
                    {
                        continue;
                    }
                    if !meta[k].is_null() {
                        r[k] = meta[k].clone();
                    }
                }
            }
            "orders" | "recharges" => {
                if view == "recharges" {
                    r["kind"] = json!("recharge");
                }
                if r["status"] == "pending"
                    && int(&r["expires_at"]) > 0
                    && int(&r["expires_at"]) <= now()
                {
                    r["status"] = json!("expired");
                }
                checkout::mark_resumable(r);
                if staff {
                    r["resumable"] = json!(false);
                }
            }
            "changes" => {
                if r["action"] == "gift_plan" {
                    r["gift"] = decode(&r["gift"], Value::Null);
                } else {
                    r.as_object_mut().unwrap().remove("gift");
                }
            }
            _ => (),
        }
    }
    if !legacy && matches!(view, "pending" | "holds") && !items.is_empty() {
        let ids = items.iter().map(|r| int(&r["id"])).collect::<Vec<_>>();
        for batch in rows(
            &tx,
            "SELECT hold_id,grant_id,spent FROM wallet_allocations WHERE spent>0 AND hold_id IN (SELECT value FROM json_each(?))",
            [json!(ids).to_string()],
        )? {
            if let Some(item) = items.iter_mut().find(|r| r["id"] == batch["hold_id"]) {
                if item["batches"].is_null() {
                    item["batches"] = json!([]);
                }
                item["batches"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"id":batch["grant_id"],"spent":batch["spent"]}));
            }
        }
    }
    for row in &mut items {
        api_fields::preserve_large_ids(
            row,
            &[
                "id",
                "actor",
                "ledger_id",
                "change_id",
                "grant_id",
                "usage_id",
                "recovered_by",
                "seat_user_id",
            ],
        );
        if let Some(batches) = row.get_mut("batches").and_then(Value::as_array_mut) {
            for batch in batches {
                api_fields::preserve_large_ids(batch, &["id"]);
            }
        }
    }
    // A historical reward or redemption never needs a wallet reconciliation.
    if credits {
        tx.commit()?;
        return Ok(json!({"items":items,"total":total}));
    }
    let (summary, stamp) = summary(&tx, uid)?;
    if view == "ledger" {
        total = stamp.entries;
    }
    let mut result = json!({"items":items,"total":total,"summary":summary});
    if let Some(actor) = actor {
        result["version"] = json!(funds::version(&tx, uid, actor)?);
    } else {
        let basis = principal::facts_with_funds(&tx, uid, &result["summary"], Some(stamp))?;
        for key in ["principal", "refundable", "other", "verified_history"] {
            result["summary"][key] = basis[key].clone();
        }
        if matches!(view, "orders" | "recharges") {
            let by_order: HashMap<_, _> = basis["items"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|r| (int(&r["id"]), r))
                .collect();
            for row in result["items"].as_array_mut().unwrap() {
                if let Some(receipt) = by_order.get(&int(&row["id"])) {
                    for key in ["refundable", "refunded", "billable", "lock"] {
                        row[key] = receipt[key].clone();
                    }
                    if receipt["kind"] == "recharge" {
                        row["ledger_id"] = receipt["ledger_id"].clone();
                        api_fields::preserve_large_ids(row, &["ledger_id"]);
                    }
                }
            }
        }
    }
    tx.commit()?;
    Ok(result)
}
pub fn warning(c: &Connection, uid: i64, b: &Value) -> Result<Value> {
    let v = b["warning"]
        .as_f64()
        .filter(|n| *n >= 0.)
        .ok_or_else(|| Error::bad("余额提醒金额无效"))?;
    c.execute("INSERT INTO wallet_preferences(user_id,warning) VALUES(?,?) ON CONFLICT(user_id) DO UPDATE SET warning=excluded.warning",params![uid,v])?;
    Ok(json!({"warning":v}))
}
pub fn queue(c: &Connection, cx: &Call, actor: i64) -> Result<Value> {
    let q = cx.query("q").trim();
    let rid = cx.query("request_id").trim();
    let queue = cx.query("queue");
    if !matches!(
        queue,
        "" | "all" | "pending" | "missing" | "changes" | "debt"
    ) {
        return Err(Error::bad("无效的队列"));
    }
    // Opening a pending wallet applies the request ID and state to the same
    // hold. The general view can also open metered calls predating holds.
    let legacy = usage_id_sql!(
        "SELECT user_id FROM usage_logs WHERE coalesce(billing_mode,'')<>'unmetered' AND (",
        ")=?2"
    );
    let missing = wallet::missing_meter_sql!();
    let filter=format!("WHERE (?1='' OR instr(lower(u.email),lower(?1))>0 OR instr(lower(u.display_name),lower(?1))>0 OR CAST(u.id AS TEXT)=ltrim(?1,'#'))
        AND CASE WHEN ?3='pending' THEN EXISTS(
            SELECT 1 FROM wallet_holds h WHERE h.user_id=u.id AND h.state='pending' AND (?2='' OR h.request_id=?2))
        WHEN ?3='missing' THEN EXISTS(
            SELECT 1 FROM wallet_holds h WHERE h.user_id=u.id AND {missing} AND (?2='' OR h.request_id=?2))
        ELSE ?2='' OR EXISTS(SELECT 1 FROM wallet_holds h WHERE h.user_id=u.id AND h.request_id=?2)
            OR u.id IN ({legacy}) END
        AND (?3<>'changes' OR EXISTS(SELECT 1 FROM wallet_changes x WHERE x.user_id=u.id AND x.state='pending'))");
    let accounts = format!("({}) u", wallet::ACCOUNT_BALANCES);
    let (count_from, condition) = if queue == "debt" {
        (accounts.as_str(), " AND u.debt>1e-12")
    } else {
        ("users u", "")
    };
    let sql=format!("SELECT id,substr(email,1,2)||'***'||substr(email,instr(email,'@')) email,status,u.debt,
        (SELECT count(*) FROM wallet_holds h WHERE h.user_id=u.id AND {missing}) missing,
        (SELECT count(*) FROM wallet_holds WHERE user_id=u.id AND state='pending') pending,(SELECT count(*) FROM wallet_changes WHERE user_id=u.id AND state='pending') changes
        FROM {accounts} {filter}{condition} ORDER BY u.id DESC LIMIT 20 OFFSET ?4");
    let (total, mut items) = read_snapshot(c, |tx| {
        let total = scalar(
            tx,
            &format!("SELECT count(*) FROM {count_from} {filter}{condition}"),
            params![q, rid, queue],
        )?;
        let items = rows(tx, &sql, params![q, rid, queue, cx.n("offset", 0).max(0)])?;
        Ok((total, items))
    })?;
    for item in &mut items {
        api_fields::preserve_large_ids(item, &["id"]);
    }
    let mut result = json!({"actor":actor,"total":total,"items":items});
    api_fields::preserve_large_ids(&mut result, &["actor"]);
    Ok(result)
}

pub fn orders(c: &Connection, cx: &Call, uid: Option<i64>) -> Result<Value> {
    let recharge = uid.is_none() && matches!(cx.query("recharge_only"), "true" | "1");
    let limit = if uid.is_some() {
        cx.n("limit", 50).clamp(1, 200)
    } else {
        cx.n("limit", 100).clamp(1, 500)
    };
    let sql = format!(
        "SELECT id,user_id,out_trade_no,amount,pay_amount,pay_amount_cny,pay_amount_mao,provider,{} status,
                expires_at,paid_at,completed_at,created_at,payment_trade_no FROM orders o",
        checkout::ORDER_STATUS
    );
    let data = if let Some(uid) = uid {
        rows(
            c,
            &format!("{sql} WHERE o.user_id=? ORDER BY id DESC LIMIT ? OFFSET ?"),
            params![uid, limit, cx.page().1],
        )?
    } else {
        rows(
            c,
            &format!(
                "SELECT * FROM ({sql} WHERE (?1=0 OR NOT EXISTS(
                SELECT 1 FROM checkout_quotes q WHERE q.order_id=o.id AND q.version_id IS NOT NULL))
                ) visible WHERE (?2='' OR status=?2) ORDER BY id DESC LIMIT ?3 OFFSET ?4"
            ),
            params![recharge, cx.query("status"), limit, cx.page().1],
        )?
    };
    Ok(json!({"orders":data}))
}
pub fn ledger_records(c: &Connection, cx: &Call) -> Result<Value> {
    let mut tail = String::from(" WHERE 1=1");
    let mut args = Vec::new();
    for (k, expr) in [
        ("user_id", "l.user_id="),
        ("entry_id", "l.id="),
        ("since", "l.created_at>="),
        ("until", "l.created_at<"),
    ] {
        if cx.query(k).is_empty() || matches!(k, "since" | "until") && cx.query(k) == "0" {
            continue;
        }
        let n = cx
            .query(k)
            .parse::<i64>()
            .map_err(|_| Error::bad("筛选参数无效"))?;
        if n == 0 && k == "user_id" {
            return Err(Error::bad("主体编号不能为 0"));
        }
        tail.push_str(&format!(" AND {expr}?"));
        args.push(bind(&json!(n)));
    }
    if !cx.query("reason").is_empty() {
        tail.push_str(" AND l.reason=?");
        args.push(bind(&json!(cx.query("reason"))));
    }
    tail.push_str(match cx.query("direction") {
        "in" => " AND l.amount>0",
        "out" => " AND l.amount<0",
        "zero" => " AND l.amount=0",
        "" => "",
        _ => return Err(Error::bad("无效的收支方向")),
    });
    let q = cx.query("q").trim();
    if !q.is_empty() {
        tail.push_str(" AND (CAST(l.id AS TEXT)=? OR instr(lower(u.email),lower(?))>0 OR instr(g.name,?)>0 OR
            (CASE WHEN json_valid(l.meta) THEN json_extract(l.meta,'$.request_id')=? OR json_extract(l.meta,'$.out_trade_no')=? END)
            OR (l.reason='recharge' AND l.idem_key='recharge:'||?) OR (CASE WHEN json_valid(l.meta) THEN json_extract(l.meta,'$.order_id') END
            IN (SELECT id FROM orders WHERE out_trade_no=?)))");
        args.extend(vec![bind(&json!(q)); 7]);
    }
    let tx = c.unchecked_transaction()?;
    let join = " LEFT JOIN users u ON u.id=l.user_id LEFT JOIN organizations g ON g.id=-l.user_id AND l.user_id<0";
    let totals = if q.is_empty() { "" } else { join };
    let mut v=one(&tx,&format!("SELECT count(*) total,coalesce(sum(l.amount) FILTER (WHERE l.amount>0),0) income,
        coalesce(sum(-l.amount) FILTER(WHERE l.amount<0),0) expense,coalesce(sum(l.amount),0) net FROM credit_ledger l{totals}{tail}"),crate::storage::params_from_iter(args.iter()))?;
    args.extend([cx.n("limit", 20).clamp(1, 100).into(), cx.page().1.into()]);
    let mut entries=rows(&tx,&format!("SELECT x.*,r.id redeemed_id,o.out_trade_no linked FROM
        (SELECT l.*,coalesce(u.email,g.name) account FROM credit_ledger l{join}{tail} ORDER BY l.id DESC LIMIT ? OFFSET ?) x
        LEFT JOIN redeem_codes r ON x.reason='redeem' AND x.idem_key LIKE 'redeem:%' AND r.code=substr(x.idem_key,8) AND r.used_by=x.user_id
        LEFT JOIN orders o ON o.id=CASE WHEN json_valid(x.meta) THEN json_extract(x.meta,'$.order_id') END ORDER BY x.id DESC"),crate::storage::params_from_iter(args.iter()))?;
    for r in &mut entries {
        let meta = decode(&r["meta"], Value::Null);
        let mut refs = json!({});
        let mut keys = vec![
            "request_id",
            "out_trade_no",
            "order_id",
            "log_id",
            "model",
            "source_user_id",
            "grant_id",
            "case_id",
            "kind",
            "inviter_id",
            "rule",
            "rebate_id",
            "reviewer",
            "change_id",
            "code_id",
            "seat_member_id",
            "seat_user_id",
        ];
        if matches!(
            text(&r["reason"]),
            "admin" | "offline_recharge" | "admin_gift" | "grant" | "adjust" | "compensate"
        ) {
            keys.extend(["by", "actor", "notes", "reason"]);
        }
        for k in keys {
            if meta[k].is_i64() || meta[k].is_string() {
                refs[k] = meta[k].clone();
            }
        }
        if r["reason"] == "affiliate" && refs["kind"] == "revshare" {
            if let Some(rate) = meta["rate"].as_f64().filter(|x| (0.0..=1.0).contains(x)) {
                refs["consumption_percent"] = json!((rate * 1e10).round() / 1e8);
            }
            if meta["consumption_revision"].is_i64() {
                refs["consumption_revision"] = meta["consumption_revision"].clone();
            }
        }
        if !r["linked"].is_null() {
            refs["out_trade_no"] = r["linked"].clone();
        }
        if r["reason"] == "recharge"
            && refs["out_trade_no"].is_null()
            && let Some(s) = text(&r["idem_key"]).strip_prefix("recharge:")
        {
            refs["out_trade_no"] = json!(s);
        }
        if !r["redeemed_id"].is_null() {
            refs["code_id"] = r["redeemed_id"].clone();
        }
        for k in ["meta", "idem_key", "redeemed_id", "linked"] {
            r.as_object_mut().unwrap().remove(k);
        }
        api_fields::preserve_large_ids(r, &["id", "user_id"]);
        api_fields::preserve_large_ids(
            &mut refs,
            &[
                "source_user_id",
                "by",
                "actor",
                "reviewer",
                "inviter_id",
                "seat_user_id",
                "log_id",
                "change_id",
                "grant_id",
                "order_id",
                "rebate_id",
                "seat_member_id",
                "code_id",
                "case_id",
            ],
        );
        r["reference"] = refs;
    }
    tx.commit()?;
    v["entries"] = json!(entries);
    Ok(v)
}
pub(crate) fn finance(c: &Connection, cx: &Call) -> Result<Value> {
    let since = cx.n("since", 0);
    let until = cx.query("until").parse::<i64>().ok();
    let tx = c.unchecked_transaction()?;
    let filter = " FROM orders WHERE created_at>=?1 AND (?2 IS NULL OR created_at<?2)";
    let total = scalar(
        &tx,
        &format!("SELECT count(*){filter}"),
        params![since, until],
    )?;
    let mut items=rows(&tx,&format!("SELECT id,user_id,provider,amount,pay_amount,pay_amount_cny,pay_amount_mao,created_at,
        out_trade_no,payment_trade_no,paid_at,completed_at,expires_at,
        CASE WHEN status='pending' AND expires_at>0 AND expires_at<=?3 THEN 'expired' ELSE status END status,
        coalesce((SELECT kind FROM checkout_quotes WHERE order_id=orders.id),'recharge') kind{filter}
        ORDER BY id DESC LIMIT 30 OFFSET ?4"),params![since,until,now(),cx.page().1])?;
    let completed=one(&tx,"SELECT count(*) count,coalesce(sum(amount),0) usd,coalesce(sum(pay_amount_cny),0) cny,
        coalesce(sum(pay_amount_mao),0) mao,sum(pay_amount) FILTER(WHERE pay_amount_cny IS NOT NULL) received_cny,
        sum(pay_amount) FILTER(WHERE pay_amount_mao IS NOT NULL) received_mao
        FROM orders WHERE status='completed' AND completed_at>=?1 AND (?2 IS NULL OR completed_at<?2)",params![since,until])?;
    tx.commit()?;
    for item in &mut items {
        api_fields::preserve_large_ids(item, &["id", "user_id"]);
    }
    Ok(json!({"total":total,"items":items,"completed":completed}))
}

pub fn commerce(c: &Connection, cx: &Call) -> Result<Value> {
    let now = now();
    let mut order_totals = None;
    let (source,stats)=match cx.query("view"){
        "subscriptions"=>(format!("SELECT s.*,CASE WHEN starts_at>{now} THEN 'scheduled' WHEN ends_at<={now} THEN 'expired' ELSE 'active' END state FROM ({}) s",subscriptions::CURRENT),
            "count(DISTINCT user_id) customers,coalesce(sum(auto_renew),0) renewals"),
        "unmatched"=>("SELECT p.*,o.user_id FROM payment_checks p LEFT JOIN orders o ON o.out_trade_no=p.out_trade_no WHERE p.reason<>'matched'".to_owned(),
            "count(*) FILTER(WHERE reviewer IS NULL) unresolved"),
        ""|"orders"=>{
            // Receipt, catalog and ledger lookups are unique and contribute
            // only display fields. Only a kind filter needs the quote in totals.
            let status = format!("CASE WHEN o.status='pending' AND o.expires_at>0 AND o.expires_at<={now} THEN 'expired' ELSE o.status END display_status");
            let quote = "LEFT JOIN checkout_quotes q ON q.order_id=o.id";
            let kind = "coalesce(q.kind,'recharge') kind";
            let fields = "o.id,o.user_id,o.amount,o.out_trade_no,o.provider,o.payment_trade_no,o.created_at";
            order_totals = Some(if cx.query("kind").is_empty() {
                format!("SELECT {fields},{status} FROM orders o")
            } else {
                format!("SELECT {fields},{status},{kind} FROM orders o {quote}")
            });
            (format!("SELECT {fields},o.paid_at,o.completed_at,
            o.pay_amount,o.pay_amount_cny,o.pay_amount_mao,o.expires_at,{kind},q.version_id,v.name,
            p.subscription_id,json_extract(q.terms,'$.seat_user_id') seat_user_id,coalesce(l.id,p.ledger_id) ledger_id,
            (SELECT id FROM redeem_codes WHERE code=o.recharge_code) code_id,{status}
            FROM orders o {quote} LEFT JOIN sales_versions v ON v.id=q.version_id
            LEFT JOIN subscription_periods p ON p.business_key=o.out_trade_no LEFT JOIN credit_ledger l ON l.idem_key='recharge:'||o.out_trade_no
            AND l.reason='recharge' AND l.user_id=o.user_id"),
            "coalesce(sum(amount),0) order_amount,count(*) FILTER(WHERE display_status IN ('paid','recharging')) unfulfilled,count(*) FILTER(WHERE display_status='completed') completed")
        },
        _=>return Err(Error::bad("无效的交易类型"))
    };
    let subs = cx.query("view") == "subscriptions";
    let unmatched = cx.query("view") == "unmatched";
    let mut query = String::from(" WHERE 1=1");
    let mut args = Vec::new();
    // 编号溢出或格式错误不能退回到不限定主体的查询。
    let filter_id = |field| match cx.query(field) {
        "" => Ok(0),
        raw => raw
            .parse::<i64>()
            .ok()
            .filter(|id| *id >= 0)
            .ok_or_else(|| Error::bad("筛选编号无效")),
    };
    let uid = filter_id("uid")?;
    let oid = filter_id("org_id")?;
    if uid > 0 && oid > 0 {
        return Err(Error::bad("主体编号无效"));
    }
    if uid + oid > 0 {
        query.push_str(" AND x.user_id=?");
        args.push(bind(&json!(uid - oid)));
    }
    if subs {
        let subscription_id = filter_id("subscription_id")?;
        if subscription_id > 0 {
            query.push_str(" AND x.id=?");
            args.push(bind(&json!(subscription_id)));
        }
    }
    let stamp = if subs { "starts_at" } else { "created_at" };
    for (k, op) in [("since", ">="), ("until", "<")] {
        if cx.n(k, 0) > 0 {
            query.push_str(&format!(" AND x.{stamp}{op}?"));
            args.push(bind(&json!(cx.n(k, 0))));
        }
    }
    if !subs {
        for (k, col) in [
            ("number", "out_trade_no"),
            (
                "trade_no",
                if unmatched {
                    "trade_no"
                } else {
                    "payment_trade_no"
                },
            ),
            ("provider", "provider"),
            ("kind", "kind"),
        ] {
            if !cx.query(k).is_empty() && !(k == "kind" && unmatched) {
                query.push_str(&format!(" AND x.{col}=?"));
                args.push(bind(&json!(cx.query(k).trim())));
            }
        }
    }
    match cx.query("status") {
        "" => (),
        "open" if unmatched => query.push_str(" AND reviewer IS NULL"),
        "closed" if unmatched => query.push_str(" AND reviewer IS NOT NULL"),
        "unfulfilled" if !subs && !unmatched => {
            query.push_str(" AND display_status IN ('paid','recharging')")
        }
        val if !unmatched => {
            query.push_str(if subs {
                " AND state=?"
            } else {
                " AND display_status=?"
            });
            args.push(bind(&json!(val)));
        }
        _ => return Err(Error::bad("无效的状态")),
    }
    let tx = c.unchecked_transaction()?;
    let totals = order_totals.as_ref().unwrap_or(&source);
    let mut out = one(
        &tx,
        &format!("SELECT count(*) total,{stats} FROM ({totals}) x{query}"),
        crate::storage::params_from_iter(args.iter()),
    )?;
    args.push(cx.page().1.into());
    let mut items = rows(
        &tx,
        &format!("SELECT x.* FROM ({source}) x{query} ORDER BY x.id DESC LIMIT 20 OFFSET ?"),
        crate::storage::params_from_iter(args.iter()),
    )?;
    for v in &mut items {
        if subs {
            *v = subscriptions::describe(&tx, v.take(), now)?;
            api_fields::preserve_large_ids(&mut v["spec"], &["service_id"]);
            if let Some(periods) = v["periods"].as_array_mut() {
                for period in periods {
                    api_fields::preserve_large_ids(
                        period,
                        &["id", "subscription_id", "ledger_id", "version_id"],
                    );
                }
            }
            if let Some(records) = v["records"].as_array_mut() {
                for record in records {
                    api_fields::preserve_large_ids(record, &["period_id"]);
                }
            }
        }
        api_fields::preserve_large_ids(
            v,
            &[
                "id",
                "user_id",
                "seat_user_id",
                "subscription_id",
                "current_period",
                "ledger_id",
                "version_id",
                "code_id",
                "reviewer",
            ],
        );
    }
    tx.commit()?;
    out["items"] = json!(items);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wallet_trend_keeps_event_days_owners_and_unknown_payments_separate() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("schema.sql"))?;
        write(&c, crate::storage::ledger::install)?;
        c.execute_batch(
            "INSERT INTO users(id,email,password_hash,aff_code) VALUES
            (1,'payer','-','a'),(2,'other','-','b')",
        )?;
        let start = calendar::today() - 6 * calendar::DAY;
        c.execute(
            "INSERT INTO wallet_holds(user_id,request_id,model,policy,quote,created_at,
                units,estimate,reserved,gift_reserved,key_reserved,state,settled_at,paid,released_at,released)
             VALUES (1,'a','m','balance','{}',?1-1,1,0,9,0,0,'settled',?1,NULL,NULL,0),
                    (1,'b','m','balance','{}',?1+86399,1,0,3,0,0,'settled',?1+86400,2,?1+604799,1),
                    (2,'c','m','balance','{}',?1,1,0,7,0,0,'settled',?1,7,NULL,0)",
            [start],
        )?;
        c.execute(
            "INSERT INTO credit_ledger(user_id,amount,reason,idem_key,created_at)
             VALUES(1,-2,'usage','a',?1+604799),(1,4,'grant','b',?1+604800)",
            [start],
        )?;
        let trend = &summary(&c, 1)?.0["trend"];
        assert_eq!(trend.as_array().unwrap().len(), 7);
        assert_eq!(trend[0]["reserved"], 3.0);
        assert_eq!(trend[0]["paid"], Value::Null);
        assert_eq!(trend[1]["paid"], 2.0);
        assert_eq!(trend[2]["paid"], 0);
        assert_eq!(trend[6]["released"], 1.0);
        assert_eq!(trend[6]["net"], -2.0);
        Ok(())
    }

    #[test]
    fn statement_prefix_rechecks_late_entries_edits_and_linked_history() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("schema.sql"))?;
        write(&c, crate::storage::ledger::install)?;
        c.execute_batch(
            "INSERT INTO users(id,email,password_hash,aff_code,balance) VALUES(1,'x','-','x',2);
             INSERT INTO credit_ledger(id,user_id,amount,reason,idem_key,balance_after)
             VALUES (1,1,1,'admin','a',1),(3,1,1,'admin','b',2);",
        )?;
        let verify = || -> Result<bool> {
            let tx = c.unchecked_transaction()?;
            let (funds, stamp) = summary(&tx, 1)?;
            assert!(funds.get("entries").is_none() && funds.get("revision").is_none());
            let result = principal::facts_with_funds(&tx, 1, &funds, Some(stamp))?;
            assert_eq!(result, principal::facts(&tx, 1)?);
            tx.commit()?;
            Ok(result["verified_history"] == true)
        };
        assert!(verify()?);
        c.execute_batch(
            r#"INSERT INTO credit_ledger(id,user_id,amount,reason,idem_key,balance_after,meta)
             VALUES (4,1,-2,'usage','c',0,'{"request_id":"usage"}');
             UPDATE users SET balance=0 WHERE id=1;"#,
        )?;
        assert!(verify()?);
        c.execute_batch(
            "INSERT INTO credit_ledger(id,user_id,amount,reason,idem_key,balance_after)
             VALUES (2,1,0,'admin','late',NULL)",
        )?;
        assert!(!verify()?);
        c.execute_batch("UPDATE credit_ledger SET balance_after=1 WHERE id=2")?;
        assert!(verify()?);
        c.execute_batch("BEGIN; DELETE FROM credit_ledger WHERE id=3; ROLLBACK;")?;
        assert!(verify()?);
        c.execute_batch(
            "INSERT INTO usage_adjustments(usage_id,amount,ledger_id) VALUES (1,1,3),(2,1,3)",
        )?;
        assert!(!verify()?);
        c.execute_batch("DELETE FROM usage_adjustments WHERE usage_id=2")?;
        assert!(verify()?);
        c.execute_batch(
            "INSERT INTO wallet_holds(user_id,request_id,model,policy,quote,created_at,units,
                estimate,reserved,gift_reserved,key_reserved,state,gift_used)
             VALUES (1,'usage','m','balance','{}',1,1,0,0,0,0,'settled',1e40)",
        )?;
        assert_eq!(verify().unwrap_err().0, StatusCode::CONFLICT);
        c.execute_batch("UPDATE wallet_holds SET gift_used=0 WHERE user_id=1")?;
        assert!(verify()?);
        Ok(())
    }

    #[test]
    fn only_active_admins_can_view_filtered_progress_on_missing_holds() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("schema.sql"))?;
        write(&c, crate::storage::ledger::install)?;
        c.execute_batch(
            "INSERT INTO users(id,email,password_hash,aff_code,role,status) VALUES
             (1,'payer@example.org','mock','payer','user','active'),
             (2,'admin@example.org','mock','admin','admin','active'),
             (3,'staff@example.org','mock','staff','user','active'),
             (4,'former@example.org','mock','former','admin','disabled');",
        )?;
        let progress = json!({"phase":"partial","at":100,"channel":"source",
            "account_id":9007199254740993_i64,"seq":4,"request_id":"internal",
            "upstream_request_id":"provider","response_id":"resp_123",
            "usage":{"input_tokens":20,"output_tokens":0,"private":"internal",
                     "input_tokens_details":{"cached_tokens":10,"private":"internal"},
                     "output_tokens_details":{"reasoning_tokens":0}}});
        for (uid, missing) in [(1, 1), (1, 0), (3, 1)] {
            c.execute(
                "INSERT INTO wallet_holds(user_id,request_id,model,policy,quote,created_at,
                    units,estimate,reserved,gift_reserved,key_reserved,state)
                 VALUES(?,?,'demo','balance',?,1,1,0,0,0,0,'held')",
                params![
                    uid,
                    format!("request-{missing}"),
                    json!({"meter_missing":missing,"native_progress":progress}).to_string()
                ],
            )?;
        }
        let page = |actor: Option<i64>, view: &str| {
            read(
                &c,
                &Call {
                    method: "GET".into(),
                    path: if actor.is_some() {
                        "/api/ops/funds/1"
                    } else {
                        "/api/wallet"
                    }
                    .into(),
                    q: [("view".into(), view.into())].into(),
                    headers: Default::default(),
                    ip: [127, 0, 0, 1].into(),
                    body: Value::Null,
                    models: vec![],
                    session_uid: None,
                    audio: None,
                    image_edit: None,
                    upstream_ws: None,
                },
                1,
                actor,
            )
        };
        for view in ["missing", "holds"] {
            let result = page(Some(2), view)?;
            let items = result["items"].as_array().unwrap();
            assert_eq!(items.len(), if view == "holds" { 2 } else { 1 });
            if view == "holds" {
                assert!(items[0].get("native_progress").is_none());
            }
            assert_eq!(
                items.last().unwrap()["native_progress"],
                json!({
                    "phase":"partial","at":100,"channel":"source","account_id":"9007199254740993",
                    "upstream_request_id":"provider","response_id":"resp_123",
                    "usage":{"input_tokens":20,"output_tokens":0,
                             "input_tokens_details":{"cached_tokens":10},
                             "output_tokens_details":{"reasoning_tokens":0}}
                })
            );
            assert!(!result.to_string().contains("internal"));
            for actor in [None, Some(3), Some(4)] {
                let hidden = page(actor, view)?.to_string();
                assert!(!hidden.contains("native_progress"));
                assert!(!hidden.contains("resp_123"));
            }
        }
        Ok(())
    }

    #[test]
    fn commerce_keeps_large_subjects_and_linked_records_distinct() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("schema.sql"))?;
        c.execute_batch(
            r#"INSERT INTO orders(id,user_id,out_trade_no,amount,provider) VALUES
                 (1,9007199254740992,'adjacent',8,'mock'),
                 (2,-9007199254740993,'historical',3,'mock'),
                 (9007199254740993,9007199254740993,'seat',12,'mock');
               INSERT INTO checkout_quotes(token,user_id,kind,version_id,terms,created_at,expires_at,order_id)
                 VALUES ('sample',9007199254740993,'purchase',9007199254740995,'{"seat_user_id":9007199254740997}',1,2,9007199254740993);
               INSERT INTO sales_versions(id,kind,code,name,spec,author,created_at)
                 VALUES (9007199254740995,'product','sample','demo','{"rates":{},"service_id":9007199254740999}',1,1);
               INSERT INTO customer_subscriptions(id,user_id,family,current_period)
                 VALUES (9007199254741001,9007199254740997,'demo',9007199254741003);
               INSERT INTO subscription_periods(id,subscription_id,version_id,anchor,starts_at,ends_at,origin,business_key,paid,created_at)
                 VALUES (9007199254741003,9007199254741001,9007199254740995,1700000000,1700000000,1700003600,'purchase','seat',12,1700000000);
               INSERT INTO payment_checks(id,provider,out_trade_no,reason,origin,created_at,reviewer)
                 VALUES (9007199254741005,'mock','seat','mismatch','mock',1,9007199254741007);"#,
        )?;
        let query = |view: &str, field: &str, value: &str| {
            commerce(
                &c,
                &Call {
                    method: "GET".into(),
                    path: "/api/ops/commerce".into(),
                    q: [("view".into(), view.into()), (field.into(), value.into())].into(),
                    headers: Default::default(),
                    ip: [127, 0, 0, 1].into(),
                    body: Value::Null,
                    models: vec![],
                    session_uid: None,
                    audio: None,
                    image_edit: None,
                    upstream_ws: None,
                },
            )
        };
        let orders = query("orders", "uid", "9007199254740993")?;
        assert_eq!(orders["total"], 1);
        assert_eq!(orders["order_amount"], 12.0);
        let order = &orders["items"][0];
        assert_eq!(order["id_str"], "9007199254740993");
        assert_eq!(order["user_id_str"], "9007199254740993");
        assert_eq!(order["seat_user_id_str"], "9007199254740997");
        assert_eq!(order["subscription_id_str"], "9007199254741001");
        let purchases = query("orders", "kind", "purchase")?;
        assert_eq!(purchases["items"], orders["items"]);
        assert_eq!(purchases["order_amount"], 12.);
        assert_eq!(purchases["total"], 1);
        let recharges = query("orders", "kind", "recharge")?;
        assert_eq!(recharges["total"], 2);
        assert_eq!(recharges["order_amount"], 11.);
        assert_eq!(recharges["items"].as_array().unwrap().len(), 2);
        let previous = query("orders", "org_id", "9007199254740993")?;
        assert_eq!(previous["items"][0]["user_id_str"], "-9007199254740993");
        assert!(previous["items"][0].get("id_str").is_none());
        let checks = query("unmatched", "uid", "9007199254740993")?;
        assert_eq!(checks["items"][0]["reviewer_str"], "9007199254741007");
        let subs = query("subscriptions", "subscription_id", "9007199254741001")?;
        let sub = &subs["items"][0];
        assert_eq!(sub["id_str"], order["subscription_id_str"]);
        assert_eq!(sub["user_id_str"], order["seat_user_id_str"]);
        assert_eq!(sub["version_id_str"], "9007199254740995");
        assert_eq!(sub["periods"][0]["id_str"], "9007199254741003");
        assert_eq!(sub["spec"]["service_id_str"], "9007199254740999");
        for key in ["uid", "org_id", "subscription_id"] {
            assert!(query("subscriptions", key, "9223372036854775808").is_err());
        }
        Ok(())
    }
}
