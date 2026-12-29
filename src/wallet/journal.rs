//! A durable handoff, never a second ledger. Only frozen usage, never
//! prompts, completions or credentials, crosses this boundary.
use super::*;
use std::{
    collections::BTreeMap,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

struct Event {
    hold: i64,
    payer: i64,
    nonce: String,
    payload: String,
}

pub(crate) struct Journal {
    pub(super) id: String,
    disk: Mutex<Local>,
    waiting: Mutex<BTreeMap<(i64, i64), Pending>>,
    unavailable: AtomicBool,
}

// Block further spending from the first failed primary write. The active
// worker still owns its one immediate retry until it drops the delivery.
struct Pending {
    event: Arc<Event>,
    retrying: bool,
}

struct Local {
    connection: rusqlite::Connection,
    // A local write can fail while its primary handoff is still running.
    // Track it immediately so repair cannot miss the in-flight entry.
    unsaved: BTreeMap<(i64, i64), Arc<Event>>,
}

pub(super) struct Delivery {
    journal: Arc<Journal>,
    event: Option<Arc<Event>>,
}

impl Delivery {
    pub(super) fn payload(&self) -> &str {
        &self.event.as_ref().expect("unconfirmed delivery").payload
    }

    pub(super) fn retrying(&self) {
        let event = self.event.as_ref().expect("unconfirmed delivery");
        self.journal.retain(event.clone(), true);
    }

    pub(super) fn confirm(mut self) {
        let event = self.event.as_ref().expect("unconfirmed delivery");
        match self.journal.ack(event) {
            Ok(()) => self.event = None,
            Err(e) => eprintln!(
                "bit-api: meter receipt cleanup failed for hold {}: {e}",
                event.hold
            ),
        }
    }
}

impl Drop for Delivery {
    fn drop(&mut self) {
        if let Some(event) = self.event.take() {
            // Includes failure to obtain a primary connection and cancellation
            // before the blocking closure even starts.
            eprintln!(
                "bit-api: retaining meter for hold {} for recovery",
                event.hold
            );
            self.journal.retain(event, false);
        }
    }
}

impl Journal {
    pub(crate) fn open(primary: &Path) -> Result<Arc<Self>> {
        let mut name = primary.as_os_str().to_owned();
        name.push(".meter.sqlite3");
        let path = std::path::PathBuf::from(name);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(&path)
                .map_err(|_| Error::internal())?;
        }
        let mut disk = rusqlite::Connection::open(path)?;
        disk.busy_timeout(std::time::Duration::from_secs(2))?;
        disk.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;")?;
        let tx = disk.transaction()?;
        let empty = tx.query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table'",
            [],
            |r| r.get::<_, i64>(0),
        )? == 0;
        if empty {
            tx.execute_batch(
                "CREATE TABLE journal(id TEXT NOT NULL);
                CREATE TABLE deliveries(hold INTEGER PRIMARY KEY,payer INTEGER NOT NULL,
                    nonce TEXT UNIQUE NOT NULL,payload TEXT NOT NULL);",
            )?;
            tx.execute("INSERT INTO journal VALUES(?)", [auth::random_hex::<16>()])?;
        }
        let id = tx.query_row("SELECT id FROM journal", [], |r| r.get::<_, String>(0))?;
        let mut waiting = BTreeMap::new();
        {
            let mut stmt = tx.prepare("SELECT hold,payer,nonce,payload FROM deliveries")?;
            let mut rows = stmt.query([])?;
            while let Some(r) = rows.next()? {
                let event = Event {
                    hold: r.get(0)?,
                    payer: r.get(1)?,
                    nonce: r.get(2)?,
                    payload: r.get(3)?,
                };
                waiting.insert(
                    (event.payer, event.hold),
                    Pending {
                        event: Arc::new(event),
                        retrying: false,
                    },
                );
            }
        }
        tx.commit()?;
        Ok(Arc::new(Self {
            id,
            disk: Mutex::new(Local {
                connection: disk,
                unsaved: BTreeMap::new(),
            }),
            waiting: Mutex::new(waiting),
            unavailable: AtomicBool::new(false),
        }))
    }

    fn retain(&self, event: Arc<Event>, retrying: bool) {
        self.waiting
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert((event.payer, event.hold), Pending { event, retrying });
    }

    pub(super) fn check_pending(&self, h: &Value, quote: &Value) -> Result<()> {
        let waiting = self.waiting.lock().map_err(|_| Error::internal())?;
        if let Some(p) = waiting.get(&(int(&h["user_id"]), int(&h["id"])))
            && (quote["journal_id"] != self.id
                || quote["meter_id"] != p.event.nonce
                || h["payload"] != p.event.payload)
        {
            return Err(Error::conflict(
                "待结算记录与本地计量凭据不一致，请人工核对",
            ));
        }
        Ok(())
    }

    pub(super) fn waiting_for(&self, uid: i64) -> bool {
        !self
            .waiting
            .lock()
            .is_ok_and(|entries| entries.range((uid, 0)..=(uid, i64::MAX)).next().is_none())
    }

    pub(super) fn ensure_ready(&self, uid: i64) -> Result<()> {
        if self.unavailable.load(Ordering::Acquire) || self.waiting_for(uid) {
            return Err(Error::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "有计量等待安全入账，请稍后重试".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn stage(self: &Arc<Self>, ticket: &Ticket, payload: String) -> Delivery {
        let event = Arc::new(Event {
            hold: ticket.id,
            payer: ticket.uid,
            nonce: ticket.meter_id.clone(),
            payload,
        });
        let mut disk = self.disk.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = disk.connection.execute(
            "INSERT INTO deliveries(hold,payer,nonce,payload) VALUES(?,?,?,?)",
            params![event.hold, event.payer, event.nonce, event.payload],
        ) {
            // Already dispatched. Still try the primary ledger, and stop
            // admitting new calls until local storage is writable again.
            disk.unsaved
                .insert((event.payer, event.hold), event.clone());
            self.unavailable.store(true, Ordering::Release);
            eprintln!(
                "bit-api: local meter write failed for hold {}: {e}",
                event.hold
            );
        }
        Delivery {
            journal: self.clone(),
            event: Some(event),
        }
    }

    fn ack(&self, event: &Event) -> Result<()> {
        let mut disk = self.disk.lock().map_err(|_| Error::internal())?;
        disk.connection.execute(
            "DELETE FROM deliveries WHERE hold=? AND payer=? AND nonce=? AND payload=?",
            params![event.hold, event.payer, event.nonce, event.payload],
        )?;
        disk.unsaved.remove(&(event.payer, event.hold));
        drop(disk);
        self.waiting
            .lock()
            .map_err(|_| Error::internal())?
            .remove(&(event.payer, event.hold));
        Ok(())
    }

    pub(crate) fn needs_recovery(&self) -> bool {
        self.unavailable.load(Ordering::Acquire) || !self.waiting.lock().is_ok_and(|m| m.is_empty())
    }

    // Re-open admission only after verifying that a fresh write can commit.
    // Preserve any in-memory fallback even when the primary is still down.
    pub(crate) fn repair(&self) -> Result<()> {
        if self.unavailable.load(Ordering::Acquire) {
            let mut disk = self.disk.lock().map_err(|_| Error::internal())?;
            let Local {
                connection,
                unsaved,
            } = &mut *disk;
            let tx = connection.transaction()?;
            if tx.query_row("SELECT id FROM journal", [], |r| r.get::<_, String>(0))? != self.id {
                return Err(Error::conflict("计量文件标识不一致"));
            }
            if unsaved.is_empty() {
                // The primary can ACK before repair. Exercise the actual
                // delivery table even when there is no longer a backlog.
                tx.execute("INSERT INTO deliveries VALUES(0,0,'','')", [])?;
                tx.execute("DELETE FROM deliveries WHERE hold=0", [])?;
            }
            for event in unsaved.values() {
                if tx.execute("INSERT INTO deliveries(hold,payer,nonce,payload) VALUES(?,?,?,?)
                    ON CONFLICT(hold) DO UPDATE SET nonce=excluded.nonce
                    WHERE payer=excluded.payer AND nonce=excluded.nonce AND payload=excluded.payload",
                    params![event.hold,event.payer,event.nonce,event.payload])? != 1 {
                    return Err(Error::conflict("离线计量凭据不一致"));
                }
            }
            tx.commit()?;
            unsaved.clear();
            self.unavailable.store(false, Ordering::Release);
        }
        Ok(())
    }

    pub(crate) fn recover(&self, c: &Connection) -> Result<()> {
        let entries: Vec<_> = self
            .waiting
            .lock()
            .map_err(|_| Error::internal())?
            .values()
            .filter(|entry| !entry.retrying)
            .map(|entry| entry.event.clone())
            .collect();
        let mut failure = None;
        for event in entries {
            if let Err(e) = self.handoff(c, &event).and_then(|_| self.ack(&event)) {
                eprintln!(
                    "bit-api: meter recovery failed for hold {}: {e}",
                    event.hold
                );
                failure = Some(e);
                continue;
            }
        }
        failure.map_or(Ok(()), Err)
    }

    fn handoff(&self, c: &Connection, event: &Event) -> Result<()> {
        let log = decode(&Value::String(event.payload.clone()), Value::Null);
        let pending = write(c, |tx| {
            let h = one(tx, "SELECT * FROM wallet_holds WHERE id=?", [event.hold])?;
            let quote = decode(&h["quote"], Value::Null);
            if h["user_id"] != event.payer
                || quote["journal_id"] != self.id
                || event.nonce.is_empty()
                || quote["meter_id"] != event.nonce
            {
                return Err(Error::conflict("离线计量与原预占标识不一致"));
            }
            validate_meter(&h, &quote, &log)?;
            if h["state"] == "settled" && !h["usage_id"].is_null() {
                return Ok(false);
            }
            if h["state"] == "pending"
                && h["released_at"].is_null()
                && h["payload"] == event.payload
            {
                return Ok(true);
            }
            if tx.execute("UPDATE wallet_holds SET state='pending',payload=? WHERE id=? AND state='held' AND released_at IS NULL AND payload IS NULL",
                params![event.payload,event.hold])? != 1 {
                return Err(Error::conflict("原预占不可恢复"));
            }
            Ok(true)
        })?;
        // A failure at this point leaves a protected, durable primary pending
        // event. The ordinary operator/maintenance retry path owns it.
        if pending && let Err(e) = retry(c, event.hold, 0) {
            eprintln!(
                "bit-api: recovered meter pending settlement for hold {}: {e}",
                event.hold
            );
        }
        Ok(())
    }

    pub(crate) fn release_interrupted(&self, c: &Connection) -> Result<()> {
        self.recover(c)?;
        write(c, |tx| {
            for h in rows(
                tx,
                "SELECT quote FROM wallet_holds WHERE state='held' AND released_at IS NULL",
                [],
            )? {
                let quote = decode(&h["quote"], Value::Null);
                if !quote.is_object()
                    || !quote["meter_id"].is_null() && quote["journal_id"] != self.id
                {
                    return Err(Error::conflict(
                        "计量文件与在途预占不匹配，拒绝释放，请核对原数据卷",
                    ));
                }
            }
            tx.execute("UPDATE wallet_holds SET state='released',released=reserved,released_at=?,release_reason='restart' WHERE state='held' AND released_at IS NULL",[now()])?;
            Ok(())
        })
    }
}
