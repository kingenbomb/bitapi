mod tests {
    use crate::db::{one, write};
    use crate::reports::aggregate;
    use crate::storage::Connection;
    use crate::storage::daily::{install, window};
    use crate::{Result, json};

    #[test]
    fn partial_days_reuse_only_counters_wholly_inside_the_snapshot() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("../schema.sql"))?;
        write(&c, install)?;
        c.execute_batch(
            "INSERT INTO usage_logs(user_id,model,created_at) VALUES
             (1,'x',57602),(1,'x',57603),(1,'x',144001),(1,'x',144002),
             (1,'x',NULL),(1,'x',-1),(2,'x',57600),(2,'x',144003);",
        )?;
        let check = |owner, groups| -> Result<()> {
            let source = window(owner, 57601, Some(144003));
            let data = one(
                &c,
                &format!("SELECT count(*) n,sum(requests) calls FROM {source} WHERE model='x'"),
                [],
            )?;
            assert_eq!(data, json!({"n":groups,"calls":4}));
            Ok(())
        };
        // Only the second user has an earlier or later log on either day.
        check(None, 4)?;
        check(Some(1), 2)?;
        let tx = c.unchecked_transaction()?;
        tx.execute_batch(
            "INSERT INTO usage_logs(user_id,model,created_at) VALUES
             (1,'x',57600),(1,'x',144003);",
        )?;
        check(Some(1), 4)?;
        tx.rollback()?;
        check(Some(1), 2)
    }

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
                (0, Some(144003)),
                (57600, Some(57604)),
                (57601, Some(144000)),
                (0, Some(i64::MAX)),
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
