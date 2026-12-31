//! Appends are tracked by the ledger counters. Edits and changes to linked
//! historical records invalidate only the affected owners' verified prefixes.
use crate::{Error, Result, storage::Connection};

const EVENTS: [(&str, &str); 8] = [
    ("credit_ledger", "update"),
    ("credit_ledger", "delete"),
    ("usage_adjustments", "insert"),
    ("usage_adjustments", "update"),
    ("usage_adjustments", "delete"),
    ("wallet_holds", "insert"),
    ("wallet_holds", "update"),
    ("wallet_holds", "delete"),
];

pub(super) fn install(c: &Connection) -> Result<()> {
    let mut ddl = String::from(
        "CREATE TABLE ledger_revisions(user_id BIGINT PRIMARY KEY, revision BIGINT NOT NULL);",
    );
    for (table, event) in EVENTS {
        let name = format!("ledger_revision_{table}_{event}");
        let images: &[&str] = match event {
            "insert" => &["NEW"],
            "delete" => &["OLD"],
            _ => &["OLD", "NEW"],
        };
        let owners = images
            .iter()
            .map(|r| match table {
                "usage_adjustments" => {
                    format!("SELECT user_id AS uid FROM credit_ledger WHERE id={r}.ledger_id")
                }
                "wallet_holds" => format!("SELECT {r}.user_id AS uid WHERE {r}.gift_used<>0"),
                _ => format!("SELECT {r}.user_id AS uid"),
            })
            .collect::<Vec<_>>()
            .join(" UNION ");
        // Keep the ordinary reservation and settlement paths out of the trigger.
        let when = if table == "wallet_holds" {
            let used = images
                .iter()
                .map(|r| format!("{r}.gift_used<>0"))
                .collect::<Vec<_>>()
                .join(" OR ");
            format!("WHEN ({used})")
        } else {
            String::new()
        };
        // UNION bumps an unchanged owner once. Take the two revision locks in
        // stable order if a correction moves between accounts.
        let bump = format!(
            "INSERT INTO ledger_revisions(user_id,revision)
             SELECT uid,1 FROM ({owners}) changed WHERE uid IS NOT NULL ORDER BY uid
             ON CONFLICT(user_id) DO UPDATE SET revision=ledger_revisions.revision+1;"
        );
        let trigger = format!("CREATE TRIGGER {name} AFTER {event} ON {table} FOR EACH ROW {when}");
        if c.is_postgres() {
            ddl.push_str(&format!(
                "CREATE FUNCTION {name}() RETURNS trigger LANGUAGE plpgsql
                   SET search_path=pg_catalog,bitapi,pg_temp AS $$
                 BEGIN {bump} RETURN NULL; END $$;
                 {trigger} EXECUTE FUNCTION {name}();"
            ));
        } else {
            ddl.push_str(&format!("{trigger} BEGIN {bump} END;"));
        }
    }
    c.execute_batch(&ddl)
}

pub(super) fn verify(c: &Connection) -> Result<()> {
    c.prepare("SELECT user_id,revision FROM ledger_revisions")?;
    let expected = EVENTS
        .iter()
        .map(|(table, event)| format!("('{table}','ledger_revision_{table}_{event}')"))
        .collect::<Vec<_>>()
        .join(",");
    let source = if c.is_postgres() {
        "pg_trigger t ON t.tgrelid=to_regclass('bitapi.'||e.tbl)
            AND t.tgname=e.trg AND t.tgenabled IN ('O','A')"
    } else {
        "sqlite_schema t ON t.tbl_name=e.tbl AND t.name=e.trg AND t.type='trigger'"
    };
    let sql = format!(
        "WITH expected(tbl,trg) AS (VALUES {expected})
        SELECT count(*) FROM expected e JOIN {source}"
    );
    if c.query_row(&sql, [], |r| r.get::<i64>(0))? != EVENTS.len() as i64 {
        return Err(Error::bad("流水校验触发器不完整，无法核实历史流水"));
    }
    Ok(())
}
