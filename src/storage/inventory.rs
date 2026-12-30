use super::Connection;
use crate::Result;

// A failed probe has no chosen account whose snapshot can be checked. Track
// changes to eligibility by channel. Wallet writes to last_used_at and other
// samples must not invalidate a whole round of independent observations.
pub(crate) fn install(c: &Connection) -> Result<()> {
    let fields =
        "id,channel,status,identity,secret,token,token_exp,proxy_id,meta,concurrency,base_rpm,
        temp_until,upstream_until,auto_pause_on_expired,account_expires_at,quota_reset_log_id,
        quota_limit,quota_daily_limit,quota_weekly_limit,window_cost_limit";
    // UPDATE OF checks the assignment list, even for status='active' on an
    // already active account. Compare only eligibility fields, including NULLs.
    let different = if c.is_postgres() {
        "IS DISTINCT FROM"
    } else {
        "IS NOT"
    };
    let changed = fields
        .split(',')
        .map(str::trim)
        .map(|field| format!("OLD.{field} {different} NEW.{field}"))
        .collect::<Vec<_>>()
        .join(" OR ");
    // Older installations already have the counters. Replace only their
    // unconditional update logic, once, inside the existing startup transaction.
    let installed = if c.is_postgres() {
        "SELECT EXISTS(SELECT 1 FROM pg_proc
            WHERE oid=to_regprocedure('bitapi.monitor_inventory_changed()') AND strpos(prosrc,?)>0)
            AND EXISTS(SELECT 1 FROM pg_trigger WHERE tgrelid='bitapi.usage_logs'::regclass
                AND tgname='monitor_cost_credit')
         FROM pg_tables WHERE schemaname='bitapi' AND tablename='monitor_inventory'"
    } else {
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='trigger'
            AND name='monitor_account_changed' AND instr(sql,?)>0)
            AND EXISTS(SELECT 1 FROM sqlite_schema WHERE type='trigger' AND name='monitor_cost_credit')
         FROM sqlite_schema WHERE type='table' AND name='monitor_inventory'"
    };
    let existing = c.query_optional(installed, [&changed], |r| r.get::<bool>(0))?;
    if existing == Some(true) {
        return Ok(());
    }
    if existing.is_none() {
        c.execute_batch(
            "CREATE TABLE monitor_inventory(channel TEXT PRIMARY KEY, revision BIGINT NOT NULL);",
        )?;
    }
    let bump = |channel: &str| {
        format!(
            "INSERT INTO monitor_inventory(channel,revision) VALUES({channel},1)
         ON CONFLICT(channel) DO UPDATE SET revision=monitor_inventory.revision+1;"
        )
    };
    let old = bump("OLD.channel");
    let new = bump("NEW.channel");
    // Ordinary charges cannot restore quota. Only corrections, including
    // negative inserts, can make an exhausted account eligible again.
    let common = bump("''");
    if c.is_postgres() {
        // A standalone credential rotation or rejection must not lock B
        // while a group edit already owns A and the same channel revision.
        // Lock in the statement trigger before any account row is touched.
        let shared = crate::storage::SHARED_BUSINESS_LOCK;
        c.execute_batch(&format!(
            "CREATE OR REPLACE FUNCTION monitor_inventory_changed() RETURNS trigger LANGUAGE plpgsql
             SET search_path=pg_catalog,bitapi,pg_temp AS $$
             BEGIN
               IF TG_WHEN='BEFORE' THEN PERFORM {shared};
               ELSIF TG_TABLE_NAME <> 'accounts' THEN {common}
               ELSIF TG_OP='DELETE' THEN {old}
               ELSIF TG_OP='UPDATE' AND NOT ({changed}) THEN RETURN NULL;
               ELSE
                 IF TG_OP='UPDATE' AND OLD.channel<>NEW.channel THEN {old} END IF;
                 {new}
               END IF;
               RETURN NULL;
             END $$;
             CREATE OR REPLACE TRIGGER monitor_cost_credit AFTER INSERT ON usage_logs
                 FOR EACH ROW WHEN (NEW.account_cost < 0) EXECUTE FUNCTION monitor_inventory_changed();"
        ))?;
        if existing.is_some() {
            return Ok(());
        }
        return c.execute_batch(&format!(
            "CREATE TRIGGER monitor_account_start BEFORE INSERT OR UPDATE OF {fields} OR DELETE ON accounts
                 FOR EACH STATEMENT EXECUTE FUNCTION monitor_inventory_changed();
             CREATE TRIGGER monitor_account_changed AFTER INSERT OR UPDATE OF {fields} OR DELETE ON accounts
                 FOR EACH ROW EXECUTE FUNCTION monitor_inventory_changed();
             CREATE TRIGGER monitor_proxy_changed AFTER INSERT OR UPDATE OR DELETE ON pool_proxies
                 FOR EACH STATEMENT EXECUTE FUNCTION monitor_inventory_changed();
             CREATE TRIGGER monitor_cost_changed AFTER UPDATE OR DELETE ON usage_logs
                 FOR EACH STATEMENT EXECUTE FUNCTION monitor_inventory_changed();"
        ));
    }
    c.execute_batch(&format!(
        "CREATE TRIGGER IF NOT EXISTS monitor_cost_credit AFTER INSERT ON usage_logs
         WHEN NEW.account_cost < 0 BEGIN {common} END;"
    ))?;
    let update = format!(
        "CREATE TRIGGER monitor_account_changed AFTER UPDATE OF {fields} ON accounts
         WHEN {changed} BEGIN {new} END;"
    );
    if existing.is_some() {
        return c.execute_batch(&format!(
            "DROP TRIGGER IF EXISTS monitor_account_changed; {update}"
        ));
    }
    c.execute_batch(&format!(
        "CREATE TRIGGER monitor_account_added AFTER INSERT ON accounts BEGIN {new} END;
         {update}
         CREATE TRIGGER monitor_account_moved AFTER UPDATE OF channel ON accounts WHEN OLD.channel<>NEW.channel BEGIN {old} END;
         CREATE TRIGGER monitor_account_removed AFTER DELETE ON accounts BEGIN {old} END;
         CREATE TRIGGER monitor_proxy_added AFTER INSERT ON pool_proxies BEGIN {common} END;
         CREATE TRIGGER monitor_proxy_changed AFTER UPDATE ON pool_proxies BEGIN {common} END;
         CREATE TRIGGER monitor_proxy_removed AFTER DELETE ON pool_proxies BEGIN {common} END;
         CREATE TRIGGER monitor_cost_changed AFTER UPDATE ON usage_logs BEGIN {common} END;
         CREATE TRIGGER monitor_cost_removed AFTER DELETE ON usage_logs BEGIN {common} END;"
    ))
}
