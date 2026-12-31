//! Reporting only. The ledger remains authoritative for balances and refunds.
mod revisions;
use super::Connection;
use crate::{Result, calendar};

// One verified prefix per pooled connection. Never shared between databases.
#[derive(Clone, Copy)]
pub(crate) struct History {
    pub uid: i64,
    pub revision: i64,
    pub through: Option<i64>,
    pub entries: i64,
    pub previous: rust_decimal::Decimal,
    pub continuous: bool,
}

// Signed day number rather than a midnight timestamp. Splitting off the
// remainder avoids overflowing either end of the BIGINT range. NULL dates are
// undated history, never part of a bounded window.
fn day(at: &str, pg: bool) -> String {
    // SQLite INTEGER affinity still accepts fractional Unix times. Floor
    // before dividing so 23:59:59.9 belongs to the preceding local day.
    let at = if pg {
        at.to_owned()
    } else {
        format!("(CAST({at} AS BIGINT)-({at}<CAST({at} AS BIGINT)))")
    };
    let day = calendar::DAY;
    let zone = calendar::OFFSET;
    let next = day - zone;
    format!(
        "({at}/{day} + CASE WHEN {at}%{day}>={next} THEN 1 WHEN {at}%{day}<-{zone} THEN -1 ELSE 0 END)"
    )
}

// Neumaier compensation keeps repeated small debits from drifting at the
// wallet's reconciliation threshold. SQL evaluates all assignments against
// the old row. Use the same arithmetic for a reversal as for an append.
fn add(table: &str, column: &str, delta: &str) -> String {
    let old = format!("{table}.{column}");
    let sum = format!("({old}+({delta}))");
    format!(
        "{column}={sum},
        {column}_err={old}_err+CASE WHEN abs({old})>=abs({delta})
          THEN ({old}-{sum})+({delta}) ELSE (({delta})-{sum})+{old} END"
    )
}

