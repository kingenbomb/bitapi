//! Temporary copies only. Audit actions, user choices and job histories are durable.
use super::*;

#[derive(Clone, Copy)]
pub(crate) enum Bucket {
    Response,
    GuardEvent,
    Inspection,
}

impl Bucket {
    fn limit(self) -> u64 {
        match self {
            Self::Response => disk::budget("RESPONSE", 1 << 30),
            Self::GuardEvent => disk::budget("GUARD_EVENT", 1 << 30),
            Self::Inspection => disk::budget("INSPECTION", 64 << 20),
        }
    }

    fn stored(self, c: &Connection) -> Result<u64> {
        let sql = match self {
            Self::Response => {
                "SELECT coalesce(sum(octet_length(context)),0) FROM response_sessions"
            }
            Self::GuardEvent => {
                "SELECT coalesce(sum(octet_length(prompt)+octet_length(meta)+octet_length(model)+octet_length(rid)),0) FROM guard_events"
            }
            Self::Inspection => {
                "SELECT coalesce(sum(octet_length(model)+octet_length(rid)+octet_length(flag)+coalesce(octet_length(diagnostic),0)),0) FROM inspection"
            }
        };
        Ok(scalar(c, sql, [])? as u64)
    }
}

// Only the hot paths keep counters. On first use, reconnect or removal, rebuild
// the affected total from the actual UTF-8 / blob sizes, including legacy rows.
#[derive(Default, Clone, Copy)]
pub(crate) struct Usage([Option<u64>; 3]);

impl Usage {
    pub(crate) fn invalidate(&mut self, bucket: Bucket) {
        self.0[bucket as usize] = None;
    }

    pub(crate) fn reserve(&mut self, c: &Connection, bucket: Bucket, bytes: usize) -> Result<bool> {
        self.try_reserve(c, bucket, bytes as u64, bucket.limit())
    }

    fn try_reserve(
        &mut self,
        c: &Connection,
        bucket: Bucket,
        bytes: u64,
        limit: u64,
    ) -> Result<bool> {
        if limit == 0 || bytes > limit {
            return Ok(false);
        }
        let slot = &mut self.0[bucket as usize];
        let used = match *slot {
            Some(n) => n,
            None => *slot.insert(bucket.stored(c)?),
        };
        if used > limit - bytes {
            return Ok(false);
        }
        *slot = Some(used + bytes);
        Ok(true)
    }
}

pub(super) fn expire(vault: &Vault, at: i64) -> Result<()> {
    // Autocommit each batch with the vault unlocked between batches. SQLite
    // secure_delete otherwise journals every expired blob in a single write.
    // Including the first row even if oversized guarantees forward progress.
    for (table, key, bytes, bucket) in [
        ("guard_queue", "id", "octet_length(payload)", None),
        (
            "approvals",
            "token",
            "octet_length(scope)+octet_length(targets)",
            None,
        ),
        (
            "guard_events",
            "id",
            "octet_length(prompt)+octet_length(meta)",
            Some(Bucket::GuardEvent),
        ),
        (
            "inspection",
            "id",
            "octet_length(model)+octet_length(rid)",
            Some(Bucket::Inspection),
        ),
        (
            "response_sessions",
            "id",
            "octet_length(context)",
            Some(Bucket::Response),
        ),
        ("jobs", "id", "coalesce(octet_length(payload),0)", None),
    ] {
        let (scope, action) = if table == "jobs" {
            (
                "AND kind='personal' AND state IN ('queued','building','ready')",
                "UPDATE jobs SET payload=NULL,state='expired'".to_owned(),
            )
        } else {
            ("", format!("DELETE FROM {table}"))
        };
        // Any prefix of the bounded, unordered batch is valid. An explicit
        // ROWS frame counts bytes one row at a time without forcing a scan
        // in primary-key order instead of using the expiry indexes.
        let sql = format!(
            "WITH due AS (SELECT {key}, {bytes} AS size FROM {table}
                           WHERE expires<=? {scope} LIMIT 2048),
             sized AS (SELECT {key},sum(size) OVER (ROWS UNBOUNDED PRECEDING)-size AS preceding_size FROM due)
             {action} WHERE {key} IN (SELECT {key} FROM sized WHERE preceding_size<16777216)"
        );
        for _ in 0..16 {
            let n = vault.accounted(|c, usage| {
                let n = c.execute(&sql, [at])?;
                if n > 0
                    && let Some(b) = bucket
                {
                    usage.invalidate(b);
                }
                Ok(n)
            })?;
            if n == 0 {
                break;
            }
        }
    }
    Ok(())
}

