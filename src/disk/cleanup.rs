//! Bounded maintenance for transient records in the main database.
use crate::{Result, db::rows, storage::Connection};

// Each statement commits independently. Recheck mutable columns on the target
// row in case a concurrent request renewed the code or confirmed the quote.
pub(super) fn expired(c: &Connection, at: i64) -> Result<()> {
    for (table, key, cooldown) in [
        // Longest configured resend interval, even if the code expired earlier.
        ("registration_codes", "email", 600),
        ("registration_sms", "phone_hash", 600),
        // The binding limit counts all requests in the previous hour.
        ("email_verifications", "id", 3600),
        ("password_resets", "id", 0),
    ] {
        let expired = "expires_at>0 AND expires_at<=?1 AND created_at<=?2";
        c.execute(
            &format!(
                "DELETE FROM {table} WHERE {key} IN
                 (SELECT {key} FROM {table} WHERE {expired} LIMIT 500) AND {expired}"
            ),
            [at, at - cooldown],
        )?;
    }
    // Frozen terms remain part of the order, including failed and expired orders.
    let abandoned = "order_id IS NULL AND pay_url IS NULL AND cancelled_at IS NULL
                     AND expires_at>0 AND expires_at<=?1";
    c.execute(
        &format!(
            "DELETE FROM checkout_quotes WHERE token IN
             (SELECT token FROM checkout_quotes WHERE {abandoned} LIMIT 500) AND {abandoned}"
        ),
        [at - 86400],
    )?;

    // The admin activity view reads the latest login even after it expires.
    // Scan retained logins without holding SQLite's writer lock.
    let sessions = rows(
        c,
        "SELECT s.sid FROM personal_sessions s WHERE s.expires_at>0 AND s.expires_at<=?
         AND s.sid<>(SELECT sid FROM personal_sessions WHERE user_id=s.user_id
                    ORDER BY issued_at DESC,rowid DESC LIMIT 1) LIMIT 500",
        [at],
    )?;
    if !sessions.is_empty() {
        let ids =
            serde_json::Value::Array(sessions.into_iter().map(|s| s["sid"].clone()).collect());
        c.execute(
            "DELETE FROM personal_sessions WHERE sid IN (SELECT value FROM json_each(?))
             AND expires_at>0 AND expires_at<=?",
            rusqlite::params![ids.to_string(), at],
        )?;
    }
    // Keep the monitoring policy effective after automatic probes are disabled.
    expired_status(c, at)
}

pub(crate) fn expired_status(c: &Connection, at: i64) -> Result<()> {
    c.execute(
        "DELETE FROM model_status WHERE id IN
         (SELECT id FROM model_status WHERE checked_at<? ORDER BY checked_at LIMIT 500)",
        [at - 90 * 86400],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::scalar;

    #[tokio::test]
    async fn cleanup_preserves_cooldowns_order_terms_and_last_login() -> Result<()> {
        let c = match std::env::var("BITAPI_PG_TEST_URL") {
            Ok(url) => {
                let target = crate::test_postgres::test_database(&url).await;
                let c = Connection::postgres(target.as_str())?;
                crate::storage::schema::create(&c)?;
                c
            }
            Err(_) => {
                let c = Connection::open_in_memory()?;
                c.execute_batch(include_str!("../schema.sql"))?;
                c
            }
        };
        c.execute_batch(
            "INSERT INTO users(email,password_hash,aff_code) VALUES('a@example.org','mock','a');
             INSERT INTO registration_codes(email,code_hash,created_at,expires_at)
               VALUES('old','mock',1,2),('wait','mock',9999500,9999900),('active','mock',9999000,10000001);
             INSERT INTO registration_sms(phone_hash,proof,created_at,expires_at)
               VALUES('old','mock',1,2),('wait','mock',9999500,9999900);
             INSERT INTO email_verifications(user_id,email,code,created_at,expires_at)
               VALUES(1,'old','mock',1,2),(1,'hour','mock',9997000,9999000),(1,'legacy','mock',1,NULL);
             INSERT INTO password_resets(user_id,token_hash,created_at,expires_at)
               VALUES(1,'old',1,2),(1,'active',9999000,10000001);
             INSERT INTO checkout_quotes(token,user_id,kind,terms,created_at,expires_at,order_id,pay_url,cancelled_at)
               VALUES('old',1,'plan','{}',1,2,NULL,NULL,NULL),('used',1,'plan','{}',1,2,1,NULL,NULL),
                     ('url',1,'plan','{}',1,2,NULL,'mock',NULL),('cancelled',1,'plan','{}',1,2,NULL,NULL,3),
                     ('active',1,'plan','{}',9999000,10000001,NULL,NULL,NULL);
             INSERT INTO personal_sessions(sid,user_id,device,issued_at,expires_at)
               VALUES('active',1,'test',1,10000001),('old',1,'test',2,3),('last',1,'test',2,3),('only',2,'test',1,2);
             INSERT INTO personal_events(user_id,actor_id,action,item,at) VALUES(1,1,'login','test',1);
             INSERT INTO model_status(channel,model,ok,checked_at)
               VALUES('test','expired',1,2223999),('test','boundary',1,2224000);",
        )?;
        expired(&c, 10_000_000)?;
        for (table, key, expected) in [
            ("registration_codes", "email", 2),
            ("registration_sms", "phone_hash", 1),
            ("email_verifications", "email", 2),
            ("password_resets", "token_hash", 1),
            ("checkout_quotes", "token", 4),
            ("personal_sessions", "sid", 3),
        ] {
            assert_eq!(
                scalar(&c, &format!("SELECT count(*) FROM {table}"), [])?,
                expected,
                "{table}"
            );
            assert_eq!(
                scalar(
                    &c,
                    &format!("SELECT count(*) FROM {table} WHERE {key}='old'"),
                    []
                )?,
                0,
                "{table}"
            );
        }
        assert_eq!(scalar(&c, "SELECT count(*) FROM personal_events", [])?, 1);
        assert_eq!(scalar(&c, "SELECT count(*) FROM model_status", [])?, 1);
        assert_eq!(
            scalar(&c, "SELECT checked_at FROM model_status", [])?,
            2224000
        );
        Ok(())
    }

    #[test]
    fn cleanup_limits_each_batch_and_resumes() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(include_str!("../schema.sql"))?;
        c.execute_batch(
            "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<501)
             INSERT INTO registration_codes(email,code_hash,created_at,expires_at)
             SELECT 'mail'||i,'mock',1,2 FROM n;
             INSERT INTO model_status(channel,model,ok,checked_at)
             SELECT 'local',email,1,created_at FROM registration_codes;",
        )?;
        for remaining in [1, 0] {
            expired(&c, 1000)?;
            expired_status(&c, 1000 + 90 * 86400)?;
            assert_eq!(
                scalar(&c, "SELECT count(*) FROM model_status", [])?,
                remaining
            );
            assert_eq!(
                scalar(&c, "SELECT count(*) FROM registration_codes", [])?,
                remaining
            );
        }
        Ok(())
    }
}
