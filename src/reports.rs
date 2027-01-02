use crate::calendar::{DAY, date, day_start, periods, today};
use crate::storage::account_ids::{
    INJECTED_ID, INJECTED_PREFIX, UNASSIGNED, has_injected_id, injected_index_key,
};
use crate::storage::{Connection, params_from_iter};
use crate::{db::*, *};
use rusqlite::params;

#[cfg(test)]
mod daily;

pub fn billing(c: &Connection, u: &Value) -> Result<Value> {
    read_snapshot(c, |tx| billing_summary(tx, u))
}
fn billing_summary(c: &Connection, u: &Value) -> Result<Value> {
    let uid = int(&u["id"]);
    let g = keys::effective_group(c, u)?;
    let mut value = wallet::funds(c, uid)?;
    value["supported_models"] = json!(keys::priced_models(c)?(&g)?);
    value["concurrency_limit"] = json!(keys::effective_concurrency(
        &g["concurrency_limit"],
        &keys::user_limits(c, uid)?["concurrent"]
    ));
    for k in ["limit_unit", "rate_multiplier"] {
        value[k] = g[k].clone();
    }
    value["group"] = g["name"].clone();
    value["policy"] = g["billing_policy"].clone();
    value["group_status"] = g["status"].clone();
    let periods = periods(now());
    let limits = periods.map(|(field, start)| (int(&g[field]), start));
    let usage = crate::storage::quota::usage(c, uid, limits, text(&g["limit_unit"]))?;
    for ((field, _), used) in periods.into_iter().zip(usage) {
        if int(&g[field]) > 0 {
            value[field] = g[field].clone();
            value[field.replace("_limit", "_used")] = json!(used);
        }
    }
    Ok(value)
}

fn scope(uid: Option<i64>, start: i64) -> (String, Vec<Value>) {
    let mut w = "1=1".to_string();
    let mut p = vec![];
    if let Some(id) = uid {
        w.push_str(" AND l.user_id=?");
        p.push(json!(id));
    }
    if start > 0 {
        w.push_str(" AND l.created_at>=?");
        p.push(json!(start));
    }
    (w, p)
}
const SNAP: &str =
    "(CASE WHEN json_valid(l.pricing_snapshot) THEN l.pricing_snapshot ELSE '{}' END)";
const METRICS: &str = "user_id,requests,input_tokens,output_tokens,tokens,cost,actual_cost,
        duration_ms,duration_samples,first_at,last_at,reason,cache_rows,cache,frt,frt_samples,long";
const TOTALS: &str =
    "SELECT coalesce(sum(requests),0) requests,count(distinct user_id) users,coalesce(sum(input_tokens),0) input_tokens,coalesce(sum(output_tokens),0) output_tokens,
        coalesce(sum(cache),0) cache_tokens,coalesce(sum(cache_rows),0) cache_rows,coalesce(sum(tokens),0) tokens,
        coalesce(sum(cost),0) cost,coalesce(sum(actual_cost),0) actual_cost,coalesce(1.0*sum(duration_ms)/nullif(sum(duration_samples),0),0) avg_ms,
        1.0*sum(frt)/nullif(sum(frt_samples),0) frt_ms,coalesce(sum(frt_samples),0) frt_samples,coalesce(sum(duration_samples),0) duration_samples,coalesce(sum(duration_samples),0) duration_rows,
        coalesce(sum(duration_ms),0) duration_ms,min(first_at) first_at,max(last_at) last_at,coalesce(sum(long),0) long,
        coalesce(sum(requests) FILTER(WHERE reason<>'done'),0) failed";
const REASONS: &str = "(SELECT json_group_object(reason,n) FROM (SELECT reason,sum(requests) n FROM data GROUP BY reason))";
fn aggregate(c: &Connection, source: &str, p: &[Value]) -> Result<Value> {
    aggregate_with_reasons(c, source, p, REASONS)
}
fn aggregate_with_reasons(
    c: &Connection,
    source: &str,
    p: &[Value],
    reasons: &str,
) -> Result<Value> {
    let materialization = if c.is_postgres() {
        "MATERIALIZED"
    } else {
        "NOT MATERIALIZED"
    };
    let sql = format!(
        "WITH data AS {materialization} (SELECT {METRICS} FROM {source})
        {TOTALS},{reasons} end_reasons FROM data"
    );
    let mut r = one(c, &sql, params_from_iter(p.iter().map(bind)))?;
    decode_reasons(&mut r);
    Ok(r)
}
fn decode_reasons(row: &mut Value) {
    let mut counts = decode(&row["end_reasons"], json!({}));
    // An outcome found in the month can be absent from the week or today.
    if let Some(map) = counts.as_object_mut() {
        map.retain(|_, count| !count.is_null());
    }
    row["end_reasons"] = counts;
}

