//! Calendar limits use raw tokens and metered calls. Keep plan and overage
//! separate: the legacy rule depends on subscription membership at read time.
use super::Connection;
use crate::{
    Result,
    calendar::{DAY, OFFSET},
};

pub(crate) fn install(c: &Connection) -> Result<()> {
    let pg = c.is_postgres();
    let installed = if pg {
        "SELECT EXISTS(SELECT 1 FROM pg_trigger WHERE tgrelid='bitapi.usage_logs'::regclass
           AND tgname='quota_changed' AND tgenabled IN ('O','A'))
         FROM pg_tables WHERE schemaname='bitapi' AND tablename='quota_daily'"
    } else {
        "SELECT (SELECT count(*) FROM sqlite_schema WHERE type='trigger' AND tbl_name='usage_logs'
           AND name IN ('quota_added','quota_removed','quota_changed'))=3
         FROM sqlite_schema WHERE type='table' AND name='quota_daily'"
    };
    if let Some(ready) = c.query_optional(installed, [], |r| r.get::<bool>(0))? {
        if !ready {
            return Err(crate::Error::bad(
                "周期额度汇总触发器不完整，无法核实已用额度",
            ));
        }
        c.prepare("SELECT user_id,day,plan,requests,tokens FROM quota_daily")?;
        return Ok(());
    }
    let bucket = |r: &str| super::day_number(&format!("{r}created_at"), pg);
    let counted =
        |r: &str| format!("{r}created_at>=0 AND coalesce({r}billing_mode,'')<>'unmetered'");
    let plan = |r: &str| {
        let snap = format!("{r}pricing_snapshot");
        let (skip, source) = if pg {
            // An unescaped document without this key cannot be a plan call.
            // Any backslash may be a Unicode escape in the key itself.
            (
                format!("WHEN strpos({snap},'subscription')=0 AND strpos({snap},chr(92))=0 THEN 0"),
                format!("({snap}::jsonb #>> '{{subscription,source}}')"),
            )
        } else {
            (
                String::new(),
                format!("json_extract({snap},'$.subscription.source')"),
            )
        };
        format!(
            "CASE {skip} WHEN (CASE WHEN json_valid({snap}) THEN {source} END)
                 IN ('subscription','overage') THEN 1 ELSE 0 END"
        )
    };
    let tokens = |r: &str| format!("coalesce({r}input_tokens+{r}output_tokens,0)");
    if pg {
        c.execute_batch("SET LOCAL statement_timeout=0")?;
        // Exclude direct writers between the historical scan and the trigger.
        c.execute_batch("LOCK TABLE usage_logs IN SHARE ROW EXCLUSIVE MODE")?;
    }
    let amount = if pg { "numeric" } else { "INTEGER" };
    c.execute_batch(&format!(
        "CREATE TABLE quota_daily(
            user_id bigint NOT NULL, day bigint NOT NULL, plan integer NOT NULL,
            requests bigint NOT NULL, tokens {amount} NOT NULL, PRIMARY KEY(user_id,day,plan));
         INSERT INTO quota_daily SELECT user_id,{},{},count(*),sum({})
         FROM usage_logs WHERE {} GROUP BY 1,2,3;",
        bucket(""),
        plan(""),
        tokens(""),
        counted("")
    ))?;

    let fields = "user_id,created_at,billing_mode,pricing_snapshot,input_tokens,output_tokens";
    let insert = format!(
        "INSERT INTO quota_daily SELECT NEW.user_id,{},{},1,{} WHERE {}
         ON CONFLICT(user_id,day,plan) DO UPDATE SET
            requests=quota_daily.requests+1,tokens=quota_daily.tokens+excluded.tokens;",
        bucket("NEW."),
        plan("NEW."),
        tokens("NEW."),
        counted("NEW.")
    );
    let key = format!(
        "user_id=OLD.user_id AND day={} AND plan={}",
        bucket("OLD."),
        plan("OLD.")
    );
    let remove = format!(
        "UPDATE quota_daily SET requests=requests-1,tokens=tokens-{} WHERE {} AND {key};
         DELETE FROM quota_daily WHERE {key} AND requests=0;",
        tokens("OLD."),
        counted("OLD.")
    );
    if pg {
        c.execute_batch(&format!(
            "CREATE FUNCTION update_quota_daily() RETURNS trigger LANGUAGE plpgsql
                SET search_path=pg_catalog,bitapi,pg_temp AS $$
             BEGIN
                IF TG_OP <> 'INSERT' THEN {remove} END IF;
                IF TG_OP <> 'DELETE' THEN {insert} END IF;
                RETURN NULL;
             END $$;
             CREATE TRIGGER quota_changed AFTER INSERT OR UPDATE OF {fields} OR DELETE ON usage_logs
                FOR EACH ROW EXECUTE FUNCTION update_quota_daily();"
        ))?;
    } else {
        c.execute_batch(&format!(
            "CREATE TRIGGER quota_added AFTER INSERT ON usage_logs BEGIN {insert} END;
             CREATE TRIGGER quota_removed AFTER DELETE ON usage_logs BEGIN {remove} END;
             CREATE TRIGGER quota_changed AFTER UPDATE OF {fields} ON usage_logs BEGIN {remove} {insert} END;"
        ))?;
    }
    Ok(())
}

