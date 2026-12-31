use super::*;

#[tokio::test]
async fn ledger_daily_tracks_moves_reversals_and_rollback() {
    let dir = tempfile::tempdir().unwrap();
    let app = match std::env::var("BITAPI_PG_TEST_URL") {
        Ok(url) => App::open_postgres(config(dir.path()), test_database(&url).await.as_str()),
        Err(_) => App::open(config(dir.path())),
    }
    .unwrap();
    app.db.run(|c| {
        let snapshot = || db::rows(c, "SELECT user_id,day_no,reason,entries,amount+amount_err net,
                credits+credits_err income FROM ledger_daily ORDER BY user_id,day_no NULLS LAST", []);
        let initial = snapshot()?;
        let audit = || -> bit_api::Result<()> {
            let raw = db::rows(c,"SELECT reason,count(*) AS n,sum(amount) AS net
                FROM credit_ledger GROUP BY reason ORDER BY reason", [])?;
            let global = db::rows(c,"SELECT reason,CAST(sum(entries) AS BIGINT) AS n,
                sum(amount)+sum(amount_err) AS net FROM ledger_global GROUP BY reason ORDER BY reason", [])?;
            assert_eq!(global,raw);
            Ok(())
        };
        {
            let tx = c.write_transaction()?;
            tx.execute_batch(
                "INSERT INTO credit_ledger(user_id,amount,reason,idem_key,created_at) VALUES
                 (9,15,'admin','a',57599),(9,-7,'admin','b',57599),
                 (9,0,'admin','c',57600),(9,1,'grant','d',NULL),(9,-1,'grant','e',NULL),
                 (8,1,'grant','f',-28801),(8,2,'grant','g',-28800);
                 INSERT INTO credit_ledger(user_id,amount,reason,idem_key,created_at)
                   VALUES(9,100,'admin','a',1) ON CONFLICT(idem_key) DO NOTHING;"
            )?;
            assert_eq!(snapshot()?, json!([
                {"user_id":8,"day_no":-1,"reason":"grant","entries":1,"net":1.0,"income":1.0},
                {"user_id":8,"day_no":0,"reason":"grant","entries":1,"net":2.0,"income":2.0},
                {"user_id":9,"day_no":0,"reason":"admin","entries":2,"net":8.0,"income":15.0},
                {"user_id":9,"day_no":1,"reason":"admin","entries":1,"net":0.0,"income":0.0},
                {"user_id":9,"day_no":null,"reason":"grant","entries":2,"net":0.0,"income":1.0}
            ]).as_array().unwrap().clone());
            audit()?;
            assert_eq!(db::scalar(c,"SELECT count(*) FROM ledger_revisions",[])?,0);
            tx.execute_batch(
                "UPDATE credit_ledger SET user_id=8,amount=-2,reason='grant',created_at=-28800 WHERE idem_key='a';
                 UPDATE credit_ledger SET created_at=57600,amount=3,reason='admin' WHERE idem_key='d';
                 UPDATE credit_ledger SET amount=4 WHERE idem_key='b';
                 DELETE FROM credit_ledger WHERE idem_key IN ('c','e','f');"
            )?;
            assert_eq!(snapshot()?, json!([
                {"user_id":8,"day_no":0,"reason":"grant","entries":2,"net":0.0,"income":2.0},
                {"user_id":9,"day_no":0,"reason":"admin","entries":1,"net":4.0,"income":4.0},
                {"user_id":9,"day_no":1,"reason":"admin","entries":1,"net":3.0,"income":3.0}
            ]).as_array().unwrap().clone());
            audit()?;
            assert_eq!(db::scalar(c,"SELECT count(*) FROM ledger_revisions WHERE user_id IN (8,9) AND revision>0",[])?,2);
            tx.execute_batch(
                "INSERT INTO credit_ledger(user_id,amount,reason,idem_key,created_at)
                 VALUES (10,1e12,'admin','large',0),(10,0.00001,'admin','small',0),(10,-1e12,'admin','cancel',0);"
            )?;
            assert_eq!(snapshot()?.last().unwrap()["net"], 0.00001);
            // Drop without commit. No amount, marker or bucket may escape.
        }
        assert_eq!(snapshot()?,initial);
        assert_eq!(db::scalar(c,"SELECT count(*) FROM ledger_revisions",[])?,0);
        audit()?;
        Ok(())
    }).await.unwrap();
}
