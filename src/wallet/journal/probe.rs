//! Last-resort admission check when the primary cannot accept a pending meter.
use super::super::meter_unavailable;
use super::*;
use std::{
    sync::TryLockError,
    time::{Duration, Instant},
};

impl Journal {
    pub(crate) async fn probe_fallback(self: &Arc<Self>) -> Result<()> {
        let journal = self.clone();
        let local = tokio::task::spawn_blocking(move || journal.probe_local()).await;
        if matches!(local, Ok(Ok(()))) {
            return Ok(());
        }
        if let Some(remote) = &self.remote {
            return remote
                .probe(&self.id)
                .await
                .map_err(|_| meter_unavailable());
        }
        Err(meter_unavailable())
    }

    fn probe_local(&self) -> Result<()> {
        // Give an ordinary fsync time to finish, but never queue behind a
        // blocked final receipt. Only repair() can reopen paused admission.
        let started = Instant::now();
        let mut disk = loop {
            match self.disk.try_lock() {
                Ok(disk) => break disk,
                Err(TryLockError::WouldBlock) if started.elapsed() < Duration::from_millis(25) => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(_) => return Err(meter_unavailable()),
            }
        };
        Self::probe_disk(&mut disk.connection, &self.id)
            .or_else(|_| Self::probe_disk(&mut disk.rescue, &self.rescue_id))
    }

    fn probe_disk(db: &mut rusqlite::Connection, expected: &str) -> Result<()> {
        // Both volumes share a mutex with the real writer. Skip a locked
        // volume promptly and restore the normal timeout even on failure.
        db.busy_timeout(Duration::ZERO)?;
        let result = (|| -> Result<()> {
            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            if Self::disk_id(&tx)? != expected {
                return Err(meter_unavailable());
            }
            // A plain INSERT cannot replace an existing receipt. The exact
            // DELETE verifies the inserted values. Reject trigger side effects
            // (including a restored probe) before committing either change.
            let nonce = crate::identifiers::random_hex::<16>();
            let values = params![i64::MAX, 1, nonce, r#"{"probe":true}"#];
            let before = tx.total_changes();
            if tx.execute(
                "INSERT INTO deliveries(hold,payer,nonce,payload) VALUES(?,?,?,?)",
                values,
            )? != 1
                || tx.execute(
                    "DELETE FROM deliveries WHERE hold=? AND payer=? AND nonce=? AND payload=?",
                    values,
                )? != 1
                || tx.total_changes().checked_sub(before) != Some(2)
            {
                return Err(meter_unavailable());
            }
            tx.commit()?;
            Ok(())
        })();
        db.busy_timeout(METER_BUSY_TIMEOUT)?;
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fallback_checks_each_volume_and_never_acknowledges_a_real_receipt() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::open(&dir.path().join("site.db"))?;
        let rescue_before = {
            let disk = journal.disk.lock().unwrap();
            disk.connection.execute_batch(
                "INSERT INTO deliveries VALUES(7,1,'saved','original');
                 CREATE TEMP TRIGGER ignore_probe BEFORE INSERT ON deliveries
                 BEGIN SELECT RAISE(IGNORE); END;",
            )?;
            disk.rescue.total_changes()
        };
        journal.probe_fallback().await?;
        {
            let disk = journal.disk.lock().unwrap();
            assert_eq!(disk.rescue.total_changes(), rescue_before + 2);
            disk.rescue.execute_batch(
                "CREATE TEMP TRIGGER change_probe AFTER INSERT ON deliveries
                 BEGIN UPDATE deliveries SET payload='changed' WHERE hold=NEW.hold; END;",
            )?;
        }
        assert_eq!(
            journal.probe_fallback().await.unwrap_err().0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        {
            let disk = journal.disk.lock().unwrap();
            disk.rescue.execute_batch(
                "DROP TRIGGER change_probe;
                 CREATE TEMP TRIGGER undo_cleanup AFTER DELETE ON deliveries
                 BEGIN INSERT INTO deliveries VALUES(OLD.hold,OLD.payer,OLD.nonce,OLD.payload); END;",
            )?;
        }
        assert_eq!(
            journal.probe_fallback().await.unwrap_err().0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        {
            let disk = journal.disk.lock().unwrap();
            disk.rescue
                .execute_batch("DROP TRIGGER undo_cleanup; UPDATE journal SET id='other'")?;
        }
        assert_eq!(
            journal.probe_fallback().await.unwrap_err().0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        journal.unavailable.store(true, Ordering::Release);
        journal
            .disk
            .lock()
            .unwrap()
            .connection
            .execute_batch("DROP TRIGGER ignore_probe")?;
        journal.probe_fallback().await?;
        assert!(journal.unavailable.load(Ordering::Acquire));
        let disk = journal.disk.lock().unwrap();
        let read = |db: &rusqlite::Connection| {
            db.query_row("SELECT count(*),min(payload) FROM deliveries", [], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
            })
        };
        assert_eq!(read(&disk.connection)?, (1, Some("original".into())));
        assert_eq!(read(&disk.rescue)?, (0, None));
        Ok(())
    }
}