// Each enabled period starts at local midnight. All three sums share a
// snapshot and one bounded scan, even when a week spans two different months.
pub(crate) fn usage(
    c: &Connection,
    uid: i64,
    limits: [(i64, i64); 3],
    unit: &str,
) -> Result<[i64; 3]> {
    let Some(start) = limits
        .iter()
        .filter(|(limit, _)| *limit > 0)
        .map(|v| v.1)
        .min()
    else {
        return Ok([0; 3]);
    };
    let column = if unit == "tokens" {
        "tokens"
    } else {
        "requests"
    };
    let sums = [2, 3, 4].map(|n| format!("coalesce(sum({column}) FILTER (WHERE day>=?{n}),0)"));
    let day = |t: i64| (t + OFFSET) / DAY;
    let [a, b, d] = limits.map(|(_, t)| day(t));
    c.query_row(
        &format!(
            "SELECT {} FROM quota_daily WHERE user_id=?1 AND day>=?5
            AND (plan=0 OR NOT EXISTS(SELECT 1 FROM customer_subscriptions WHERE user_id=?1))",
            sums.join(",")
        ),
        [uid, a, b, d, day(start)],
        |row| Ok([row.get(0)?, row.get(1)?, row.get(2)?]),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(c: &Connection) -> Result<()> {
        let d = 10 * DAY - OFFSET;
        let periods = [(10, d), (20, d - 5 * DAY), (30, d - DAY)];
        let read = |uid, unit| usage(c, uid, periods, unit);
        c.execute_batch(&format!(r#"
            INSERT INTO usage_logs(id,user_id,created_at,billing_mode,pricing_snapshot,input_tokens,output_tokens)
            VALUES (1,1,{d},NULL,'invalid',2,3),
                   (2,1,{d}-1,'token',NULL,7,4),
                   (3,1,{d}-2*{DAY},'free','{{"note":"subscription"}}',8,1),
                   (4,1,{d},'token','{{"subscription":{{"source":"overage"}}}}',4,6),
                   (5,1,{d},'unmetered',NULL,100,100),
                   (6,1,{d},'token',NULL,9,NULL),
                   (7,1,NULL,'token',NULL,30,30),
                   (8,2,{d},'token',NULL,20,20);
        "#))?;
        crate::db::write(c, install)?;
        crate::db::write(c, install)?;
        assert_eq!(read(1, "requests")?, [3, 5, 4]);
        assert_eq!(read(1, "tokens")?, [15, 35, 26]);
        c.execute_batch(&format!(r#"
            INSERT INTO customer_subscriptions(user_id,family) VALUES(1,'old');
            INSERT INTO usage_logs(id,user_id,created_at,pricing_snapshot,input_tokens,output_tokens)
            VALUES(9,1,{d},'{{"subscription":{{"source":"subscription"}}}}',11,2);
        "#))?;
        assert_eq!(read(1, "requests")?, [2, 4, 3]);
        assert_eq!(read(1, "tokens")?, [5, 25, 16]);
        if c.is_postgres() {
            c.execute(
                "UPDATE usage_logs SET pricing_snapshot=? WHERE id=9",
                [r#"{"\u0073ubscription":{"source":"overage"}}"#],
            )?;
            assert_eq!(read(1, "tokens")?, [5, 25, 16]);
        }
        let tx = c.write_transaction()?;
        tx.execute_batch("DELETE FROM usage_logs WHERE user_id=1")?;
        assert_eq!(read(1, "requests")?, [0; 3]);
        tx.rollback()?;
        assert_eq!(read(1, "tokens")?, [5, 25, 16]);
        c.execute_batch("DELETE FROM customer_subscriptions")?;
        assert_eq!(read(1, "tokens")?, [28, 48, 39]);
        c.execute_batch(
            "INSERT INTO customer_subscriptions(user_id,family) VALUES(1,'another');
            UPDATE usage_logs SET user_id=2,created_at=created_at-1,input_tokens=7 WHERE id=1;
            UPDATE usage_logs SET billing_mode='unmetered' WHERE id=4;
            UPDATE usage_logs SET pricing_snapshot=NULL WHERE id=9;
            DELETE FROM usage_logs WHERE id=6;",
        )?;
        assert_eq!(read(1, "tokens")?, [13, 33, 24]);
        assert_eq!(read(2, "tokens")?, [40, 50, 50]);
        assert_eq!(read(1, "requests")?, [1, 3, 2]);
        assert_eq!(
            crate::db::scalar(c, "SELECT count(*) FROM quota_daily WHERE requests<=0", [])?,
            0
        );
        let tx = c.write_transaction()?;
        tx.execute_batch(if tx.is_postgres() {
            "ALTER TABLE usage_logs DISABLE TRIGGER quota_changed"
        } else {
            "DROP TRIGGER quota_added"
        })?;
        assert!(install(&tx).is_err());
        tx.rollback()?;
        Ok(())
    }
    #[test]
    fn quota_backfill_and_transactional_changes() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("../schema.sql"))?;
        check(&c)
    }
    #[tokio::test]
    #[ignore = "disposable PostgreSQL only"]
    async fn postgres_quota_backfill_and_transactional_changes() -> Result<()> {
        let url = std::env::var("BITAPI_PG_TEST_URL").unwrap();
        let target = crate::test_postgres::test_database(&url).await;
        let c = Connection::postgres(target.as_str())?;
        super::super::schema::create(&c)?;
        check(&c)
    }
}