pub(crate) fn install(c: &Connection) -> Result<()> {
    let pg = c.is_postgres();
    let installed = if pg {
        "SELECT EXISTS(SELECT 1 FROM pg_trigger WHERE tgrelid='bitapi.credit_ledger'::regclass
           AND tgname='ledger_changed' AND tgenabled IN ('O','A'))
         FROM pg_tables WHERE schemaname='bitapi' AND tablename='ledger_daily'"
    } else {
        "SELECT (SELECT count(*) FROM sqlite_schema WHERE type='trigger' AND tbl_name='credit_ledger'
           AND name IN ('ledger_added','ledger_removed','ledger_changed'))=3
         FROM sqlite_schema WHERE type='table' AND name='ledger_daily'"
    };
    if let Some(ready) = c.query_optional(installed, [], |r| r.get::<bool>(0))? {
        if !ready {
            return Err(crate::Error::bad("流水汇总触发器不完整，无法核实历史汇总"));
        }
        c.prepare("SELECT user_id,day_no,reason,entries,amount,amount_err,credits,credits_err FROM ledger_daily")?;
        c.prepare("SELECT shard,day_no,reason,entries,amount,amount_err,credits,credits_err FROM ledger_global")?;
        return revisions::verify(c);
    }
    // In the same startup/import transaction, exclude writers until both the
    // snapshot and its maintenance triggers are installed.
    if pg {
        c.execute_batch("SET LOCAL statement_timeout=0")?;
        c.execute_batch("LOCK TABLE credit_ledger IN SHARE ROW EXCLUSIVE MODE")?;
    }
    let mut insert = String::new();
    let mut remove = String::new();
    // A dashboard should not have to visit each wallet. Keep a second set
    // of counters, striped on PostgreSQL so independent wallets need not
    // all queue on the same row. SQLite already serializes writers.
    let stripe = if pg { "user_id%32" } else { "0" };
    for (table, key, owner) in [
        ("ledger_daily", "user_id", "user_id"),
        ("ledger_global", "shard", stripe),
    ] {
        let unique = if pg {
            format!("({key},day_no,reason) NULLS NOT DISTINCT")
        } else {
            format!("({key},coalesce(day_no,''),reason)")
        };
        let conflict = if pg {
            format!("({key},day_no,reason)")
        } else {
            String::new()
        };
        let merge = format!(
            "ON CONFLICT {conflict} DO UPDATE SET entries={table}.entries+1,{},{};",
            add(table, "amount", "excluded.amount"),
            add(table, "credits", "excluded.credits")
        );
        let columns = format!("{table}({key},day_no,reason,entries,amount,credits)");
        let date = day("created_at", pg);
        // Keep the residual even when the rounded total fits in a single double.
        // A later large reversal can expose all of the low digits again.
        let backfill = if pg {
            format!("INSERT INTO {table}({key},day_no,reason,entries,amount,credits,amount_err,credits_err)
              SELECT k,d,reason,n,a::float8,b::float8,
                  a-(a::float8)::text::numeric,b-(b::float8)::text::numeric
              FROM (SELECT {owner} k,{date} d,reason,count(*) n,sum(amount::text::numeric) a,
                       sum(CASE WHEN amount>0 THEN amount::text::numeric ELSE 0 END) b
                    FROM credit_ledger GROUP BY 1,2,3) buckets;")
        } else {
            format!(
                "INSERT INTO {columns}
                SELECT {owner},{date},reason,1,amount,CASE WHEN amount>0 THEN amount ELSE 0 END
                FROM credit_ledger WHERE true ORDER BY id {merge}"
            )
        };
        c.execute_batch(&format!(
            "CREATE TABLE {table}(
                {key} BIGINT NOT NULL,day_no BIGINT,reason TEXT NOT NULL,entries BIGINT NOT NULL CHECK(entries>0),
                amount DOUBLE PRECISION NOT NULL,amount_err DOUBLE PRECISION NOT NULL DEFAULT 0,
                credits DOUBLE PRECISION NOT NULL,credits_err DOUBLE PRECISION NOT NULL DEFAULT 0);
             CREATE UNIQUE INDEX ix_{table}_bucket ON {table}{unique};
             {backfill}"
        ))?;
        let new_owner = owner.replace("user_id", "NEW.user_id");
        let old_owner = owner.replace("user_id", "OLD.user_id");
        insert.push_str(&format!(
            "INSERT INTO {columns}
             VALUES({new_owner},{},NEW.reason,1,NEW.amount,CASE WHEN NEW.amount>0 THEN NEW.amount ELSE 0 END)
             {merge}",day("NEW.created_at",pg)
        ));
        let old = format!(
            "{key}={old_owner} AND day_no IS NOT DISTINCT FROM {} AND reason=OLD.reason",
            day("OLD.created_at", pg)
        );
        if pg {
            remove.push_str(&format!("PERFORM 1 FROM {table} WHERE {old} FOR UPDATE;"));
        }
        remove.push_str(&format!(
            "DELETE FROM {table} WHERE {old} AND entries=1;
             UPDATE {table} SET entries=entries-1,{},{} WHERE {old};",
            add(table, "amount", "-OLD.amount"),
            add(
                table,
                "credits",
                "CASE WHEN OLD.amount>0 THEN -OLD.amount ELSE 0 END"
            )
        ));
    }
    c.execute_batch("CREATE INDEX ix_ledger_global_day ON ledger_global(day_no)")?;
    revisions::install(c)?;
    if pg {
        c.execute_batch(&format!(
            "CREATE FUNCTION maintain_ledger_daily() RETURNS trigger LANGUAGE plpgsql
                SET search_path=pg_catalog,bitapi,pg_temp AS $$
             BEGIN
               IF TG_OP<>'INSERT' THEN
                 {remove}
               END IF;
               IF TG_OP<>'DELETE' THEN {insert} END IF;
               RETURN NULL;
             END $$;
             CREATE TRIGGER ledger_changed AFTER INSERT OR DELETE OR UPDATE OF user_id,created_at,reason,amount
               ON credit_ledger FOR EACH ROW EXECUTE FUNCTION maintain_ledger_daily();"
        ))
    } else {
        c.execute_batch(&format!(
            "CREATE TRIGGER ledger_added AFTER INSERT ON credit_ledger BEGIN {insert} END;
             CREATE TRIGGER ledger_removed AFTER DELETE ON credit_ledger BEGIN {remove} END;
             CREATE TRIGGER ledger_changed AFTER UPDATE OF user_id,created_at,reason,amount
               ON credit_ledger BEGIN {remove} {insert} END;"
        ))
    }
}