pub(crate) fn store_approval(
    tx: &Connection,
    token: &str,
    owner: &str,
    expires: i64,
    op: &str,
    scope: &str,
    targets: &str,
) -> Result<()> {
    let used = scalar(
        tx,
        "SELECT coalesce(sum(octet_length(scope)+octet_length(targets)),0) FROM approvals",
        [],
    )? as u64;
    if used.saturating_add((scope.len() + targets.len()) as u64)
        > disk::budget("APPROVAL", 64 << 20)
    {
        return Err(Error::conflict("清理预览容量不足，请稍后重试或缩小范围"));
    }
    tx.execute(
        "INSERT INTO approvals VALUES(?,?,?,?,?,?)",
        params![token, owner, expires, op, scope, targets],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Result<Vault> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(schema::PRIVACY)?;
        Ok(Vault {
            state: Mutex::new((c, Usage::default())),
            postgres: None,
            media_cursor: Mutex::default(),
        })
    }

    #[test]
    fn counts_existing_utf8_and_publishes_charges_only_after_commit() -> Result<()> {
        let vault = fixture()?;
        vault.run(|c| c.execute_batch(
            "INSERT INTO response_sessions VALUES('old','a','k',1,5,'中'),('live','b','k',1,7,'ab')",
        ))?;
        let b = Bucket::Response;
        let failed = vault.accounted(|c, usage| {
            write(c, |tx| {
                assert!(!usage.try_reserve(tx, b, 2, 6)?);
                assert!(usage.try_reserve(tx, b, 1, 6)?);
                tx.execute(
                    "INSERT INTO response_sessions VALUES('next','a','k',1,7,'x')",
                    [],
                )?;
                Err::<(), _>(Error::conflict("rollback"))
            })
        });
        assert!(failed.is_err());
        vault.accounted(|c, usage| {
            assert!(usage.try_reserve(c, b, 1, 6)?);
            c.execute(
                "INSERT INTO response_sessions VALUES('next','a','k',1,7,'x')",
                [],
            )?;
            assert!(!usage.try_reserve(c, b, 1, 6)?);
            Ok(())
        })?;
        expire(&vault, 5)?;
        vault.accounted(|c, usage| {
            assert_eq!(b.stored(c)?, 3);
            assert!(usage.try_reserve(c, b, 3, 6)?);
            assert!(!usage.try_reserve(c, b, 1, 6)?);
            Ok(())
        })
    }

    #[test]
    fn expiration_keeps_unfinished_cleanup_live_data_and_audit_history() -> Result<()> {
        let vault = fixture()?;
        vault.run(|c| c.execute_batch("
            INSERT INTO jobs(id,owner,kind,state,created,expires,items,proof,payload) VALUES
            ('retired','a','personal','ready',1,5,'{}','a',X'11'),
            ('active','a','personal','ready',1,6,'{}','a',X'2233'),
            ('cleanup','a','clean','partial',1,0,'{}','a',X'44');
            INSERT INTO guard_events(owner,at,expires,uid,endpoint,model,rid,digest,decision,risk,meta,prompt)
            VALUES('a',1,6,1,'ep','m','r','hash','pass','low','{}',X'01'),
                  ('a',1,5,1,'ep','m','r','hash','pass','low','{}',X'02');
            INSERT INTO inspection(group_id,model,rid,flag,at,expires)
            VALUES(1,'m','r','f',1,6),(1,'m','r','f',1,5);
            INSERT INTO guard_queue(owner,revision,expires,state,payload)
            VALUES('a',1,6,'processing',X'11'),('a',1,5,'failed',X'');
            INSERT INTO approvals VALUES('a','a',5,'clean','{}','[]'),('b','b',6,'guard','{}','1');
            INSERT INTO audit_actions(owner,action,target,at) VALUES('a','inspect','0',1);
        "))?;
        vault.accounted(|c, usage| {
            assert!(!usage.try_reserve(c, Bucket::GuardEvent, 1, 10)?);
            assert!(!usage.try_reserve(c, Bucket::Inspection, 1, 6)?);
            Ok(())
        })?;
        expire(&vault, 5)?;
        vault.accounted(|c,usage| {
            assert!(usage.try_reserve(c,Bucket::GuardEvent,5,10)?);
            assert!(usage.try_reserve(c,Bucket::Inspection,3,6)?);
            assert_eq!(scalar(c,"SELECT count(*) FROM jobs WHERE id='retired' AND state='expired' AND payload IS NULL",[])?,1);
            assert_eq!(scalar(c,"SELECT count(*) FROM jobs WHERE payload IS NOT NULL AND state IN ('ready','partial')",[])?,2);
            for table in ["audit_actions","guard_queue","approvals","guard_events","inspection"] {
                assert_eq!(scalar(c,&format!("SELECT count(*) FROM {table}"),[])?,1);
            }
            Ok(())
        })
    }
}