// The dashboard holds one snapshot for all three ranges. usage_totals has
// exact last_at per owner/reason, including repairs and historical imports.
// For a small outcome set SQLite can count them in the main scan instead of
// reading the entire month and extracting the boundary snapshots twice.
fn dashboard_reasons(c: &Connection, month: i64) -> Result<(String, Vec<Value>)> {
    if !c.is_postgres() {
        let args = rows(
            c,
            "SELECT DISTINCT reason FROM usage_totals WHERE last_at>=? LIMIT 9",
            [month],
        )?
        .into_iter()
        .map(|mut r| r["reason"].take())
        .collect::<Vec<_>>();
        // Keep the original grouping for non-string legacy values or many
        // outcomes. Only parameter positions, never labels, enter the SQL.
        if (1..=8).contains(&args.len()) && args.iter().all(Value::is_string) {
            let counts = (1..=args.len())
                .map(|i| format!("?{i},sum(requests) FILTER(WHERE reason=?{i})"))
                .collect::<Vec<_>>()
                .join(",");
            return Ok((format!("json_object({counts})"), args));
        }
    }
    Ok((REASONS.into(), vec![]))
}
// The weekly headline and three rankings share one projection. This also
// parses the JSON on the first partial day only once across all four reads.
fn dashboard_week(
    c: &Connection,
    start: i64,
    reasons: &str,
    args: &[Value],
) -> Result<(Value, [Vec<Value>; 3])> {
    let source =
        crate::storage::daily::projection(None, start, None, &format!("{METRICS},model,channel"));
    let top = |key: &str, limit: usize| {
        // Keep numeric user IDs separate from nullable text on both engines.
        let (id, label) = if key == "user_id" {
            (key, "CAST(NULL AS TEXT)")
        } else {
            ("CAST(NULL AS BIGINT)", key)
        };
        format!(
            "SELECT * FROM (SELECT '{key}' dimension,{id} user_id,{label} label,
                sum(requests) requests,sum(input_tokens) input_tokens,sum(output_tokens) output_tokens,
                sum(tokens) tokens,sum(cost) cost,sum(actual_cost) actual_cost FROM data
                GROUP BY {key} ORDER BY actual_cost DESC,requests DESC LIMIT {limit}) subset"
        )
    };
    let sql = format!(
        "WITH data AS MATERIALIZED {source}, totals AS ({TOTALS},{reasons} end_reasons FROM data), ranked AS ({} UNION ALL {} UNION ALL {})
         SELECT totals.*,t.dimension,t.user_id,t.label,u.email,u.display_name,u.status,
             t.requests rank_requests,t.input_tokens rank_input_tokens,t.output_tokens rank_output_tokens,
             t.tokens rank_tokens,t.cost rank_cost,t.actual_cost rank_actual_cost
         FROM totals LEFT JOIN ranked t ON TRUE LEFT JOIN users u ON u.id=t.user_id
         ORDER BY t.dimension,t.actual_cost DESC,t.requests DESC",
        top("user_id", 10),
        top("channel", 20),
        top("model", 12)
    );
    let mut totals = Value::Null;
    let mut rankings = [vec![], vec![], vec![]];
    for mut result in rows(c, &sql, params_from_iter(args.iter().map(bind)))? {
        // A left join keeps the zero-valued headline even for an empty week.
        let fields = result.as_object_mut().unwrap();
        let dimension = fields.remove("dimension").unwrap();
        let label = fields.remove("label").unwrap();
        let mut row = json!({});
        for key in ["user_id", "email", "display_name", "status"] {
            row[key] = fields.remove(key).unwrap();
        }
        for key in [
            "requests",
            "input_tokens",
            "output_tokens",
            "tokens",
            "cost",
            "actual_cost",
        ] {
            row[key] = fields.remove(&format!("rank_{key}")).unwrap();
        }
        if totals.is_null() {
            totals = result;
            decode_reasons(&mut totals);
        }
        if dimension.is_null() {
            continue;
        }
        if dimension == "user_id" {
            row["key"] = row["user_id"].clone();
            api_fields::preserve_large_ids(&mut row, &["user_id"]);
            rankings[0].push(row);
        } else {
            for k in ["user_id", "email", "display_name", "status"] {
                row.as_object_mut().unwrap().remove(k);
            }
            row[text(&dimension)] = label.clone();
            row["key"] = label;
            rankings[if dimension == "channel" { 1 } else { 2 }].push(row);
        }
    }
    Ok((totals, rankings))
}
fn series(c: &Connection, uid: Option<i64>, days: i64, today: i64) -> Result<Vec<Value>> {
    let start = today - (days - 1) * DAY;
    let source = crate::storage::daily::window(uid, start, None);
    let sql=format!("SELECT date(day,'unixepoch','+8 hours') date,sum(requests) requests,count(distinct user_id) users,sum(input_tokens) input_tokens,
        sum(output_tokens) output_tokens,sum(tokens) tokens,sum(actual_cost) cost,sum(actual_cost) actual_cost,
        coalesce(sum(cache),0) cache_tokens FROM {source} GROUP BY day");
    let mut items = HashMap::new();
    for v in rows(c, &sql, [])? {
        items.insert(text(&v["date"]).to_owned(), v);
    }
    Ok((0..days).map(|i|{
        let d=date(start+i*DAY);
        let mut v=items.remove(&d).unwrap_or_else(||json!({"date":d,"requests":0,"users":0,"tokens":0,"input_tokens":0,"output_tokens":0,"cache_tokens":0,"cost":0,"actual_cost":0}));
        if uid.is_some(){
            v.as_object_mut().unwrap().remove("users");
        }
        v["label"]=json!(&d[5..]);v
    }).collect())
}
fn top_models(c: &Connection, uid: i64) -> Result<Vec<Value>> {
    // Personal overview includes upstream cache tokens and counts all dates.
    // The separate usage page groups the selected time range by request count.
    rows(c,"WITH per_model AS (
        SELECT coalesce(nullif(model,''),'—') model,sum(requests) requests,
        coalesce(sum(tokens),0) tokens,
        coalesce(sum(actual_cost),0) cost FROM usage_daily WHERE user_id=? AND first_at>=0 GROUP BY model),
        ranked AS (SELECT *,row_number() OVER (ORDER BY tokens DESC,model) seq FROM per_model)
        SELECT CASE WHEN min(seq)>6 THEN '其他 '||count(*)||' 个' ELSE min(model) END model,
        sum(requests) requests,sum(tokens) tokens,sum(cost) cost
        FROM ranked GROUP BY CASE WHEN seq<7 THEN seq ELSE 7 END ORDER BY min(seq)",[uid])
}
// Keep latest_call as a timestamp for existing clients. Resolve only that
// instant, using the same user scope and request ID as the usage log.
fn latest_call_detail(c: &Connection, uid: Option<i64>, at: &Value) -> Result<Value> {
    let Some(at) = at.as_i64() else {
        return Ok(Value::Null);
    };
    let (scope, mut args) = scope(uid, 0);
    args.push(json!(at));
    let request_id = usage_id_sql!("", "");
    let mut detail = one(
        c,
        &format!(
            "SELECT l.user_id,l.model,l.created_at,l.actual_cost,{request_id} request_id,
            json_extract({SNAP},'$.end_reason') end_reason FROM usage_logs l
            WHERE {scope} AND l.created_at=? ORDER BY l.id DESC LIMIT 1"
        ),
        params_from_iter(args.iter().map(bind)),
    )?;
    api_fields::preserve_large_ids(&mut detail, &["user_id"]);
    Ok(detail)
}

pub fn overview(c: &Connection, u: &Value) -> Result<Value> {
    read_snapshot(c, |tx| overview_summary(tx, u))
}

// Match /keys without reading secrets, loading models or querying each key.
fn key_counts(c: &Connection, uid: i64) -> Result<Value> {
    let counts = rows(
        c,
        "SELECT k.route_group_id,m.team_id,count(*) total,
            count(CASE WHEN k.status='active' AND (k.expires_at=0 OR k.expires_at>?)
                AND (k.quota=0 OR k.used_quota<k.quota)
                AND (x.key_id IS NULL OR m.team_id IS NOT NULL) THEN 1 END) active
         FROM api_keys k LEFT JOIN team_keys x ON x.key_id=k.id
         LEFT JOIN team_members m ON m.id=x.member_id AND m.user_id=k.user_id AND m.ended IS NULL
         WHERE k.user_id=? GROUP BY k.route_group_id,m.team_id",
        params![now(), uid],
    )?;
    let total: i64 = counts.iter().map(|r| int(&r["total"])).sum();
    if counts.iter().all(|r| int(&r["active"]) == 0) {
        return Ok(json!({"total":total,"active":0}));
    }
    let mut teams = HashMap::new();
    if counts
        .iter()
        .any(|r| r["team_id"].is_i64() && int(&r["active"]) > 0)
        && site::published(c)?["features"]["teams"] == true
    {
        for payer in keys::team_payers(c, uid, 0, 0)? {
            teams.insert(
                int(&payer["team_id"]),
                (int(&payer["id"]), payer["group_id"].as_i64()),
            );
        }
    }
    let groups = rows(
        c,
        "SELECT id,status,key_access,key_user_ids FROM groups WHERE status='active' ORDER BY id",
        [],
    )?;
    let mut active = 0;
    for row in counts {
        let Some(gid) = row["route_group_id"].as_i64() else {
            continue;
        };
        let eligible = if let Some(team) = row["team_id"].as_i64() {
            let Some(&(owner, preferred)) = teams.get(&team) else {
                continue;
            };
            let selected = groups
                .iter()
                .filter(|g| keys::selectable(g, owner))
                .min_by_key(|g| (g["id"].as_i64() != preferred, g["key_access"] != "public"));
            selected.is_some_and(|g| g["id"] == gid)
        } else {
            groups
                .iter()
                .any(|g| g["id"] == gid && keys::selectable(g, uid))
        };
        if eligible {
            active += int(&row["active"]);
        }
    }
    Ok(json!({"total":total,"active":active}))
}

#[test]
fn overview_counts_current_key_grants_and_checks_team_payer_separately() -> Result<()> {
    let c = Connection::open_in_memory()?;
    c.execute_batch(include_str!("schema.sql"))?;
    c.execute_batch(
        "INSERT INTO groups(id,name,key_access,key_user_ids) VALUES
            (1,'open','public','[]'),(2,'private','exclusive','[2]');
         INSERT INTO users(id,email,aff_code,password_hash,group_id) VALUES
            (1,'member','M','-',1),(2,'owner','O','-',2);
         INSERT INTO teams(id,name,owner_id,created) VALUES (1,'team',2,0);
         INSERT INTO team_members(id,team_id,user_id,joined) VALUES (1,1,1,0);
         INSERT INTO api_keys(id,user_id,key,status,route_group_id) VALUES
            (1,1,'a','active',1),(2,1,'b','active',2),(3,1,'c','active',2),
            (4,1,'d','revoked',1),(5,1,'e','active',NULL);
         INSERT INTO team_keys(key_id,member_id) VALUES (3,1);",
    )?;
    assert_eq!(key_counts(&c, 1)?, json!({"total":5,"active":2}));
    c.execute("UPDATE groups SET key_user_ids='[]' WHERE id=2", [])?;
    assert_eq!(key_counts(&c, 1)?["active"], 1);
    c.execute("UPDATE groups SET status='disabled' WHERE id=1", [])?;
    assert_eq!(key_counts(&c, 1)?, json!({"total":5,"active":0}));
    Ok(())
}

fn overview_summary(c: &Connection, u: &Value) -> Result<Value> {
    let uid = int(&u["id"]);
    let mut out = billing_summary(c, u)?;
    let keys = key_counts(c, uid)?;
    let today = today();
    out["today"] = aggregate(
        c,
        &crate::storage::daily::window(Some(uid), today, None),
        &[],
    )?;
    out["total"] = aggregate(c, "usage_totals WHERE user_id=?", &[json!(uid)])?;
    let t = &out["total"];
    let span = if int(&t["first_at"]) == 0 || int(&t["last_at"]) == 0 {
        0.
    } else {
        ((int(&t["last_at"]) - int(&t["first_at"])) as f64 / 60.).max(1.)
    };
    let per_minute = |n: f64| if span > 0. { n / span } else { 0. };
    out["perf"] = json!({"rpm":per_minute(num(&t["requests"])),"tpm":per_minute(num(&t["input_tokens"])+num(&t["output_tokens"])),"avg_ms":t["avg_ms"],"samples":t["duration_samples"],"span_minutes":span});
    out["keys"] = keys;
    out["project"] = site::personal_project(uid);
    out["has_subscriptions"] = json!(
        scalar(
            c,
            "SELECT EXISTS(SELECT 1 FROM customer_subscriptions WHERE user_id=?)",
            [uid],
        )? != 0
    );
    out["has_invoices"] = json!(
        scalar(
            c,
            "SELECT EXISTS(SELECT 1 FROM service_cases WHERE user_id=? AND kind='invoice')",
            [uid],
        )? != 0
    );
    out["checkin"] = rewards::status(c, uid, false)?;
    out["latest_call"] = out["total"]["last_at"].clone();
    out["latest_call_detail"] = latest_call_detail(c, Some(uid), &out["latest_call"])?;
    out["series"] = json!(series(c, Some(uid), 14, today)?);
    out["by_model"] = json!(top_models(c, uid)?);
    Ok(out)
}
fn range(cx: &Call) -> (&str, i64) {
    match cx.query("range") {
        "week" => ("week", now() - 7 * DAY),
        "month" => ("month", now() - 30 * DAY),
        "all" => ("all", 0),
        _ => ("day", today()),
    }
}
fn usage_number(s: &str) -> Result<Value> {
    match s {
        "true" => Ok(json!(1)),
        "false" => Ok(json!(0)),
        _ => serde_json::from_str::<Value>(s)
            .ok()
            .filter(Value::is_number)
            .ok_or_else(|| Error::bad("数值筛选不正确")),
    }
}
pub(crate) fn usage(c: &Connection, cx: &Call, uid: Option<i64>) -> Result<Value> {
    let admin = uid.is_none();
    let (span, default) = range(cx);
    let upstream_cache = admin && cx.path.ends_with("/cache/upstreams");
    let (since, until) = if upstream_cache {
        let until = cx.n("until", now() + 1);
        (cx.n("since", until.saturating_sub(DAY)), until)
    } else {
        (
            cx.n("since", if admin { 0 } else { default }),
            cx.n("until", 0),
        )
    };
    let (mut w, mut p) = scope(uid, since);
    let exporting = cx.path.ends_with("/export.csv");
    let (limit, offset) = if exporting {
        (10000, 0)
    } else {
        let (l, o) = cx.page();
        (l.min(if admin { 500 } else { 200 }), o)
    };
    if until > 0 {
        w.push_str(" AND l.created_at<?");
        p.push(json!(until));
    }
    let scope_params = p.len();
    let scope_len = w.len();
    if admin && !cx.query("email").is_empty() {
        w.push_str(" AND l.user_id IN (SELECT id FROM users WHERE lower(email)=lower(?))");
        p.push(json!(cx.query("email")));
    }
    if admin && !cx.query("user_id").is_empty() {
        w.push_str(" AND l.user_id=?");
        p.push(usage_number(cx.query("user_id"))?);
    }
    // Both event types share the user and date filters. Any call-specific
    // predicate added below excludes check-ins, including future filters.
    let shared_len = w.len();
    let model = cx.query("model");
    // Model analysis links identify one literal value. A name ending in '*'
    // or containing a comma must not widen a drill-down to other models.
    if admin && cx.query("model_match") == "missing" {
        w.push_str(" AND nullif(l.model,'') IS NULL");
    } else if admin && cx.query("model_match") == "exact" {
        w.push_str(" AND l.model=?");
        p.push(json!(model));
    } else if let Some(prefix) = model.strip_suffix('*') {
        w.push_str(" AND instr(lower(l.model),lower(?))=1");
        p.push(json!(prefix));
    } else if model.contains(',') {
        w.push_str(" AND l.model IN (SELECT value FROM json_each(?))");
        p.push(json!(model.split(',').map(str::trim).collect::<Vec<_>>()));
    } else if !model.is_empty() {
        w.push_str(" AND l.model=?");
        p.push(json!(model.trim()));
    }
    let owner_only = w.len() == shared_len;
    let reason = format!("coalesce(json_extract({SNAP},'$.end_reason'),'done')");
    match cx.query("end_reason") {
        "" => (),
        "failed" => w.push_str(&format!(" AND {reason}<>'done'")),
        s => {
            w.push_str(&format!(" AND {reason}=?"));
            p.push(json!(s));
        }
    }
    // The all-time projection has exactly two dimensions: owner and reason.
    // Any later predicate (including "check-ins only") rules it out.
    let totals_len = owner_only.then_some(w.len());
    // Only dimensions in the daily key can be filtered after aggregation.
    // New filters default to examining individual logs.
    let mut by_day = true;
    if admin {
        let from = cx.query("switched_from");
        if cx.query("failover") == "1" || !from.is_empty() {
            by_day = false;
            let attempts = format!(
                "CASE WHEN json_type({SNAP},'$.attempts')='array'
                THEN json_extract({SNAP},'$.attempts') ELSE '[]' END"
            );
            w.push_str(&format!(" AND json_array_length({attempts})>1"));
            if !from.is_empty() {
                let id = from
                    .parse::<i64>()
                    .ok()
                    .filter(|n| *n > 0 && n.to_string() == from)
                    .ok_or_else(|| Error::bad("切出账号编号无效"))?;
                // A final rejection has a status too, but did not lead to
                // another dispatch. Only earlier inventory attempts count.
                w.push_str(&format!(
                    " AND EXISTS (SELECT 1 FROM json_each({attempts}) a
                    WHERE CAST(a.key AS BIGINT)<json_array_length({attempts})-1
                    AND CASE WHEN json_valid(a.value) THEN
                      CAST(json_extract(a.value,'$.injected') AS TEXT)='0'
                      AND json_extract(a.value,'$.status') IS NOT NULL
                      AND json_extract(a.value,'$.id')=? ELSE FALSE END)"
                ));
                p.push(json!(id.to_string()));
            }
        }
        match (
            cx.query("account_id"),
            cx.q.get("injected_account_id").map(String::as_str),
            cx.query("account_source"),
        ) {
            (_, None, "") => (),
            ("", None, "unknown") => {
                by_day = false;
                w.push_str(" AND ");
                w.push_str(&UNASSIGNED);
            }
            ("", Some(id), "") if has_injected_id(id) => {
                by_day = false;
                let key = injected_index_key(c.is_postgres());
                w.push_str(&format!(
                    " AND l.upstream_account_id IS NULL AND ({INJECTED_ID}) IS NOT NULL AND ({key})=?"
                ));
                if c.is_postgres() && id.len() >= INJECTED_PREFIX {
                    p.push(json!(id.chars().take(INJECTED_PREFIX).collect::<String>()));
                    w.push_str(&format!(" AND ({INJECTED_ID})=?"));
                }
                p.push(json!(id));
            }
            _ => return Err(Error::bad("上游账号筛选条件无效或冲突")),
        }
    }
    for (k, expr) in [
        ("channel", "l.channel"),
        ("mode", "l.billing_mode"),
        ("request_id", usage_id_sql!("", "")),
        ("policy", "json_extract(@,'$.policy')"),
        ("effort", "json_extract(@,'$.reasoning_effort')"),
        ("resolution", "json_extract(@,'$.resolution')"),
        ("client_ip", "json_extract(@,'$.client_ip')"),
    ] {
        let s = cx.query(k);
        if s.is_empty() {
            continue;
        }
        by_day &= k == "channel";
        w.push_str(&format!(" AND {}=?", expr.replace('@', SNAP)));
        p.push(json!(s));
    }
    for (k, expr) in [
        ("api_key_id", "l.api_key_id="),
        ("account_id", "l.upstream_account_id="),
        ("group_id", "json_extract(@,'$.group_id')="),
        ("slow_ms", "l.duration_ms>"),
        ("max_ms", "l.duration_ms<="),
        ("first_ms", "json_extract(@,'$.frt_ms')>"),
        ("max_first_ms", "json_extract(@,'$.frt_ms')<="),
        ("min_cost", "l.actual_cost>="),
        ("max_cost", "l.actual_cost<="),
        (
            "min_tokens",
            "(coalesce(json_extract(@,'$.total_ctx'),l.input_tokens)+l.output_tokens)>=",
        ),
        (
            "max_tokens",
            "(coalesce(json_extract(@,'$.total_ctx'),l.input_tokens)+l.output_tokens)<=",
        ),
        ("stream", "l.stream="),
    ] {
        let s = cx.query(k);
        if s.is_empty() || (!admin && k != "api_key_id") {
            continue;
        }
        by_day &= matches!(k, "api_key_id" | "account_id");
        w.push_str(&format!(" AND {}?", expr.replace('@', SNAP)));
        p.push(usage_number(s)?);
    }
    let keyword = cx.query("keyword").trim();
    let include_checkins = admin
        && cx.path == "/api/admin/usage"
        && cx.query("analysis") != "model"
        && matches!(cx.query("include_checkins"), "true" | "only");
    let checkins = (include_checkins && w.len() == shared_len).then(|| {
        let mut filter = format!("{w} AND l.reason='checkin'");
        let mut args = p.clone();
        if !keyword.is_empty() && !"签到奖励".contains(keyword) {
            filter.push_str(" AND l.user_id IN (SELECT id FROM users WHERE instr(lower(email),lower(?))>0 OR instr(lower(display_name),lower(?))>0)");
            args.extend([json!(keyword), json!(keyword)]);
        }
        (filter, args)
    });
    if include_checkins && cx.query("include_checkins") == "only" {
        w.push_str(" AND 1=0");
    }
    if admin && !keyword.is_empty() {
        by_day = false;
        let request_key = usage_id_sql!("", "");
        w.push_str(&format!(" AND (instr(lower(l.model),lower(?))>0 OR instr({request_key},?)>0 OR l.user_id IN (SELECT id FROM users WHERE instr(lower(email),lower(?))>0 OR instr(lower(display_name),lower(?))>0) OR l.api_key_id IN (SELECT id FROM api_keys WHERE instr(lower(name),lower(?))>0))"));
        p.extend(vec![json!(keyword); 5]);
    }
    // A stored inventory ID, including zero, takes precedence over any
    // snapshot marker. Keep the original admin snapshot intact for inspection.
    let injected = format!("CASE WHEN l.upstream_account_id IS NULL THEN {INJECTED_ID} END");
    if upstream_cache {
        // Use the same filters as the log list, before pagination. Daily totals
        // cannot tell us which inputs had a measured read (including a real 0).
        let sql = format!("WITH calls AS (
            SELECT l.channel,l.upstream_account_id,{injected} injected_account_id,
                CASE WHEN l.token_source='upstream' THEN json_extract({SNAP},'$.cache_read_tokens') END rd,
                json_extract({SNAP},'$.total_ctx') inputs
            FROM usage_logs l WHERE {w} AND {reason}='done' AND coalesce(l.channel,'')<>''
        ), measured AS (
            SELECT *,inputs>0 AND rd BETWEEN 0 AND inputs AS known FROM calls
        )
        SELECT channel,upstream_account_id,injected_account_id,count(*) requests,count(*) FILTER(WHERE known) reported,
            sum(rd) FILTER(WHERE known) cache_read_tokens,sum(inputs) FILTER(WHERE known) total_input_tokens
        FROM measured GROUP BY channel,upstream_account_id,injected_account_id
        ORDER BY channel,requests DESC,upstream_account_id,injected_account_id");
        let mut items = rows(c, &sql, params_from_iter(p.iter().map(bind)))?;
        for row in &mut items {
            api_fields::preserve_large_ids(row, &["upstream_account_id"]);
        }
        return Ok(json!({"items":items, "since":since, "until":until}));
    }
    let tx = c.unchecked_transaction()?;
    let analysis = admin && !exporting && cx.query("analysis") == "model";
    let analysis_sort = if analysis {
        Some(match cx.query("analysis_sort") {
            "" | "tokens" => "tokens",
            "requests" => "requests",
            "failed" => "failed",
            "actual_cost" => "actual_cost",
            _ => return Err(Error::bad("模型分析排序无效")),
        })
    } else {
        None
    };
    // Keep the model ranking and the headline totals on the same projection,
    // including filters that need the raw snapshot instead of daily counters.
    let all_time = since <= 0 && until <= 0;
    let (source, filters) = if !analysis && all_time && totals_len == Some(w.len()) {
        let filter = w.replace(&reason, "l.reason");
        (format!("usage_totals l WHERE {filter}"), &p[..])
    } else if by_day {
        let source = crate::storage::daily::window(uid, since, (until > 0).then_some(until));
        let filter = w[scope_len..].replace(&reason, "l.reason");
        (format!("{source} l WHERE 1=1{filter}"), &p[scope_params..])
    } else if tx.is_postgres() {
        let filter = w.replace("l.created_at", "l.first_at");
        (format!("usage_samples l WHERE {filter}"), &p[..])
    } else {
        (
            format!("usage_samples WHERE id IN (SELECT l.id FROM usage_logs l WHERE {w})"),
            &p[..],
        )
    };
    let mut totals = if exporting {
        Value::Null
    } else {
        aggregate(&tx, &source, filters)?
    };
    let models = if let Some(sort) = analysis_sort {
        let sql = format!(
            "SELECT nullif(model,'') model,count(*) OVER() model_count,sum(requests) requests,
            coalesce(sum(requests) FILTER(WHERE reason<>'done'),0) failed,
            coalesce(sum(tokens),0) tokens,coalesce(sum(actual_cost),0) actual_cost,
            1.0*sum(duration_ms)/nullif(sum(duration_samples),0) avg_ms,
            1.0*sum(frt)/nullif(sum(frt_samples),0) frt_ms
            FROM {source} GROUP BY nullif(model,'')
            ORDER BY {sort} DESC,model ASC NULLS LAST LIMIT {limit} OFFSET {offset}"
        );
        Some(rows(&tx, &sql, params_from_iter(filters.iter().map(bind)))?)
    } else {
        None
    };
    let mut columns = if admin {
        format!(",u.email,u.display_name,{injected} injected_account_id")
    } else {
        String::new()
    };
    // Page a narrow event index before loading details. A ledger ID can equal
    // a call ID, so the discriminator is also part of the stable page order.
    let checkin_count = if let Some((filter, args)) = &checkins {
        scalar(
            &tx,
            &format!("SELECT count(*) FROM credit_ledger l WHERE {filter}"),
            params_from_iter(args.iter().map(bind)),
        )?
    } else {
        0
    };
    let total = int(&totals["requests"]) + checkin_count;
    // The count and page share a snapshot. For an unfiltered feed the index
    // can be read from either end. Avoid reversing a sparse filtered search
    // (the first match could be millions of unrelated entries away).
    let remaining = total - offset;
    let reverse =
        !exporting && all_time && w.len() == scope_len && remaining > 0 && remaining <= offset;
    let (page_limit, skip) = if reverse {
        (limit.min(remaining), (remaining - limit).max(0))
    } else {
        (limit, offset)
    };
    let (page, joins, order) = if let Some((filter, args)) = checkins {
        p.extend(args);
        let ordering = if reverse {
            "created_at ASC NULLS FIRST,is_checkin ASC,id ASC"
        } else {
            "created_at DESC NULLS LAST,is_checkin DESC,id DESC"
        };
        columns.push_str(",reward.id checkin_id,reward.user_id checkin_user_id,reward.amount checkin_amount,reward.created_at checkin_at");
        (
            format!("SELECT l.id,l.created_at,0 AS is_checkin FROM usage_logs l WHERE {w}
                UNION ALL SELECT l.id,l.created_at,1 AS is_checkin FROM credit_ledger l WHERE {filter}
                ORDER BY {ordering}"),
            "LEFT JOIN usage_logs l ON p.is_checkin=0 AND p.id=l.id
             LEFT JOIN credit_ledger reward ON p.is_checkin=1 AND p.id=reward.id
             LEFT JOIN users u ON coalesce(l.user_id,reward.user_id)=u.id",
            "ORDER BY p.created_at DESC NULLS LAST,p.is_checkin DESC,p.id DESC",
        )
    } else {
        let direction = if reverse { "ASC" } else { "DESC" };
        (
            format!("SELECT l.id FROM usage_logs l WHERE {w} ORDER BY l.id {direction}"),
            "CROSS JOIN usage_logs l LEFT JOIN users u ON l.user_id=u.id",
            "WHERE p.id=l.id ORDER BY p.id DESC",
        )
    };
    p.push(json!(page_limit));
    p.push(json!(skip));
    // Drive lookups from this page. A reordered join scans the entire log a
    // second time just to satisfy ORDER BY, even with LIMIT 1.
    let sql=format!("WITH page AS MATERIALIZED ({page} LIMIT ? OFFSET ?)
        SELECT l.*,k.name key_name{columns},entry.id ledger_id,entry.amount ledger_amount FROM page p
        {joins} LEFT JOIN api_keys k ON l.api_key_id=k.id AND l.user_id=k.user_id
        LEFT JOIN credit_ledger entry ON entry.idem_key=json_extract({SNAP},'$.ledger_key') AND entry.user_id=l.user_id AND entry.reason='usage'
        {order}");
    let mut logs = if !exporting && offset >= total {
        Vec::new()
    } else {
        rows(&tx, &sql, params_from_iter(p.iter().map(bind)))?
    };
    for row in &mut logs {
        if let Some(id) = row["checkin_id"].as_i64() {
            *row = json!({
                "id":format!("checkin:{id}"), "record_type":"checkin",
                "created_at":row["checkin_at"], "user_id":row["checkin_user_id"],
                "email":row["email"], "display_name":row["display_name"],
                "ledger_id":id, "ledger_amount":row["checkin_amount"]
            });
            api_fields::preserve_large_ids(row, &["user_id", "ledger_id"]);
            continue;
        }
        if include_checkins {
            for field in [
                "checkin_id",
                "checkin_user_id",
                "checkin_amount",
                "checkin_at",
            ] {
                row.as_object_mut().unwrap().remove(field);
            }
        }
        let mut snap = decode(&row["pricing_snapshot"], Value::Null);
        if cfg!(feature = "indexed-usage")
            && !text(&row["request_id"]).is_empty()
            && (snap.is_null() || snap.is_object())
        {
            snap["request_id"] = row["request_id"].clone();
        }
        if !admin {
            if !exporting {
                row.as_object_mut().unwrap().remove("key_name");
            }
            for field in ["upstream_account_id", "account_cost"] {
                row.as_object_mut().unwrap().remove(field);
            }
            if let Some(map) = snap.as_object_mut() {
                map.remove("ledger_key");
                map.remove("attempts");
                map.remove("upstream_request_id");
                map.remove("injected_account_id");
            }
        }
        if !exporting {
            api_fields::preserve_large_ids(&mut snap, &["group_id"]);
            api_fields::preserve_large_ids(
                row,
                &[
                    "id",
                    "user_id",
                    "api_key_id",
                    "ledger_id",
                    "upstream_account_id",
                ],
            );
        }
        row["pricing_snapshot"] = snap;
    }
    if exporting {
        tx.commit()?;
        return Ok(Value::Array(logs));
    }
    for key in ["first_at", "last_at", "duration_ms", "duration_rows"] {
        totals.as_object_mut().unwrap().remove(key);
    }
    let mut data =
        json!({"total":totals["requests"],"limit":limit,"offset":offset,"totals":totals});
    if admin {
        if include_checkins {
            data["total"] = json!(total);
            data["checkin_count"] = json!(checkin_count);
        }
        data["logs"] = Value::Array(logs);
        if let Some(models) = models {
            data["by_model"] = Value::Array(models);
        }
    } else {
        // Offer all models used in the selected time window, even when the
        // current page is narrowed to a specific model, key or request.
        let source = crate::storage::daily::breakdown(uid, since, (until > 0).then_some(until));
        let mut summary=one(&tx,&format!("SELECT coalesce(sum(requests),0) requests,coalesce(sum(input_tokens),0) input_tokens,
            coalesce(sum(output_tokens),0) output_tokens,coalesce(sum(cost),0) cost FROM {source} WHERE first_at>=0"),[])?;
        summary["by_model"] = json!(rows(
            &tx,
            &format!(
                "SELECT model,sum(requests) reqs,coalesce(sum(raw_tokens),0) tokens
            FROM {source} WHERE first_at>=0 GROUP BY model ORDER BY reqs DESC"
            ),
            []
        )?);
        data["since"] = json!(since);
        data["until"] = json!((until > 0).then_some(until));
        data["range"] = json!(span);
        data["recent"] = Value::Array(logs);
        data["summary"] = summary;
    }
    tx.commit()?;
    Ok(data)
}

pub fn live(c: &Connection, uid: Option<i64>) -> Result<Value> {
    let at = now();
    let day = day_start(at);
    let source = crate::storage::daily::window(uid, day, None);
    let (w, mut p) = scope(uid, at - 59);
    p.push(json!(at));
    let mut d = one(
        c,
        &format!(
            "SELECT count(*) rpm,coalesce(sum(coalesce(json_extract({SNAP},'$.total_ctx'),input_tokens)+output_tokens),0) tpm,
                (SELECT coalesce(sum(actual_cost),0) FROM {source}) today_cost
             FROM usage_logs l WHERE {w} AND l.created_at<=?"
        ),
        params_from_iter(p.iter().map(bind)),
    )?;
    d["as_of"] = json!(at);
    d["day_start"] = json!(day);
    d["window_seconds"] = json!(60);
    d["timezone"] = json!("Asia/Shanghai");
    Ok(d)
}
// Rolling dashboard windows have no upper bound. Only the first incomplete
// local day needs raw entries. Keep the range predicates indexable.
fn ledger_window(c: &Connection, since: i64) -> Result<Vec<Value>> {
    let start = calendar::day_start(since);
    let boundary = if start == since {
        start
    } else {
        start + calendar::DAY
    };
    let first = (boundary + calendar::OFFSET) / calendar::DAY;
    rows(c,
        "SELECT reason,CAST(sum(entries) AS BIGINT) AS count,sum(amount)+sum(amount_err) AS amount,sum(credits)+sum(credits_err) AS credits
         FROM (
           SELECT reason,entries,amount,amount_err,credits,credits_err FROM ledger_global WHERE day_no>=?1
           UNION ALL
           SELECT reason,1,amount,0,CASE WHEN amount>0 THEN amount ELSE 0 END,0
           FROM credit_ledger INDEXED BY ix_ledger_window WHERE created_at>=?2 AND created_at<?3
         ) l GROUP BY reason",
        params![first,since,boundary])
}

pub fn stats(c: &Connection, days: i64) -> Result<Value> {
    let at = now();
    let today = day_start(at);
    let week = at - 7 * DAY;
    let month = at - 30 * DAY;
    let tx = c.unchecked_transaction()?;
    let mut windows = json!({});
    let mut users = one(
        &tx,
        "SELECT count(*) total,coalesce(sum(created_at>=?),0) new_today,coalesce(sum(created_at>=?),0) new_week,coalesce(sum(created_at>=?),0) new_month FROM users",
        params![today, week, month],
    )?;
    let (reasons, args) = dashboard_reasons(&tx, month)?;
    let (mut weekly, [top_users, by_channel, by_model]) =
        dashboard_week(&tx, week, &reasons, &args)?;
    for (key, start) in [("today", today), ("week", week), ("month", month)] {
        let totals = if key == "week" {
            weekly.take()
        } else {
            let source = crate::storage::daily::projection(None, start, None, METRICS);
            aggregate_with_reasons(&tx, &source, &args, &reasons)?
        };
        let mut ledger = json!({});
        let mut admin_credits = 0.;
        for mut r in ledger_window(&tx, start)? {
            let k = text(&r["reason"]).to_string();
            // Manual debits affect the ledger net, not the amount given away.
            if k == "admin" {
                admin_credits = num(&r["credits"]);
            }
            r.as_object_mut().unwrap().remove("credits");
            ledger[k] = r;
        }
        let amt = |k: &str| num(&ledger[k]["amount"]);
        let orders = one(
            &tx,
            "SELECT count(*) count,coalesce(sum(amount),0) usd,coalesce(sum(pay_amount_cny),0) cny,coalesce(sum(pay_amount_mao),0) mao,
             sum(CASE WHEN pay_amount_cny IS NOT NULL THEN pay_amount END) received_cny,
             sum(CASE WHEN pay_amount_mao IS NOT NULL THEN pay_amount END) received_mao
             FROM orders WHERE status='completed' AND completed_at>=? AND NOT EXISTS (
                SELECT 1 FROM checkout_quotes q WHERE q.order_id=orders.id AND q.version_id IS NOT NULL)",
            [start],
        )?;
        users[format!("active_{key}")] = totals["users"].clone();
        windows[key] = json!({"usage":totals,"orders":orders,"ledger":ledger,
            "recharge":amt("recharge")+amt("offline_recharge"),"redeem":amt("redeem"),
            "consumed":-amt("usage"),"plans":-amt("plan"),
            "giveaway":amt("checkin")+amt("signup")+amt("affiliate")+amt("admin_gift")+admin_credits});
    }
    let total = aggregate(&tx, "usage_totals", &[])?;
    let balances = one(
        &tx,
        &format!(
            "SELECT count(*) users,coalesce(sum(max(balance,0)),0) owed,
            coalesce(sum(min(balance,0)),0) overdrawn,
            count(*) FILTER (WHERE debt>1e-12) debt_users,
            coalesce(sum(debt) FILTER (WHERE debt>1e-12),0) debt FROM ({}) accounts",
            wallet::ACCOUNT_BALANCES
        ),
        [],
    )?;
    let latest = latest_call_detail(&tx, None, &total["last_at"])?;
    let out = json!({"generated_at":at,"windows":windows,"users":users,"latest_call":total["last_at"],"latest_call_detail":latest,"total_usage":total,"balances":balances,
        "series":series(&tx,None,days,today)?,"by_channel":by_channel,"by_model":by_model,"top_users":top_users});
    tx.commit()?;
    Ok(out)
}
pub(crate) fn ranking(c: &Connection, cx: &Call, uid: Option<i64>) -> Result<Value> {
    let flags = &site::published(c)?["features"];
    let public = uid.is_none();
    if (public && (flags["home"] != true || flags["public_ranking"] != true))
        || (!public && flags["leaderboard"] != true)
    {
        return Err(Error::missing());
    }
    let metric = match cx.query("metric") {
        m @ ("input_tokens" | "output_tokens" | "requests" | "total_tokens") => m,
        "" => "total_tokens",
        _ => return Err(Error::bad("无效的排行指标")),
    };
    let page = cx.n("page", 1);
    let size = if public { 20 } else { cx.n("page_size", 20) };
    if !(1..=1_000_000).contains(&page) || !(1..=100).contains(&size) {
        return Err(Error::bad("分页参数无效"));
    }
    let days = match (public, cx.query(if public { "days" } else { "range" })) {
        (true, "" | "7") | (false, "7d") => 7,
        (true, "30") | (false, "30d") => 30,
        (_, "all") | (false, "") => 0,
        _ => return Err(Error::bad("排行时段无效")),
    };
    let at = now();
    let since = if days == 0 { 0 } else { at - days * DAY };
    let offset = (page - 1) * size;
    let source = crate::storage::daily::window(None, since, Some(at + 1));
    let sql=format!("WITH totals AS (
        SELECT user_id,sum(input_tokens) input_tokens,sum(output_tokens) output_tokens,
        sum(cache_rows) cache_rows,sum(cache) cache_tokens,sum(requests) requests FROM {source}
        WHERE first_at>=0 GROUP BY user_id
        ), v AS (
        SELECT u.id uid,coalesce(nullif(u.display_name,''),substr(u.email,1,instr(u.email,'@')-1)) nickname,
        coalesce(l.input_tokens,0) input_tokens,coalesce(l.output_tokens,0) output_tokens,
        coalesce(l.cache_rows,0) cache_rows,coalesce(l.cache_tokens,0) cache_tokens,
        coalesce(l.requests,0) requests FROM users u LEFT JOIN totals l ON l.user_id=u.id
        WHERE u.status='active'), scores AS (
            SELECT *,input_tokens+output_tokens total_tokens FROM v
        ), by_rank AS (
            SELECT *,rank() OVER(ORDER BY {metric} DESC) rank,
            row_number() OVER(ORDER BY {metric} DESC,uid) position,
            count(*) OVER() n,sum(total_tokens) OVER() tokens FROM scores
        ) SELECT * FROM by_rank WHERE position BETWEEN ?1 AND ?2 OR uid=?3 OR position=1 ORDER BY position");
    let found = rows(c, &sql, params![offset + 1, offset + size, uid])?;
    let (n, total) = found
        .first()
        .map(|r| (int(&r["n"]), int(&r["tokens"])))
        .unwrap_or_default();
    let mut list = vec![];
    let mut me = Value::Null;
    for r in found {
        let pos = int(&r["position"]);
        let rank = if int(&r[metric]) > 0 {
            r["rank"].clone()
        } else {
            Value::Null
        };
        let mut entry = json!({"rank":rank,"position":pos,"input_tokens":r["input_tokens"],"output_tokens":r["output_tokens"],"requests":r["requests"],"total_tokens":r["total_tokens"]});
        if let Some(owner) = uid {
            let s = text(&r["nickname"]);
            let first = s.chars().next().unwrap_or('*');
            let end = if s.chars().count() > 2 {
                s.chars().last().unwrap().to_string()
            } else {
                String::new()
            };
            entry["name"] = json!(format!("{first}***{end}"));
            entry["cache_rows"] = r["cache_rows"].clone();
            entry["cache_tokens"] = r["cache_tokens"].clone();
            entry["is_me"] = json!(int(&r["uid"]) == owner);
            if entry["is_me"] == true {
                me = entry.clone();
            }
        }
        if pos > offset && pos <= offset + size {
            list.push(entry);
        }
    }
    if public {
        return Ok(json!({"rows":list,"total_users":n,"metric":metric,"page":page}));
    }
    let range = if days == 0 {
        "all".to_owned()
    } else {
        format!("{days}d")
    };
    Ok(
        json!({"rows":list,"me":me,"range":range,"as_of":at,"since":since,"page":page,"page_size":size,"total_users":n,"total_tokens":total}),
    )
}

pub(crate) fn metrics(c: &Connection, cx: &Call) -> Result<Value> {
    let at = now();
    let pace = format!(
        "SELECT count(*)/5.0 rpm,coalesce(sum(coalesce(json_extract({SNAP},'$.total_ctx'),input_tokens)+output_tokens),0)/5.0 tpm FROM usage_logs l WHERE created_at>?1-300 AND created_at<=?1"
    );
    if cx.query("light") == "true" {
        return one(c, &pace, [at]);
    }
    one(c, &format!(
        "SELECT * FROM ({pace}) p CROSS JOIN (SELECT coalesce(sum(wallet),0) wallet,coalesce(sum(plans),0) plans
         FROM usage_daily WHERE day>=?2) d CROSS JOIN (SELECT sum(rd) reads,sum(inputs) inputs FROM usage_totals) t"
    ), params![at, day_start(at)])
}
fn cache_summary<'a>(items: impl IntoIterator<Item = &'a Value>) -> Value {
    let mut result = json!({"input_tokens":0,"output_tokens":0,"requests":0,"cache_rows":0,"cache_read_rows":0,"cache_write_rows":0,"actual_cost":0.0,"cost":0.0,
        "cache_tokens":null,"cache_read_tokens":null,"cache_write_tokens":null});
    for item in items {
        for (k, v) in result.as_object_mut().unwrap() {
            if item[k].is_null() {
                continue;
            }
            *v = if k.ends_with("cost") {
                json!(num(v) + num(&item[k]))
            } else {
                json!(int(v).saturating_add(int(&item[k])))
            };
        }
    }
    let total = int(&result["input_tokens"]).saturating_add(int(&result["cache_tokens"]));
    result["total_input_tokens"] = json!(total);
    result["tokens"] = json!(total.saturating_add(int(&result["output_tokens"])));
    result["cache_rate"] = if total > 0 && !result["cache_tokens"].is_null() {
        json!(num(&result["cache_tokens"]) * 100. / total as f64)
    } else {
        Value::Null
    };
    result
}
pub(crate) fn cache(c: &Connection, cx: &Call, uid: Option<i64>) -> Result<Value> {
    let trend = cx.path.ends_with("/trend");
    let at = if trend {
        cx.n("as_of", now()).clamp(1, now())
    } else {
        now()
    };
    let span = match cx.query("range") {
        "" if uid.is_some() => "all",
        "" => "week",
        s => s,
    };
    let since = match span {
        "all" => 0,
        "week" => at - 7 * DAY,
        "month" => at - 30 * DAY,
        "day" => day_start(at),
        _ => return Err(Error::bad("时间范围无效")),
    };
    let source = crate::storage::daily::window(uid, since, Some(at));
    let mut w = String::from("1=1");
    let mut p = Vec::new();
    let model = cx.query("model");
    if !model.is_empty() && !cx.models.is_empty() {
        return Err(Error::bad("请只用一种模型筛选方式"));
    }
    if cx.models.len() > 64 || cx.models.iter().any(|s| s.is_empty() || s.len() > 1024) {
        return Err(Error::bad("模型选择超出范围"));
    }
    let bucket = "coalesce(nullif(l.model,''),'未记录模型')";
    if !model.is_empty() {
        w.push_str(&format!(" AND {bucket}=?"));
        p.push(json!(model));
    }
    if !cx.models.is_empty() {
        w.push_str(&format!(
            " AND {bucket} IN (SELECT value FROM json_each(?))"
        ));
        p.push(json!(cx.models));
    }
    let day = if trend {
        "date(day,'unixepoch','+8 hours')"
    } else {
        "NULL"
    };
    let sql=format!("SELECT {bucket} model,{day} date,sum(requests) requests,
        sum(input_tokens) input_tokens,sum(output_tokens) output_tokens,sum(cache) cache_tokens,sum(cache_rows) cache_rows,
        sum(rd) cache_read_tokens,sum(rd_rows) cache_read_rows,sum(wr) cache_write_tokens,sum(wr_rows) cache_write_rows,
        sum(actual_cost) actual_cost,sum(cost) cost FROM {source} l WHERE {w}
        GROUP BY {bucket},date ORDER BY coalesce(sum(cache),0) DESC,requests DESC,model");
    let items = rows(c, &sql, params_from_iter(p.iter().map(bind)))?;
    let mut response =
        json!({"summary":cache_summary(&items),"range":span,"since":since,"until":at,"as_of":at});
    if !trend {
        response["models"] = Value::Array(
            items
                .iter()
                .map(|v| {
                    let mut r = cache_summary([v]);
                    r["model"] = v["model"].clone();
                    r
                })
                .collect(),
        );
    } else {
        let start = if since > 0 {
            Some(date(since))
        } else {
            items.iter().map(|v| text(&v["date"]).to_owned()).min()
        };
        let mut dates = vec![];
        if let Some(start) = start {
            let mut t = day_start(at);
            while t >= day_start(0) {
                let label = date(t);
                if label < start {
                    break;
                }
                dates.push(label);
                t -= DAY;
            }
            dates.reverse();
        }
        let daily = |name: Option<&str>| {
            let mut map = HashMap::<&str, Vec<&Value>>::new();
            for v in &items {
                if name.is_none_or(|s| v["model"] == s) {
                    map.entry(text(&v["date"])).or_default().push(v);
                }
            }
            Value::Array(
                dates
                    .iter()
                    .map(|d| {
                        let mut v =
                            cache_summary(map.get(d.as_str()).into_iter().flatten().copied());
                        v["date"] = json!(d);
                        v
                    })
                    .collect(),
            )
        };
        response["series"] = daily(None);
        response["timezone"] = json!("Asia/Shanghai");
        response["model"] = json!(cx.q.get("model"));
        if !cx.models.is_empty() {
            response["models"] = json!(cx.models);
            response["model_series"]=Value::Array(cx.models.iter().map(|m|json!({"model":m,
                "summary":cache_summary(items.iter().filter(|r|r["model"]==*m)),"series":daily(Some(m))})).collect());
        }
    }
    Ok(response)
}

pub(crate) fn csv_field(value: &Value) -> String {
    if value.is_null() {
        return String::new();
    }
    if !value.is_string() {
        return value.to_string();
    }
    let raw = text(value);
    let guard = if raw.trim_start().starts_with(['=', '+', '-', '@'])
        || raw.starts_with(['\t', '\r', '\n'])
    {
        "'"
    } else {
        ""
    };
    format!("\"{guard}{}\"", raw.replace('"', "\"\""))
}
pub fn export(c: &Connection, cx: &Call, uid: Option<i64>) -> Result<Response> {
    let admin = uid.is_none();
    let mut fields = vec![
        "id",
        "time",
        "channel",
        "model",
        "input_tokens",
        "output_tokens",
        "cache_tokens",
        "cost",
        "actual_cost",
        "billing_mode",
        "token_source",
        "stream",
        "duration_ms",
        "first_token_ms",
        "end_reason",
        "tier",
        "request_id",
        "cache_read_tokens",
        "cache_write_tokens",
        "client_ip",
        "project_id",
        "api_key_id",
        "policy",
        "price_source",
        "ledger_id",
        "ledger_amount",
        "before_subsidy_cost",
        "cache_switch_subsidy",
        "cache_switch_tokens",
        "cache_write_5m_tokens",
        "cache_write_1h_tokens",
        "cache_write_5m_price",
        "cache_write_1h_price",
        "cache_write_ttl_source",
    ];
    if admin {
        fields.splice(2..2, ["email", "key"]);
        fields.extend([
            "organization_id",
            "member_id",
            "service_id",
            "user_id",
            "display_name",
            "upstream_account_id",
            "group_id",
            "group_name",
            "endpoint",
            "resolution",
            "units",
            "reasoning_effort",
            "effort_multiplier",
            "time_window",
            "time_multiplier",
            "context_min",
            "context_max",
            "team_id",
            "holder_id",
            "seat_id",
            "upstream_request_id",
        ]);
    } else {
        fields.extend(["team_id", "member_id", "holder_id", "seat_id", "endpoint"]);
    }
    fields.extend([
        "upstream_endpoint",
        "user_agent",
        "http_status",
        "failure_reason",
    ]);
    if admin {
        fields.push("injected_account_id");
    }
    // 只追加快照原值，既有列位置不变。旧账单未记录的分档和单价留空。
    fields.extend([
        "upstream_http_status",
        "cache_read_price",
        "cache_write_price",
        "cache_write_30m_tokens",
        "cache_write_12h_tokens",
        "cache_write_30m_price",
        "cache_write_12h_price",
        "cache_write_unclassified_tokens",
        "cache_write_ttl_valid",
    ]);
    let mut data = fields.join(",");
    data.push_str("\r\n");
    let logs = usage(c, cx, uid)?;
    let stamp = time::macros::format_description!("[year]-[month]-[day] [hour]:[minute]:[second]");
    for log in logs.as_array().unwrap() {
        let snap = &log["pricing_snapshot"];
        for (i, k) in fields.iter().enumerate() {
            if i > 0 {
                data.push(',');
            }
            let v = match *k {
                "time" => log["created_at"]
                    .as_i64()
                    .and_then(calendar::local)
                    .and_then(|at| at.format(stamp).ok())
                    .unwrap_or_default(),
                "cache_tokens" => snap["total_ctx"]
                    .as_i64()
                    .zip(log["input_tokens"].as_i64())
                    .map(|(ctx, input)| ctx.saturating_sub(input).max(0).to_string())
                    .unwrap_or_default(),
                // Match usage_samples and the log detail. A zero written by
                // legacy metering did not distinguish unknown from measured.
                "cache_write_tokens"
                    if num(&snap["cache_usage_version"]) <= 0.
                        && snap["cache_write_tokens"].as_f64() == Some(0.) =>
                {
                    String::new()
                }
                "key" => csv_field(&log["key_name"]),
                // 独立列为空的历史记录仍按快照中的请求号查询和导出。
                "request_id" if text(&log["request_id"]).is_empty() => {
                    csv_field(&snap["request_id"])
                }
                "first_token_ms" => csv_field(&snap["frt_ms"]),
                "price_source" => csv_field(&snap["source"]),
                "injected_account_id" => {
                    // A signed ID is numeric. Keep the CSV formula guard for all other text.
                    let value = &log["injected_account_id"];
                    let raw = text(value);
                    if raw.parse::<i64>().is_ok_and(|id| id.to_string() == raw) {
                        raw.to_owned()
                    } else {
                        csv_field(value)
                    }
                }
                key => csv_field(log.get(key).unwrap_or(&snap[key])),
            };
            data.push_str(&v);
        }
        data.push_str("\r\n");
    }
    let prefix = if admin { "site-usage" } else { "usage" };
    Ok((
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8".to_owned()),
            (header::CACHE_CONTROL, "no-store".to_owned()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{prefix}-{}.csv\"", date(now())),
            ),
        ],
        data,
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ledger_backfill_keeps_fractional_days_residuals_and_refuses_incomplete_triggers()
    -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("schema.sql"))?;
        c.execute_batch(
            "CREATE INDEX ix_ledger_window ON credit_ledger(created_at,reason,amount);
             INSERT INTO credit_ledger(user_id,amount,reason,idem_key,created_at) VALUES
             (1,1e12,'admin','a',0),(1,0.00001,'admin','b',57599.9),
             (1,1,'grant','c',-28800.1),(1,2,'grant','d',-28800),
             (1,7,'grant','undated',NULL);",
        )?;
        crate::db::write(&c, crate::storage::ledger::install)?;
        crate::db::write(&c, crate::storage::ledger::install)?;
        c.execute_batch(
            "INSERT INTO credit_ledger(user_id,amount,reason,idem_key,created_at)
             VALUES(1,-1e12,'admin','cancel',57600);",
        )?;
        let totals = ledger_window(&c, -28800)?;
        let admin = totals.iter().find(|r| r["reason"] == "admin").unwrap();
        assert_eq!(admin["count"], 3);
        assert_eq!(admin["amount"], 0.00001);
        assert_eq!(
            totals.iter().find(|r| r["reason"] == "grant").unwrap()["amount"],
            2.0
        );
        assert_eq!(ledger_window(&c, 57600)?[0]["count"], 1);
        assert_eq!(ledger_window(&c, 57599)?[0]["count"], 2);
        c.execute_batch("DROP TRIGGER ledger_revision_wallet_holds_update")?;
        assert!(crate::db::write(&c, crate::storage::ledger::install).is_err());
        Ok(())
    }

    fn database() -> Result<Connection> {
        let c = Connection::open_in_memory()?;
        crate::storage::schema::create_sqlite_core(&c)?;
        write(&c, crate::storage::schema::install_reports)?;
        Ok(c)
    }

    fn request(path: &str, query: &[(&str, &str)]) -> Call {
        Call {
            method: "GET".into(),
            path: path.into(),
            q: query.iter().map(|&(k, v)| (k.into(), v.into())).collect(),
            headers: Default::default(),
            ip: [127, 0, 0, 1].into(),
            body: Value::Null,
            models: vec![],
            session_uid: None,
            audio: None,
            image_edit: None,
            upstream_ws: None,
        }
    }

    #[test]
    fn tail_pages_preserve_nulls_ties_sparse_ids_and_original_offsets() -> Result<()> {
        let c = database()?;
        c.execute_batch(
            r#"INSERT INTO usage_logs(id,user_id,model,created_at,pricing_snapshot) VALUES
              (2,1,'a',NULL,NULL),(9,1,'b',10,'{"end_reason":"error"}'),
              (11,2,'a',12,'{"end_reason":"error"}'),(30,1,'a',10,NULL),(34,1,'b',15,NULL);
            INSERT INTO credit_ledger(id,user_id,reason,amount,idem_key,created_at) VALUES
              (2,1,'checkin',1,'a',NULL),(30,2,'checkin',2,'b',10);"#,
        )?;
        let path = "/api/admin/usage";
        for (mode, ids) in [
            (
                "",
                vec![json!(34), json!(30), json!(11), json!(9), json!(2)],
            ),
            (
                "true",
                vec![
                    json!(34),
                    json!(11),
                    json!("checkin:30"),
                    json!(30),
                    json!(9),
                    json!("checkin:2"),
                    json!(2),
                ],
            ),
        ] {
            for start in 0..=ids.len() {
                let page = usage(
                    &c,
                    &request(
                        path,
                        &[
                            ("include_checkins", mode),
                            ("offset", &start.to_string()),
                            ("limit", "3"),
                        ],
                    ),
                    None,
                )?;
                assert_eq!(page["offset"], start);
                assert_eq!(page["limit"], 3);
                assert_eq!(page["total"], ids.len());
                let actual: Vec<_> = page["logs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|log| log["id"].clone())
                    .collect();
                assert_eq!(actual, ids[start..ids.len().min(start + 3)]);
            }
        }
        let filtered = usage(
            &c,
            &request(path, &[("user_id", "1"), ("end_reason", "failed")]),
            None,
        )?;
        assert_eq!(filtered["total"], 1);
        assert_eq!(filtered["logs"][0]["id"], 9);
        assert_eq!(filtered["totals"]["end_reasons"], json!({"error":1}));
        Ok(())
    }

    #[test]
    fn admin_usage_checkins_page_real_rewards_without_inflating_calls() -> Result<()> {
        let c = database()?;
        c.execute_batch(
            r#"INSERT INTO users(id,email,display_name,password_hash,aff_code) VALUES
                (1,'a@example.org','Alice','x','a'),(2,'b@example.org','Bob','x','b');
            INSERT INTO usage_logs(id,user_id,model,created_at,input_tokens,actual_cost,pricing_snapshot)
            VALUES(1,1,'demo',102,20,0.25,'{"ledger_key":"call"}'),
                  (2,1,'demo',100,10,0.5,NULL);
            INSERT INTO credit_ledger(id,user_id,reason,amount,idem_key,created_at)
            VALUES(1,2,'checkin',0.37,'reward-b',102),
                  (2,1,'checkin',0.8,'reward-a',101),
                  (3,1,'usage',-0.25,'call',102),
                  (4,1,'admin',10,'grant',103);"#,
        )?;
        let path = "/api/admin/usage";
        let legacy = usage(&c, &request(path, &[]), None)?;
        assert_eq!(legacy["total"], 2);
        assert!(legacy.get("checkin_count").is_none());
        let mut call = request(path, &[("include_checkins", "true"), ("limit", "2")]);
        let mixed = usage(&c, &call, None)?;
        assert_eq!(mixed["total"], 4);
        assert_eq!(mixed["checkin_count"], 2);
        assert_eq!(mixed["totals"], legacy["totals"]);
        assert_eq!(
            mixed["logs"][0],
            json!({
                "id":"checkin:1","record_type":"checkin","created_at":102,"user_id":2,
                "email":"b@example.org","display_name":"Bob","ledger_id":1,"ledger_amount":0.37
            })
        );
        assert_eq!(mixed["logs"][1], legacy["logs"][1]);
        assert_eq!(mixed["logs"][1]["ledger_amount"], -0.25);
        call.q.insert("offset".into(), "2".into());
        let second = usage(&c, &call, None)?;
        assert_eq!(second["logs"][0]["id"], "checkin:2");
        assert_eq!(second["logs"][1], legacy["logs"][0]);

        let reward_only = usage(
            &c,
            &request(
                path,
                &[
                    ("include_checkins", "only"),
                    ("since", "101"),
                    ("until", "102"),
                ],
            ),
            None,
        )?;
        assert_eq!(reward_only["total"], 1);
        assert_eq!(reward_only["logs"][0]["id"], "checkin:2");
        assert_eq!(reward_only["totals"]["requests"], 0);
        assert_eq!(reward_only["totals"]["tokens"], 0);
        for filter in [
            ("user_id", "2"),
            ("email", "B@example.org"),
            ("keyword", "boB"),
        ] {
            let data = usage(
                &c,
                &request(path, &[("include_checkins", "true"), filter]),
                None,
            )?;
            assert_eq!(data["total"], 1);
            assert_eq!(data["logs"][0]["id"], "checkin:1");
            assert_eq!(data["totals"]["requests"], 0);
        }
        for filter in [("model", "demo"), ("min_cost", "0"), ("end_reason", "done")] {
            let data = usage(
                &c,
                &request(path, &[("include_checkins", "true"), filter]),
                None,
            )?;
            assert_eq!(data["total"], 2);
            assert_eq!(data["checkin_count"], 0);
        }
        let flag = ("include_checkins", "true");
        let analysis = usage(&c, &request(path, &[flag, ("analysis", "model")]), None)?;
        assert_eq!(analysis["total"], 2);
        assert_eq!(analysis["by_model"][0]["requests"], 2);
        let export = usage(&c, &request("/api/admin/usage/export.csv", &[flag]), None)?;
        assert_eq!(export.as_array().unwrap().len(), 2);
        let personal = usage(
            &c,
            &request("/api/usage", &[flag, ("range", "all")]),
            Some(1),
        )?;
        assert_eq!(personal["total"], 2);
        assert!(personal.get("checkin_count").is_none());
        Ok(())
    }

    #[tokio::test]
    async fn legacy_cache_write_zero_is_unknown_in_both_csv_exports() -> Result<()> {
        let c = database()?;
        c.execute_batch(
            r#"INSERT INTO usage_logs(user_id,created_at,input_tokens,pricing_snapshot)
            VALUES(1,100,NULL,'{"total_ctx":30,"cache_write_tokens":0}'),
                  (1,101,10,'{"total_ctx":14,"cache_write_tokens":4}'),
                  (1,102,10,'{"total_ctx":10,"cache_usage_version":4,"cache_write_tokens":0}'),
                  (1,103,10,NULL)"#,
        )?;
        for (path, owner) in [("/api/usage", Some(1)), ("/api/admin/usage", None)] {
            let args = [("range", "all")];
            let list = usage(&c, &request(path, &args), owner)?;
            assert_eq!(list["totals"]["cache_rows"], 2);
            assert_eq!(list["totals"]["cache_tokens"], 4);
            let summary = cache(&c, &request(&format!("{path}/cache"), &args), owner)?;
            assert_eq!(summary["summary"]["cache_rows"], 2);
            assert_eq!(summary["summary"]["cache_write_rows"], 2);
            assert_eq!(summary["summary"]["cache_write_tokens"], 4);
            let response = export(&c, &request(&format!("{path}/export.csv"), &args), owner)?;
            let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
            let mut lines = std::str::from_utf8(&bytes).unwrap().lines();
            let header = lines.next().unwrap();
            for key in ["cache_write_tokens", "cache_tokens"] {
                let column = header.split(',').position(|k| k == key).unwrap();
                let values = lines
                    .clone()
                    .map(|l| l.split(',').nth(column).unwrap())
                    .collect::<Vec<_>>();
                assert_eq!(values, ["", "0", "4", ""]);
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn final_failed_account_is_not_a_switch_source() -> Result<()> {
        let c = database()?;
        let snapshot = json!({"end_reason":"error","attempts":[
            {"id":"1","injected":false,"status":429},
            {"id":"2","injected":true,"status":401},
            {"id":"3","injected":false,"status":503},
            {"id":"4","injected":false,"status":502,"result":"error"}
        ]});
        c.execute(
            "INSERT INTO usage_logs(user_id,upstream_account_id,pricing_snapshot) VALUES(1,4,?)",
            [snapshot.to_string()],
        )?;
        for (id, count) in [("1", 1), ("2", 0), ("3", 1), ("4", 0)] {
            let args = [("switched_from", id)];
            let list = usage(&c, &request("/api/admin/usage", &args), None)?;
            assert_eq!(list["total"], count);
            let csv = export(&c, &request("/api/admin/usage/export.csv", &args), None)?;
            let bytes = to_bytes(csv.into_body(), usize::MAX).await.unwrap();
            assert_eq!(
                std::str::from_utf8(&bytes).unwrap().lines().count(),
                count + 1
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn usage_csv_preserves_split_cache_prices_and_unrecorded_values() -> Result<()> {
        let c = database()?;
        let price =
            json!({"billing_mode":"token","cache_read_price":0.125,"cache_write_price":0.25});
        let usage = pricing::Usage {
            write: 50,
            ttls: Some((20, 25)),
            ..Default::default()
        };
        let (_, _, split) = pricing::cost(&price, usage, 1.)?;
        let (_, _, invalid) = pricing::cost(&price, pricing::Usage { write: 40, ..usage }, 1.)?;
        for snapshot in [json!({"cache_write_tokens":12}), invalid, split] {
            c.execute(
                "INSERT INTO usage_logs(user_id,created_at,pricing_snapshot) VALUES(1,100,?)",
                [snapshot.to_string()],
            )?;
        }
        for (path, owner) in [
            ("/api/usage/export.csv", Some(1)),
            ("/api/admin/usage/export.csv", None),
        ] {
            let response = export(&c, &request(path, &[("range", "all")]), owner)?;
            let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
            let mut lines = std::str::from_utf8(&bytes).unwrap().lines();
            let header = lines.next().unwrap();
            assert!(header.ends_with(
                ",upstream_http_status,cache_read_price,cache_write_price,cache_write_30m_tokens,cache_write_12h_tokens,cache_write_30m_price,cache_write_12h_price,cache_write_unclassified_tokens,cache_write_ttl_valid"
            ));
            assert_eq!(header.contains("injected_account_id"), owner.is_none());
            assert!(
                lines
                    .next()
                    .unwrap()
                    .ends_with(",0.125,0.25,20,25,0.25,0.5,5,true")
            );
            assert!(lines.next().unwrap().ends_with(",0.125,0.25,,,,,,false"));
            assert!(lines.next().unwrap().ends_with(",,,,,,,,"));
            assert!(lines.next().is_none());
        }
        Ok(())
    }

    #[tokio::test]
    async fn usage_csv_keeps_missing_and_out_of_range_times_blank() -> Result<()> {
        let c = database()?;
        c.execute_batch(
            "INSERT INTO usage_logs(user_id,created_at) VALUES
             (1,NULL),(1,1700000000000),(1,253402300799),(1,0);",
        )?;
        for (path, owner) in [
            ("/api/usage/export.csv", Some(1)),
            ("/api/admin/usage/export.csv", None),
        ] {
            let call = request(path, &[("range", "all")]);
            let response = export(&c, &call, owner)?;
            let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
            let lines = std::str::from_utf8(&bytes).unwrap();
            let times = lines
                .lines()
                .skip(1)
                .map(|s| s.split(',').nth(1).unwrap())
                .collect::<Vec<_>>();
            assert_eq!(times, ["1970-01-01 08:00:00", "", "", ""]);
        }
        Ok(())
    }

    #[test]
    fn cache_trend_keeps_unrecorded_models_and_the_first_local_day() -> Result<()> {
        let c = database()?;
        c.execute_batch(
            "INSERT INTO usage_logs(user_id,model,created_at)
             VALUES(1,NULL,57599),(1,'',57600),(1,'other',57600),(2,NULL,57599);",
        )?;
        let mut call = request(
            "/api/usage/cache/trend",
            &[
                ("range", "all"),
                ("as_of", "57601"),
                ("model", "未记录模型"),
            ],
        );
        let trend = cache(&c, &call, Some(1))?;
        assert_eq!(trend["summary"]["requests"], 2);
        for (i, day) in ["1970-01-01", "1970-01-02"].into_iter().enumerate() {
            assert_eq!(trend["series"][i]["date"], day);
            assert_eq!(trend["series"][i]["requests"], 1);
        }
        call.q.remove("model");
        call.models = vec!["未记录模型".into(), "other".into()];
        let comparison = cache(&c, &call, Some(1))?;
        assert_eq!(comparison["model_series"][0]["series"], trend["series"]);
        assert_eq!(comparison["model_series"][1]["summary"]["requests"], 1);
        Ok(())
    }

    #[test]
    fn admin_model_breakdown_counts_the_whole_filtered_scope_and_preserves_drilldown() -> Result<()>
    {
        let c = database()?;
        c.execute_batch(
            r#"INSERT INTO usage_logs(user_id,model,input_tokens,actual_cost,created_at,pricing_snapshot)
            VALUES(1,'a*',1,0.5,57599,'{"total_ctx":18,"frt_ms":24}'),
                  (1,'a*',0,0,57600,'{"end_reason":"rejected"}'),
                  (1,'abc',10,1,57601,NULL),(1,'abc',6,1,57602,NULL),
                  (1,NULL,0,0,57601,NULL),(1,'',0,0,57601,NULL),
                  (2,'abc',50,1,57600,NULL),(1,'after',30,1,57603,NULL)"#,
        )?;
        let mut call = request(
            "/api/admin/usage",
            &[
                ("analysis", "model"),
                ("user_id", "1"),
                ("since", "57599"),
                ("until", "57603"),
                ("limit", "1"),
            ],
        );
        let view = usage(&c, &call, None)?;
        assert_eq!(view["total"], 6);
        assert_eq!(view["logs"].as_array().unwrap().len(), 1);
        let first = &view["by_model"][0];
        assert_eq!(first["model_count"], 3);
        assert_eq!(first["model"], "a*");
        assert_eq!(first["requests"], 2);
        assert_eq!(first["failed"], 1);
        assert_eq!(first["tokens"], 18);
        assert_eq!(first["actual_cost"], 0.5);
        assert_eq!(first["frt_ms"], 24.);
        assert!(first["avg_ms"].is_null());
        call.q.insert("offset".into(), "1".into());
        assert_eq!(usage(&c, &call, None)?["by_model"][0]["model"], "abc");
        call.q.remove("offset");
        call.q.insert("model_match".into(), "missing".into());
        let missing = usage(&c, &call, None)?;
        assert_eq!(missing["total"], 2);
        assert_eq!(missing["by_model"][0]["requests"], 2);
        call.q.insert("model".into(), "a*".into());
        call.q.insert("model_match".into(), "exact".into());
        assert_eq!(usage(&c, &call, None)?["total"], 2);
        call.q.insert("end_reason".into(), "failed".into());
        call.q.insert("max_cost".into(), "0".into());
        let errors = usage(&c, &call, None)?;
        assert_eq!(errors["total"], 1);
        assert_eq!(errors["by_model"][0]["failed"], 1);
        call.q.insert("analysis_sort".into(), "invalid".into());
        assert!(usage(&c, &call, None).is_err());
        call.q.remove("analysis");
        assert!(usage(&c, &call, None)?.get("by_model").is_none());
        Ok(())
    }

    #[test]
    fn personal_models_follow_custom_window_across_midnight_before_model_filter() -> Result<()> {
        let c = database()?;
        c.execute_batch(
            "INSERT INTO usage_logs(user_id,model,created_at) VALUES
             (1,'before',57598),(1,'left',57599),(1,'inside',57600),(1,'right',57601),
             (2,'other',57599);",
        )?;
        let call = request(
            "/api/usage",
            &[
                ("range", "all"),
                ("since", "57599"),
                ("until", "57601"),
                ("model", "left"),
            ],
        );
        let view = usage(&c, &call, Some(1))?;
        assert_eq!(view["total"], 1);
        assert_eq!(view["recent"][0]["model"], "left");
        assert_eq!(view["summary"]["requests"], 2);
        let mut models = view["summary"]["by_model"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| text(&row["model"]))
            .collect::<Vec<_>>();
        models.sort_unstable();
        assert_eq!(models, ["inside", "left"]);
        Ok(())
    }

    #[test]
    fn dashboard_counts_only_present_outcomes_and_keeps_legacy_groups() -> Result<()> {
        let c = database()?;
        let day = today();
        let odd = "custom ' ?1,😄";
        c.execute(
            "INSERT INTO usage_logs(user_id,created_at,pricing_snapshot)
             VALUES(1,?1,?2),(1,?3,'invalid'),(1,?3,NULL),(2,?3,'{}')",
            params![day - 10 * DAY, json!({"end_reason":odd}).to_string(), day],
        )?;
        let report = stats(&c, 7)?;
        assert_eq!(report["windows"]["month"]["usage"]["end_reasons"][odd], 1);
        for key in ["today", "week"] {
            assert_eq!(
                report["windows"][key]["usage"]["end_reasons"],
                json!({"done":3})
            );
        }
        c.execute(
            "INSERT INTO usage_logs(user_id,created_at,pricing_snapshot) VALUES(2,?,?)",
            params![day, r#"{"end_reason":42}"#],
        )?;
        assert_eq!(dashboard_reasons(&c, day)?.0, REASONS);
        assert_eq!(
            stats(&c, 7)?["windows"]["week"]["usage"]["end_reasons"]["42"],
            1
        );
        Ok(())
    }

    #[test]
    fn dashboard_counts_cache_once_across_partial_and_full_days() -> Result<()> {
        let c = database()?;
        let at = today() - DAY + 300;
        c.execute(
            r#"INSERT INTO usage_logs(user_id,model,channel,created_at,input_tokens,output_tokens,pricing_snapshot)
            VALUES(1,'a','b',?1,100,10,'{"total_ctx":1000,"cache_read_tokens":900}'),
                  (1,'a','b',?2,20,2,'{"total_ctx":100,"cache_write_tokens":80}'),
                  (1,'a','b',?2,8,1,NULL)"#,
            params![at, at + DAY],
        )?;
        let dash = stats(&c, 7)?;
        assert_eq!(dash["total_usage"]["tokens"], 1121);
        assert_eq!(dash["series"][5]["tokens"], 1010);
        assert_eq!(dash["series"][6]["tokens"], 111);
        assert_eq!(series(&c, Some(1), 7, today())?[5]["tokens"], 1010);
        let (reasons, args) = dashboard_reasons(&c, at)?;
        let (headline, at_start) = dashboard_week(&c, at, &reasons, &args)?;
        let (_, after_start) = dashboard_week(&c, at + 1, &reasons, &args)?;
        assert_eq!(headline, aggregate(&c, "usage_samples", &[])?);
        let (empty, rankings) = dashboard_week(&c, at + 2 * DAY, &reasons, &args)?;
        assert_eq!(empty, aggregate(&c, "usage_samples WHERE 0=1", &[])?);
        assert!(rankings.iter().all(Vec::is_empty));
        for (i, (group, key)) in [
            ("top_users", "user_id"),
            ("by_channel", "channel"),
            ("by_model", "model"),
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(dash[group][0]["tokens"], 1121);
            assert_eq!(at_start[i][0]["tokens"], 1121);
            assert_eq!(after_start[i][0]["tokens"], 111);
            assert_eq!(at_start[i][0][key], dash[group][0]["key"]);
            assert_eq!(at_start[i][0].get("email").is_some(), key == "user_id");
        }
        assert_eq!(dash["top_users"][0]["key"], 1);
        assert_eq!(dash["by_channel"][0]["key"], "b");
        assert_eq!(dash["by_model"][0]["key"], "a");
        let personal = usage(
            &c,
            &request("/api/usage", &[("since", &at.to_string())]),
            Some(1),
        )?;
        assert_eq!(personal["totals"]["tokens"], 1121);
        assert_eq!(personal["summary"]["by_model"][0]["tokens"], 141);
        Ok(())
    }

    #[test]
    fn dashboard_preserves_caller_ids_and_counts_manual_credits_before_debits() -> Result<()> {
        let c = database()?;
        let at = now();
        let uid = 1_i64 << 53;
        c.execute(
            "INSERT INTO usage_logs(user_id,actual_cost,created_at) VALUES(?1,2,?3),(?2,1,?3)",
            params![uid, uid + 1, at],
        )?;
        c.execute(
            "INSERT INTO credit_ledger(user_id,reason,amount,idem_key,created_at) VALUES
             (1,'admin',10,'credit',?1),(2,'admin',-12,'debit',?1),(1,'checkin',1,'reward',?1)",
            [at],
        )?;
        let dashboard = stats(&c, 1)?;
        let month = &dashboard["windows"]["month"];
        assert_eq!(month["giveaway"], 11.);
        assert_eq!(
            month["ledger"]["admin"],
            json!({"reason":"admin","amount":-2.0,"count":2})
        );
        assert_eq!(
            dashboard["latest_call_detail"]["user_id_str"],
            (uid + 1).to_string()
        );
        for (index, id) in [uid, uid + 1].into_iter().enumerate() {
            let row = &dashboard["top_users"][index];
            assert_eq!(row["user_id"], id);
            assert_eq!(row["user_id_str"], id.to_string());
        }
        Ok(())
    }
}
