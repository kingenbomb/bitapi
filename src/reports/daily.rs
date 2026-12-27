//! Derived daily counters for reports only. The ledger, quotas and individual
//! log entries keep using the source tables. Both editions share the projection.
use super::*;

const KEYS: &str = "user_id,day,api_key_id,model,channel,upstream_account_id,reason";
const SUMS: &str = "requests,input_tokens,output_tokens,raw_tokens,tokens,reported,cache,cache_rows,rd,rd_rows,wr,wr_rows,inputs,cost,actual_cost,account_cost,costed,pool_tokens,duration_ms,duration_samples,frt,frt_samples,long,wallet,plans";

pub(crate) fn install(c: &Connection) -> Result<()> {
    if scalar(
        c,
        if c.is_postgres() {
            "SELECT count(*) FROM pg_tables WHERE schemaname='bitapi' AND tablename='usage_daily'"
        } else {
            "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name='usage_daily'"
        },
        [],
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
    query_window(uid, since, until, false)
}
pub(super) fn breakdown(uid: Option<i64>, since: i64, until: Option<i64>) -> String {
    query_window(uid, since, until, true)
}
fn query_window(uid: Option<i64>, since: i64, until: Option<i64>, breakdown: bool) -> String {
    let owner = uid
        .map(|id| format!(" AND user_id={id}"))
        .unwrap_or_default();
    let day = |t: i64| (t as i128 + 28800).div_euclid(DAY as i128) * DAY as i128 - 28800;
    let mut days = String::from("1=1");
    let mut edges = Vec::new();
    if since > 0 {
        let first = day(since);
        let start = if first == since as i128 {
            first
        } else {
            first + DAY as i128
        };
        days.push_str(&format!(" AND day>={start}"));
        if start > since as i128 {
            let end = until.map_or(start, |t| start.min(t as i128));
            edges.push(format!("first_at>={since} AND first_at<{end}"));
        }
    }
    if let Some(end) = until {
        let last = day(end);
        days.push_str(&format!(" AND day<{last}"));
        if last < end as i128 && (since <= 0 || last >= since as i128) {
            edges.push(format!("first_at>={last} AND first_at<{end}"));
        }
    }
    // A channel/model/user breakdown uses only the original numeric columns.
    // In particular, boundary rows need no snapshot or cache calculations.
    let columns = if breakdown {
        "user_id,model,channel,requests,input_tokens,output_tokens,raw_tokens,cost,actual_cost,first_at"
    } else {
        "*"
    };
    let mut sql = format!("SELECT {columns} FROM usage_daily WHERE {days}{owner}");
    for range in edges {
        if breakdown {
            let range = range.replace("first_at", "created_at");
            sql.push_str(&format!(" UNION ALL SELECT user_id,model,channel,1,input_tokens,output_tokens,input_tokens+output_tokens,cost,actual_cost,created_at FROM usage_logs WHERE {range}{owner}"));
        } else {
            sql.push_str(&format!(" UNION ALL SELECT {KEYS},{SUMS},first_at,last_at FROM usage_samples WHERE {range}{owner}"));
        }
    }
    format!("({sql})")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rollups_match_the_log_during_upgrade_writes_repairs_and_rollback() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("../schema.sql"))?;
        c.execute_batch(r#"INSERT INTO usage_logs(user_id,model,input_tokens,output_tokens,duration_ms,actual_cost,created_at,pricing_snapshot)
          VALUES (1,'x',9,1,100,1,57599,'{"total_ctx":21,"frt_ms":20,"tier":"long","policy":"balance"}'),
                 (1,'x',8,2,0,0,57600,'{"total_ctx":8,"cache_read_tokens":0,"end_reason":"error"}'),
                 (1,'x',5,2,101,0.5,57601,'{"total_ctx":13,"cache_write_tokens":5,"policy":"subscription"}'),
                 (1,'x',10,1,300,1,57602,'{"frt_ms":40,"cache_write_tokens":0}'),
                 (1,'x',10,2,50,2,143999,'legacy'),
                 (1,'x',30,4,0,1,144000,NULL),
                 (2,NULL,1,2,0,1,144001,'{}'),
                 (3,NULL,7,5,0,0,NULL,NULL)"#)?;
        write(&c, install)?;
        write(&c, install)?;
        let compare = || -> Result<()> {
            assert_eq!(
                aggregate(&c, "usage_totals", &[])?,
                aggregate(&c, "usage_samples", &[])?
            );
            for (start, end) in [
                (0, None),
                (57600, Some(144000)),
                (57601, Some(57603)),
                (57599, Some(144002)),
                (57602, Some(57602)),
                (57602, Some(57599)),
                (57601, None),
                (0, Some(57601)),
                (0, Some(144000)),
            ] {
                for uid in [None, Some(1), Some(2), Some(99)] {
                    let daily = window(uid, start, end);
                    let raw = "usage_samples WHERE (?1 IS NULL OR user_id=?1) AND (?2<=0 OR first_at>=?2) AND (?3 IS NULL OR first_at<?3)";
                    assert_eq!(
                        aggregate(&c, &daily, &[])?,
                        aggregate(&c, raw, &[json!(uid), json!(start), json!(end)])?,
                        "window {start}..{end:?} for {uid:?}"
                    );
                }
            }
            let fields = "sum(requests),sum(reported),sum(rd),sum(rd_rows),sum(wr),sum(wr_rows),sum(wallet),sum(plans),sum(inputs),sum(cache),sum(cache_rows)";
            assert_eq!(
                one(&c, &format!("SELECT {fields} FROM usage_samples"), [])?,
                one(&c, &format!("SELECT {fields} FROM usage_daily"), [])?
            );
            Ok(())
        };
        compare()?;
        let append = r#"INSERT INTO usage_logs(user_id,model,input_tokens,output_tokens,duration_ms,created_at,pricing_snapshot)
            VALUES (1,'x',12,2,90,57609,'{"total_ctx":17,"frt_ms":10,"cache_read_tokens":3,"cache_usage_version":1,"cache_write_tokens":0}')"#;
        {
            let tx = c.unchecked_transaction()?;
            tx.execute(append, [])?;
            compare()?;
            tx.rollback()?;
        }
        compare()?;
        c.execute(append, [])?;
        c.execute(
            "INSERT INTO usage_logs(user_id,created_at) VALUES(3,144002)",
            [],
        )?;
        c.execute(
            "UPDATE usage_logs SET user_id=2,model=NULL,created_at=144002 WHERE id=1",
            [],
        )?;
        c.execute("UPDATE usage_logs SET duration_ms=200 WHERE id=3", [])?;
        c.execute("DELETE FROM usage_logs WHERE id=4", [])?;
        compare()
    }
}
