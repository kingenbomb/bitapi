//! Derived daily counters for reports only. The ledger, quotas and individual
//! log entries keep using the source tables. Both editions share the projection.
use super::Connection;
use crate::Result;
use crate::calendar::{self, DAY};

const KEYS: &str = "user_id,day,api_key_id,model,channel,upstream_account_id,reason";
const SUMS: &str = "requests,input_tokens,output_tokens,raw_tokens,tokens,reported,cache,cache_rows,rd,rd_rows,wr,wr_rows,inputs,cost,actual_cost,account_cost,costed,pool_tokens,duration_ms,duration_samples,frt,frt_samples,long,wallet,plans";

pub(crate) fn install(c: &Connection) -> Result<()> {
    if c.query_row(
        if c.is_postgres() {
            "SELECT count(*) FROM pg_tables WHERE schemaname='bitapi' AND tablename='usage_daily'"
        } else {
            "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name='usage_daily'"
        },
        [],
        |row| row.get::<i64>(0),
    )? != 0
    {
        c.prepare("SELECT requests,last_at FROM usage_totals")?;
        return Ok(());
    }
    let sums = SUMS
        .split(',')
        .map(|s| format!("sum({s}) {s}"))
        .collect::<Vec<_>>()
        .join(",");
    // SQL SUM ignores unknown values, including when the first sample is missing.
    let updates = SUMS
        .split(',')
        .map(|s| format!("{s}=coalesce({s}+excluded.{s},{s},excluded.{s})"))
        .collect::<Vec<_>>()
        .join(",");
    let grouped = format!(
        "SELECT {KEYS},{sums},min(first_at) first_at,max(last_at) last_at FROM usage_samples"
    );
    // All-time pages should scale with the number of callers, independently
    // of how many days, keys or upstream accounts their calls span.
    let totals = format!(
        "SELECT user_id,reason,{sums},min(first_at) first_at,max(last_at) last_at FROM usage_daily"
    );
    let upsert = |table: &str, keys: &str| {
        format!(
            "INSERT INTO {table} SELECT {keys},{SUMS},first_at,last_at FROM usage_samples
        WHERE id=NEW.id ON CONFLICT DO UPDATE SET {updates},
            first_at=coalesce(min(first_at,excluded.first_at),first_at,excluded.first_at),
            last_at=coalesce(max(last_at,excluded.last_at),last_at,excluded.last_at);"
        )
    };
    let insert = upsert("usage_daily", KEYS) + &upsert("usage_totals", "user_id,reason");
    // Normal metering is append-only. A repair or redaction must also remove
    // old extrema and distinct membership, including when the owner changes.
    let rebuild = format!(
        "DELETE FROM usage_daily WHERE user_id=OLD.user_id;
        INSERT INTO usage_daily {grouped} WHERE user_id=OLD.user_id GROUP BY {KEYS};
        DELETE FROM usage_totals WHERE user_id=OLD.user_id;
        INSERT INTO usage_totals {totals} WHERE user_id=OLD.user_id GROUP BY user_id,reason;"
    );
    // Parse one JSON document per matching log. OFFSET 0 keeps PostgreSQL
    // from inlining the parse into every metric while retaining index scans.
    let (snapshot, projection) = if c.is_postgres() {
        (
            "parsed.snap",
            "CROSS JOIN LATERAL (SELECT CASE WHEN json_valid(pricing_snapshot) THEN pricing_snapshot::jsonb END snap OFFSET 0) parsed",
        )
    } else {
        (
            "CASE WHEN json_valid(pricing_snapshot) THEN pricing_snapshot END snap",
            "",
        )
    };
    // PostgreSQL can push filters down to the original index scan through
    // this view. Expose the remaining filter columns without storing a copy.
    let filters = if !c.is_postgres() {
        ""
    } else if cfg!(feature = "indexed-usage") {
        ",pricing_snapshot,billing_mode,stream,request_id"
    } else {
        ",pricing_snapshot,billing_mode,stream"
    };
    let samples = format!(
        include_str!("samples.sql"),
        snapshot = snapshot,
        projection = projection,
        filters = filters
    );
    if c.is_postgres() {
        // Only legacy databases without the projection need an atomic backfill.
        // The setting expires when the schema transaction ends.
        c.execute_batch("SET LOCAL statement_timeout=0")?;
        c.execute_batch(&crate::storage::dialect::statement(&samples))?;
        let upsert = |table: &str, keys: &str| {
            let changes = SUMS
                .split(',')
                .map(|s| format!("{s}=coalesce(t.{s}+excluded.{s},t.{s},excluded.{s})"))
                .collect::<Vec<_>>()
                .join(",");
            format!("INSERT INTO {table} AS t SELECT {keys},{SUMS},first_at,last_at FROM usage_samples
                WHERE id=NEW.id ON CONFLICT ({keys}) DO UPDATE SET {changes},
                first_at=least(t.first_at,excluded.first_at),last_at=greatest(t.last_at,excluded.last_at);")
        };
        let insert = upsert("usage_daily", KEYS) + &upsert("usage_totals", "user_id,reason");
        return c.execute_batch(&format!("
            CREATE TABLE usage_daily AS {grouped} GROUP BY {KEYS};
            CREATE UNIQUE INDEX ix_daily_group ON usage_daily({KEYS}) NULLS NOT DISTINCT;
            CREATE INDEX ix_daily_day ON usage_daily(day,user_id);
            CREATE INDEX ix_daily_key ON usage_daily(api_key_id,day);
            CREATE INDEX ix_daily_account ON usage_daily(upstream_account_id,day) WHERE upstream_account_id IS NOT NULL;
            CREATE TABLE usage_totals AS {totals} GROUP BY user_id,reason;
            CREATE UNIQUE INDEX ix_usage_totals ON usage_totals(user_id,reason) NULLS NOT DISTINCT;
            CREATE FUNCTION update_usage() RETURNS trigger LANGUAGE plpgsql SET search_path=pg_catalog,bitapi,pg_temp AS $$
            BEGIN
                IF TG_OP <> 'INSERT' THEN {rebuild} END IF;
                IF TG_OP='INSERT' OR (TG_OP='UPDATE' AND NEW.user_id IS DISTINCT FROM OLD.user_id) THEN {insert} END IF;
                RETURN NULL;
            END $$;
            CREATE TRIGGER usage_changed AFTER INSERT OR UPDATE OR DELETE ON usage_logs
            FOR EACH ROW EXECUTE FUNCTION update_usage();"));
    }
    c.execute_batch(&samples)?;
    c.execute_batch(&format!("
        CREATE TABLE usage_daily AS {grouped} GROUP BY {KEYS};
        CREATE UNIQUE INDEX ix_daily_group ON usage_daily(user_id,coalesce(day,''),coalesce(api_key_id,''),
            coalesce(model,0),coalesce(channel,0),coalesce(upstream_account_id,''),reason);
        CREATE INDEX ix_daily_day ON usage_daily(day,user_id);
        CREATE INDEX ix_daily_key ON usage_daily(api_key_id,day);
        CREATE INDEX ix_daily_account ON usage_daily(upstream_account_id,day) WHERE upstream_account_id IS NOT NULL;
        CREATE TABLE usage_totals AS {totals} GROUP BY user_id,reason;
        CREATE UNIQUE INDEX ix_usage_totals ON usage_totals(user_id,reason);
        CREATE TRIGGER usage_added AFTER INSERT ON usage_logs BEGIN {insert} END;
        CREATE TRIGGER usage_removed AFTER DELETE ON usage_logs BEGIN {rebuild} END;
        CREATE TRIGGER usage_changed AFTER UPDATE ON usage_logs BEGIN {rebuild} END;
        CREATE TRIGGER usage_moved AFTER UPDATE ON usage_logs WHEN NEW.user_id<>OLD.user_id BEGIN {insert} END;"))?;
    Ok(())
}

// Only interpolate parsed integers. A rolling window includes full local days
// and up to two non-overlapping boundary intervals from the original log.
pub(crate) fn window(uid: Option<i64>, since: i64, until: Option<i64>) -> String {
    projection(
        uid,
        since,
        until,
        &format!("{KEYS},{SUMS},first_at,last_at"),
    )
}
pub(crate) fn breakdown(uid: Option<i64>, since: i64, until: Option<i64>) -> String {
    projection(
        uid,
        since,
        until,
        "user_id,model,channel,requests,input_tokens,output_tokens,raw_tokens,tokens,cost,actual_cost,first_at",
    )
}
// Both branches must emit the same columns. Callers supply SQL field lists,
// never request parameters, so a compound query need not copy unused metrics.
pub(crate) fn projection(
    uid: Option<i64>,
    since: i64,
    until: Option<i64>,
    columns: &str,
) -> String {
    let owner = uid
        .map(|id| format!(" AND user_id={id}"))
        .unwrap_or_default();
    let offset = i128::from(calendar::OFFSET);
    let day = |t: i64| (t as i128 + offset).div_euclid(DAY as i128) * DAY as i128 - offset;
    let mut days = String::from("1=1");
    let mut edges = Vec::new();
    // A partial day can still use its counters when there is no excluded
    // sample. Seek the omitted interval in the same statement/snapshot as the
    // report. Keep the time columns bare so both range scans remain indexable.
    let has_calls = |a: i128, b: i128| {
        format!("EXISTS(SELECT 1 FROM usage_logs WHERE created_at>={a} AND created_at<{b}{owner})")
    };
    if since > 0 {
        let first = day(since);
        let next = first + DAY as i128;
        if first == since as i128 {
            days.push_str(&format!(" AND day>={first}"));
        } else {
            let end = until.map_or(next, |t| next.min(t as i128));
            // A window wholly inside one day needs just one raw interval.
            if end == next && first >= 0 && next <= i64::MAX as i128 {
                let before = has_calls(first, since as i128);
                days.push_str(&format!(
                    " AND day>=CASE WHEN {before} THEN {next} ELSE {first} END"
                ));
                edges.push(format!(
                    "first_at>={since} AND first_at<CASE WHEN {before} THEN {next} ELSE {since} END"
                ));
            } else {
                days.push_str(&format!(" AND day>={next}"));
                edges.push(format!("first_at>={since} AND first_at<{end}"));
            }
        }
    }
    if let Some(end) = until {
        let last = day(end);
        let next = last + DAY as i128;
        let partial = last < end as i128 && (since <= 0 || last >= since as i128);
        if partial && last >= 0 && next <= i64::MAX as i128 {
            let after = has_calls(end as i128, next);
            days.push_str(&format!(
                " AND day<CASE WHEN {after} THEN {last} ELSE {next} END"
            ));
            edges.push(format!(
                "first_at>={last} AND first_at<CASE WHEN {after} THEN {end} ELSE {last} END"
            ));
        } else {
            days.push_str(&format!(" AND day<{last}"));
            if partial {
                edges.push(format!("first_at>={last} AND first_at<{end}"));
            }
        }
    }
    let mut sql = format!("SELECT {columns} FROM usage_daily WHERE {days}{owner}");
    for range in edges {
        sql.push_str(&format!(
            " UNION ALL SELECT {columns} FROM usage_samples WHERE {range}{owner}"
        ));
    }
    format!("({sql})")
}
