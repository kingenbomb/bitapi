//! A durable handoff, never a second ledger. Only frozen usage can be
//! replayed. Interrupted stream observations are kept separately for review.
use super::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

mod probe;
mod progress;
mod remote;
pub(crate) use remote::Remote;

const METER_BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

#[derive(PartialEq)]
struct Event {
    hold: i64,
    payer: i64,
    nonce: String,
    payload: String,
}

// A frozen amount and its factors can each cross a JSON/SQL float
// conversion. Allow the last few binary rounding bits, never a zero debit
// in place of a positive one. Don't reprice using today's rules.
fn same_amount(a: f64, b: f64) -> bool {
    a.is_finite()
        && b.is_finite()
        && (a == b || a > 0. && b > 0. && a.to_bits().abs_diff(b.to_bits()) <= 4)
}

impl Event {
    fn checked_log(payload: &str) -> Result<Value> {
        let log: Value =
            serde_json::from_str(payload).map_err(|_| Error::conflict("计量凭据无法解析"))?;
        let snap = &log["pricing_snapshot"];
        let invalid = || Error::conflict("计量凭据的金额或用量不一致，请核对原始记录");
        let amount = |v: &Value| v.as_f64().filter(|&n| n >= 0.).ok_or_else(invalid);
        let tokens = |v: &Value| v.as_i64().filter(|&n| n >= 0).ok_or_else(invalid);
        let mut context = tokens(&log["input_tokens"])?;
        tokens(&log["output_tokens"])?;
        for key in ["cache_read_tokens", "cache_write_tokens"] {
            if !snap[key].is_null() {
                context = context.saturating_add(tokens(&snap[key])?);
            }
        }
        if snap["total_ctx"] != context
            || tokens(&snap["units"])? == 0
            || !same_amount(
                amount(&log["cost"])? * amount(&snap["rate_multiplier"])?,
                amount(&log["actual_cost"])?,
            )
        {
            return Err(invalid());
        }
        Ok(log)
    }
}

pub(crate) struct Journal {
    pub(super) id: String,
    pub(super) rescue_id: String,
    remote: Option<Remote>,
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
    rescue: rusqlite::Connection,
    rescued: BTreeSet<i64>,
    progress: BTreeSet<String>,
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

    pub(super) fn accepted(self, c: &Connection, settled: bool) -> Option<Self> {
        let event = self.event.as_ref().expect("unconfirmed delivery");
        if (!settled || self.journal.waiting_for(event.payer))
            && let Err(e) = self.journal.check_handoff(c, event)
        {
            // Keep the original receipt when the write outcome is ambiguous.
            eprintln!(
                "bit-api: unconfirmed primary meter for hold {}: {e}",
                event.hold
            );
            return None;
        }
        Some(self)
    }

    // The primary has committed and its booking permit must already be free.
    // Waiting on the local FULL-sync writer here cannot hold up admission.
    pub(super) async fn acknowledge(delivery: Option<Self>) {
        if let Some(delivery) = delivery
            && let Err(e) = tokio::task::spawn_blocking(move || delivery.confirm()).await
        {
            // Dropping an unconfirmed delivery keeps it for recovery.
            eprintln!("bit-api: local meter acknowledgement interrupted: {e}");
        }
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
    #[cfg(test)]
    pub(crate) fn open(primary: &Path) -> Result<Arc<Self>> {
        Self::open_pair(primary, primary)
    }

    #[cfg(test)]
    pub(crate) fn open_pair(primary: &Path, reserve: &Path) -> Result<Arc<Self>> {
        Self::open_target(primary, reserve, None)
    }

    pub(crate) fn open_target(
        primary: &Path,
        reserve: &Path,
        remote: Option<Remote>,
    ) -> Result<Arc<Self>> {
        // Read both sets before handing either off. A write error can leave
        // identical copies on both volumes, never choose between conflicts.
        let mut events = BTreeMap::new();
        let (rescue_id, rescue) = Self::open_disk(reserve, ".meter-rescue.sqlite3", &mut events)?;
        let rescued = events.keys().copied().collect();
        let (id, connection) = Self::open_disk(primary, ".meter.sqlite3", &mut events)?;
        if id == rescue_id {
            return Err(Error::conflict("计量库与应急库不能使用同一份文件"));
        }
        let progress = progress::nonces(&connection, &rescue)?;
        let waiting = events
            .into_values()
            .map(|event| {
                (
                    (event.payer, event.hold),
                    Pending {
                        event: Arc::new(event),
                        retrying: false,
                    },
                )
            })
            .collect();
        Ok(Arc::new(Self {
            id,
            rescue_id,
            remote,
            disk: Mutex::new(Local {
                connection,
                rescue,
                rescued,
                progress,
                unsaved: BTreeMap::new(),
            }),
            waiting: Mutex::new(waiting),
            unavailable: AtomicBool::new(false),
        }))
    }

    fn open_disk(
        base: &Path,
        suffix: &str,
        events: &mut BTreeMap<i64, Event>,
    ) -> Result<(String, rusqlite::Connection)> {
        let mut name = base.as_os_str().to_owned();
        name.push(suffix);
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
        disk.busy_timeout(METER_BUSY_TIMEOUT)?;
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
        let id = Self::disk_id(&tx)?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS meter_progress(
                hold INTEGER NOT NULL,payer INTEGER NOT NULL,nonce TEXT NOT NULL,
                seq INTEGER NOT NULL,payload TEXT NOT NULL,PRIMARY KEY(hold,payer,nonce));",
        )?;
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
                if let Some(original) = events.get(&event.hold) {
                    if original != &event {
                        return Err(Error::conflict("计量库与应急库的凭据冲突，请核对原数据卷"));
                    }
                } else {
                    events.insert(event.hold, event);
                }
            }
        }
        tx.commit()?;
        Ok((id, disk))
    }

    fn disk_id(c: &rusqlite::Connection) -> Result<String> {
        let (count, id) = c.query_row("SELECT count(*),min(id) FROM journal", [], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
        })?;
        id.filter(|id| count == 1 && !id.trim().is_empty())
            .ok_or_else(|| Error::conflict("计量文件标识缺失或不唯一"))
    }

    pub(super) fn matches(&self, quote: &Value) -> bool {
        quote["journal_id"] == self.id
            && (quote["rescue_id"].is_null() || quote["rescue_id"] == self.rescue_id)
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
            && (!self.matches(quote)
                || quote["meter_id"] != p.event.nonce
                || h["payload"] != p.event.payload)
        {
            return Err(Error::conflict(
                "待结算记录与本地计量凭据不一致，请人工核对",
            ));
        }
        drop(waiting);
        // The primary may be the only remaining copy after a successful ACK.
        if h["state"] == "pending" && quote["meter_id"].is_string() {
            Event::checked_log(text(&h["payload"]))?;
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

    fn frozen(ticket: &Ticket, payload: String) -> Arc<Event> {
        Arc::new(Event {
            hold: ticket.id,
            payer: ticket.uid,
            nonce: ticket.meter_id.clone(),
            payload,
        })
    }

    #[cfg(test)]
    pub(super) fn stage(self: &Arc<Self>, ticket: &Ticket, payload: String) -> Delivery {
        self.stage_local(Self::frozen(ticket, payload)).0
    }

    fn stage_local(self: &Arc<Self>, event: Arc<Event>) -> (Delivery, bool) {
        let mut durable = true;
        let mut disk = self.disk.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = Self::store(&disk.connection, &event) {
            // Already dispatched. Still try the primary ledger, and stop
            // admitting new calls until local storage is writable again.
            self.unavailable.store(true, Ordering::Release);
            match Self::store(&disk.rescue, &event) {
                Ok(()) => {
                    disk.rescued.insert(event.hold);
                }
                Err(err) => {
                    durable = false;
                    disk.unsaved
                        .insert((event.payer, event.hold), event.clone());
                    eprintln!(
                        "bit-api: emergency meter write failed for hold {}: {err}",
                        event.hold
                    );
                }
            }
            eprintln!(
                "bit-api: local meter write failed for hold {}: {e}",
                event.hold
            );
        }
        (
            Delivery {
                journal: self.clone(),
                event: Some(event),
            },
            durable,
        )
    }

    fn store(c: &rusqlite::Connection, event: &Event) -> Result<()> {
        if c.execute(
            "INSERT INTO deliveries(hold,payer,nonce,payload) VALUES(?,?,?,?)
            ON CONFLICT(hold) DO UPDATE SET nonce=excluded.nonce
            WHERE payer=excluded.payer AND nonce=excluded.nonce AND payload=excluded.payload",
            params![event.hold, event.payer, event.nonce, event.payload],
        )? != 1
        {
            return Err(Error::conflict("离线计量凭据不一致"));
        }
        Ok(())
    }

    fn ack(&self, event: &Event) -> Result<()> {
        let mut disk = self.disk.lock().map_err(|_| Error::internal())?;
        let remove = |c: &rusqlite::Connection| -> Result<()> {
            let removed = c.execute(
                "DELETE FROM deliveries WHERE hold=? AND payer=? AND nonce=? AND payload=?",
                params![event.hold, event.payer, event.nonce, event.payload],
            )?;
            // A repeated ACK is harmless only if the original key is vacant.
            if removed == 0
                && c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM deliveries WHERE hold=? OR nonce=?)",
                    params![event.hold, event.nonce],
                    |row| row.get::<_, bool>(0),
                )?
            {
                return Err(Error::conflict("本地计量凭据已变化，拒绝确认"));
            }
            Ok(())
        };
        remove(&disk.connection)?;
        if disk.rescued.contains(&event.hold) {
            remove(&disk.rescue)?;
            disk.rescued.remove(&event.hold);
        }
        if disk.progress.contains(&event.nonce) {
            disk.clear_progress(event.hold, event.payer, &event.nonce, i64::MAX);
        }
        disk.unsaved.remove(&(event.payer, event.hold));
        drop(disk);
        let mut waiting = self.waiting.lock().map_err(|_| Error::internal())?;
        let key = (event.payer, event.hold);
        if waiting.get(&key).is_some_and(|p| p.event.as_ref() != event) {
            return Err(Error::conflict("待交接计量凭据已变化，拒绝确认"));
        }
        waiting.remove(&key);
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
                rescue,
                rescued,
                unsaved,
                ..
            } = &mut *disk;
            let save = |db: &mut rusqlite::Connection, id: &str| -> Result<()> {
                let tx = db.transaction()?;
                if Self::disk_id(&tx)? != id {
                    return Err(Error::conflict("计量文件标识不一致"));
                }
                if unsaved.is_empty() {
                    tx.execute("INSERT INTO deliveries VALUES(0,0,'','')", [])?;
                    tx.execute("DELETE FROM deliveries WHERE hold=0", [])?;
                }
                for event in unsaved.values() {
                    Self::store(&tx, event)?;
                }
                tx.commit()?;
                Ok(())
            };
            if let Err(e) = save(connection, &self.id) {
                if !unsaved.is_empty() && save(rescue, &self.rescue_id).is_ok() {
                    rescued.extend(unsaved.values().map(|e| e.hold));
                    unsaved.clear();
                }
                return Err(e);
            }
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
            if let Err(e) = self
                .handoff(c, &event, false)
                .and_then(|_| self.ack(&event))
            {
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

    fn load_hold(&self, c: &Connection, event: &Event, log: &Value) -> Result<Value> {
        let h = one(c, "SELECT * FROM wallet_holds WHERE id=?", [event.hold])?;
        let quote = decode(&h["quote"], Value::Null);
        if h["user_id"] != event.payer
            || !self.matches(&quote)
            || event.nonce.is_empty()
            || quote["meter_id"] != event.nonce
        {
            return Err(Error::conflict("离线计量与原预占标识不一致"));
        }
        validate_meter(&h, &quote, log)?;
        Ok(h)
    }

    fn pending(c: &Connection, h: &Value, event: &Event, log: &Value) -> Result<bool> {
        if h["state"] == "settled" && !h["usage_id"].is_null() {
            Self::check_settled(c, h, log)?;
            return Ok(false);
        }
        if h["state"] == "pending"
            && h["released_at"].is_null()
            && h["usage_id"].is_null()
            && h["payload"] == event.payload
        {
            return Ok(true);
        }
        Err(Error::conflict("原预占与待交接的计量凭据不一致"))
    }

    fn check_handoff(&self, c: &Connection, event: &Event) -> Result<()> {
        if !c.is_autocommit() {
            return Err(Error::internal());
        }
        let log = Event::checked_log(&event.payload)?;
        read_snapshot(c, |tx| {
            let h = self.load_hold(tx, event, &log)?;
            Self::pending(tx, &h, event, &log).map(|_| ())
        })
    }

    fn handoff(&self, c: &Connection, event: &Event, remote: bool) -> Result<()> {
        let log = Event::checked_log(&event.payload)?;
        let pending = write(c, |tx| {
            let h = self.load_hold(tx, event, &log)?;
            if h["state"] != "held" {
                return Self::pending(tx, &h, event, &log);
            }
            let changed = if remote {
                let mut v = decode(&h["quote"], Value::Null);
                if v["meter_missing"] != 1 || !remote_wait(&v) {
                    return Err(Error::conflict("远程凭据不能接管在途请求"));
                }
                v["remote_recovered"] = json!(1);
                v.as_object_mut().unwrap().remove("remote_conflict");
                tx.execute("UPDATE wallet_holds SET state='pending',payload=?,quote=? WHERE id=? AND quote=? AND state='held'
                    AND released_at IS NULL AND payload IS NULL AND usage_id IS NULL AND settled_at IS NULL",
                    params![event.payload,v.to_string(),event.hold,text(&h["quote"])])?
            } else {
                tx.execute("UPDATE wallet_holds SET state='pending',payload=? WHERE id=? AND state='held'
                    AND released_at IS NULL AND payload IS NULL AND usage_id IS NULL AND settled_at IS NULL",
                    params![event.payload,event.hold])?
            };
            if changed != 1 {
                return Err(Error::conflict("原预占不可恢复"));
            }
            // A row count alone cannot prove what an UPDATE trigger stored.
            let stored = self.load_hold(tx, event, &log)?;
            Self::pending(tx, &stored, event, &log)
        })?;
        // A failed debit can be handed off to primary recovery only when
        // that database still has our exact event or its committed result.
        if pending && let Err(e) = retry(c, event.hold, 0) {
            self.check_handoff(c, event)?;
            eprintln!(
                "bit-api: recovered meter pending settlement for hold {}: {e}",
                event.hold
            );
        }
        Ok(())
    }

    fn check_settled(c: &Connection, h: &Value, log: &Value) -> Result<()> {
        let row = one(
            c,
            usage_id_sql!(
                "SELECT model,api_key_id,billing_mode,input_tokens,output_tokens,cost,actual_cost,pricing_snapshot
                 FROM usage_logs WHERE id=?1 AND user_id=?2 AND (",
                ")=?3"
            ),
            params![int(&h["usage_id"]), int(&h["user_id"]), text(&h["request_id"])],
        )?;
        let stored = decode(&row["pricing_snapshot"], Value::Null);
        // Cache-switch subsidies are applied inside the debit transaction,
        // after the receipt is frozen. Compare the original rated amount.
        let actual = row["actual_cost"].as_f64().unwrap_or(-1.);
        let before = stored["before_subsidy_cost"].as_f64().unwrap_or(actual);
        if row.is_null()
            || [
                "model",
                "api_key_id",
                "billing_mode",
                "input_tokens",
                "output_tokens",
            ]
            .iter()
            .any(|k| row[*k] != log[*k])
            || !same_amount(row["cost"].as_f64().unwrap_or(-1.), num(&log["cost"]))
            || !same_amount(before, num(&log["actual_cost"]))
            || !same_amount(before, actual + num(&stored["cache_switch_subsidy"]))
            || [
                "units",
                "total_ctx",
                "cache_read_tokens",
                "cache_write_tokens",
                "cache_write_5m_tokens",
                "cache_write_1h_tokens",
                "cache_write_30m_tokens",
                "cache_write_12h_tokens",
                "image_input_tokens",
                "image_cache_read_tokens",
                "separate_reasoning_tokens",
            ]
            .iter()
            .any(|k| stored[*k] != log["pricing_snapshot"][*k])
        {
            return Err(Error::conflict(
                "已结算记录与恢复的计量凭据不一致，请人工核对",
            ));
        }
        Ok(())
    }

    pub(crate) fn release_interrupted(&self, c: &Connection) -> Result<()> {
        self.recover(c)?;
        let mut progress = self.interrupted_progress()?;
        write(c, |tx| {
            for h in rows(
                tx,
                "SELECT id,user_id,request_id,quote,usage_id,settled_at,payload IS NOT NULL AS has_payload
                 FROM wallet_holds WHERE state='held' AND released_at IS NULL",
                [],
            )? {
                let mut quote = decode(&h["quote"], Value::Null);
                let tagged = [
                    "meter_id",
                    "journal_id",
                    "rescue_id",
                    "meter_missing",
                    "lookup",
                    "native_progress",
                ]
                .iter()
                .any(|field| quote.get(*field).is_some());
                if !h["usage_id"].is_null() || !h["settled_at"].is_null() || h["has_payload"] == 1 {
                    return Err(Error::conflict("在途预占已有异常结算数据，请核对原始记录"));
                }
                if !quote.is_object()
                    || tagged && (text(&quote["meter_id"]).is_empty() || !self.matches(&quote))
                {
                    return Err(Error::conflict(
                        "计量文件与在途预占不匹配，拒绝释放，请核对原数据卷",
                    ));
                }
                // An interrupted gateway call may have consumed resources.
                // Never release or charge an estimate in place of a missing
                // receipt. Legacy holds without a meter retain their contract.
                if !tagged {
                    tx.execute("UPDATE wallet_holds SET state='released',released=reserved,released_at=?,release_reason='restart' WHERE id=? AND state='held' AND released_at IS NULL",params![now(),int(&h["id"])])?;
                } else {
                    if remote_wait(&quote) && !self.remote_enabled() {
                        eprintln!(
                            "bit-api: hold {} awaiting remote meter verification; restore the original BITAPI_METER_REMOTE_* configuration",
                            int(&h["id"])
                        );
                    }
                    let missing = quote["meter_missing"] == 1;
                    if !progress.merge(&h, &mut quote) && missing {
                        continue;
                    }
                    quote["meter_missing"] = json!(1);
                    if tx.execute(
                        "UPDATE wallet_holds SET quote=? WHERE id=? AND user_id=? AND request_id=?
                         AND quote=? AND state='held' AND released_at IS NULL AND payload IS NULL
                         AND usage_id IS NULL AND settled_at IS NULL",
                        params![
                            quote.to_string(),
                            int(&h["id"]),
                            int(&h["user_id"]),
                            text(&h["request_id"]),
                            text(&h["quote"])
                        ],
                    )? != 1 {
                        return Err(Error::conflict("在途预占已变化，拒绝覆盖计量参考"));
                    }
                    if !missing {
                        eprintln!(
                            "bit-api: interrupted hold {} requires usage reconciliation",
                            int(&h["id"])
                        );
                    }
                }
            }
            Ok(())
        })?;
        progress.acknowledge(self, c);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(dir: &Path) -> Result<(Connection, Arc<Journal>, Arc<Event>)> {
        let journal = Journal::open(&dir.join("site.db"))?;
        let mut c = Connection::open_in_memory()?;
        c.bind_meters(Some(journal.clone()));
        c.execute_batch(include_str!("../schema.sql"))?;
        #[cfg(feature = "indexed-usage")]
        c.execute_batch(crate::db::INDEXED_USAGE)?;
        c.execute_batch(
            "INSERT INTO users(email,password_hash,aff_code) VALUES('payer@example.org','mock','payer');
             INSERT INTO api_keys(user_id,key) VALUES(1,'fixture');",
        )?;
        write(&c, |tx| credit(tx, 1, 1., "admin", "fixture", json!({})))?;
        let quote = json!({"meter_id":"original","journal_id":journal.id,"rescue_id":journal.rescue_id,
            "price":{"billing_mode":"per_request","per_request_price":0.25},"multiplier":2});
        c.execute(
            "INSERT INTO wallet_holds(user_id,key_id,request_id,model,policy,quote,created_at,
                units,estimate,reserved,gift_reserved,key_reserved,state)
             VALUES(1,1,'receipt','local','balance',?,1,1,0.5,0.5,0,0.5,'held')",
            [quote.to_string()],
        )?;
        let event = Arc::new(Event {
            hold: 1,
            payer: 1,
            nonce: "original".into(),
            payload: json!({
                "user_id":1,"api_key_id":1,"model":"local","channel":"demo","stream":false,
                "input_tokens":100,"output_tokens":5,"cost":0.25,"actual_cost":0.5,
                "billing_mode":"per_request","token_source":"upstream",
                "pricing_snapshot":{"request_id":"receipt","policy":"balance","end_reason":"done",
                    "total_ctx":100,"units":1,"rate_multiplier":2,"ledger_key":"usage-v2:1:receipt"}
            })
            .to_string(),
        });
        Ok((c, journal, event))
    }

    fn stage(journal: &Arc<Journal>, event: &Arc<Event>) -> Result<Delivery> {
        Journal::store(&journal.disk.lock().unwrap().connection, event)?;
        Ok(Delivery {
            journal: journal.clone(),
            event: Some(event.clone()),
        })
    }

    fn snapshot(seq: i64, tokens: i64) -> Value {
        json!({
            "seq":seq, "request_id":"receipt", "account_id":7, "channel":"渠道 A",
            "phase":"partial", "response_id":"resp_123", "at":12,
            "usage":{"input_tokens":tokens,"output_tokens_details":{"reasoning_tokens":0}}
        })
    }

    fn progress_counts(journal: &Journal) -> Result<(i64, i64)> {
        let disk = journal.disk.lock().unwrap();
        let count = |c: &rusqlite::Connection| {
            c.query_row("SELECT count(*) FROM meter_progress", [], |r| r.get(0))
        };
        Ok((count(&disk.connection)?, count(&disk.rescue)?))
    }

    #[test]
    fn stream_progress_import_is_ordered_and_waits_for_commit_without_charging() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let (c, journal, _) = fixture(dir.path())?;
        let save = |seq, tokens| {
            journal.save_progress(1, 1, "original", seq, &snapshot(seq, tokens).to_string())
        };
        save(2, 120)?;
        save(2, 120)?;
        assert!(save(1, 900).is_err());
        assert!(save(2, 100).is_err());
        let busy = rusqlite::Connection::open(dir.path().join("site.db.meter.sqlite3"))?;
        busy.execute_batch("BEGIN IMMEDIATE")?;
        save(4, 0)?;
        {
            let disk = journal.disk.lock().unwrap();
            for c in [&disk.connection, &disk.rescue] {
                assert_eq!(
                    c.query_row("PRAGMA busy_timeout", [], |r| r.get::<_, i64>(0))?,
                    2000
                );
            }
        }
        let rescue = rusqlite::Connection::open(dir.path().join("site.db.meter-rescue.sqlite3"))?;
        rescue.execute_batch("BEGIN IMMEDIATE")?;
        assert!(save(5, 500).is_err());
        rescue.execute_batch("ROLLBACK")?;
        busy.execute_batch("ROLLBACK")?;
        std::thread::scope(|scope| {
            let writer = journal.disk.lock().unwrap();
            let (tx, rx) = std::sync::mpsc::channel();
            scope.spawn(move || {
                let _ = tx.send(save(5, 500).is_err());
            });
            let result = rx.recv_timeout(std::time::Duration::from_secs(1));
            drop(writer);
            assert_eq!(result, Ok(true));
        });
        c.execute(
            "UPDATE wallet_holds SET quote=json_set(quote,'$.native_progress',json(?))",
            [snapshot(3, 90).to_string()],
        )?;
        c.execute_batch(
            "CREATE TRIGGER block_copy BEFORE UPDATE ON wallet_holds
             BEGIN SELECT RAISE(ABORT,'primary unavailable'); END;",
        )?;
        let reopened = Journal::open(&dir.path().join("site.db"))?;
        assert!(!reopened.needs_recovery());
        assert!(reopened.release_interrupted(&c).is_err());
        assert_eq!(progress_counts(&reopened)?, (1, 1));
        c.execute_batch("DROP TRIGGER block_copy")?;
        reopened.release_interrupted(&c)?;
        reopened.release_interrupted(&c)?;
        let h = one(&c, "SELECT * FROM wallet_holds", [])?;
        let quote = decode(&h["quote"], Value::Null);
        assert_eq!(h["state"], "held");
        assert!(h["payload"].is_null());
        assert_eq!(quote["meter_missing"], 1);
        assert_eq!(quote["native_progress"], snapshot(4, 0));
        assert_eq!(progress_counts(&reopened)?, (0, 0));
        assert_eq!(scalar(&c, "SELECT count(*) FROM usage_logs", [])?, 0);
        assert_eq!(num(&funds(&c, 1)?["balance"]), 1.);
        Ok(())
    }

    #[test]
    fn stream_progress_preserves_conflicts_and_never_competes_with_final_usage() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let (c, journal, event) = fixture(dir.path())?;
        let save =
            |v: &Value| journal.save_progress(1, 1, "original", int(&v["seq"]), &v.to_string());
        let mut bad = snapshot(1, 98);
        bad["usage"]["text"] = json!("private");
        assert!(save(&bad).is_err());
        save(&snapshot(2, 98))?;
        let mut different = snapshot(3, 200);
        different["response_id"] = json!("resp_other");
        assert!(save(&different).is_err());
        journal.save_progress(1, 1, "other", 4, &snapshot(4, 999).to_string())?;
        c.execute(
            "UPDATE wallet_holds SET quote=json_set(quote,'$.native_progress',json(?))",
            [snapshot(2, 90).to_string()],
        )?;
        journal.release_interrupted(&c)?;
        let h = one(&c, "SELECT * FROM wallet_holds", [])?;
        let quote = decode(&h["quote"], Value::Null);
        assert_eq!(quote["native_progress"], snapshot(2, 90));
        assert_eq!(quote["meter_missing"], 1);
        assert_eq!(progress_counts(&journal)?, (2, 0));
        drop(stage(&journal, &event)?);
        let reopened = Journal::open(&dir.path().join("site.db"))?;
        reopened.release_interrupted(&c)?;
        assert_eq!(progress_counts(&reopened)?, (1, 0));
        // Simulate a volume coming back with a stale row after final ACK.
        reopened.save_progress(1, 1, "original", 3, &snapshot(3, 122).to_string())?;
        assert_eq!(progress_counts(&reopened)?, (2, 0));
        reopened.release_interrupted(&c)?;
        assert_eq!(progress_counts(&reopened)?, (1, 0));
        assert_eq!(
            reopened.disk.lock().unwrap().connection.query_row(
                "SELECT nonce FROM meter_progress",
                [],
                |r| r.get::<_, String>(0),
            )?,
            "other"
        );
        assert_eq!(scalar(&c, "SELECT count(*) FROM usage_logs", [])?, 1);
        assert_eq!(scalar(&c, "SELECT input_tokens FROM usage_logs", [])?, 100);
        assert_eq!(num(&funds(&c, 1)?["balance"]), 0.5);
        Ok(())
    }

    #[test]
    fn ignored_settlement_writes_roll_back_and_retry_the_original_meter_once() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let (c, journal, event) = fixture(dir.path())?;
        write(&c, |tx| {
            let ledger = credit(tx, 1, 0.25, "grant", "gift", json!({}))?;
            tx.execute(
                "INSERT INTO wallet_grants(user_id,amount,remaining,expires_at,reason,ledger_id)
                 VALUES(1,0.25,0.25,?,'test',?)",
                params![now() + 3600, ledger],
            )?;
            tx.execute("UPDATE wallet_holds SET gift_reserved=0.25 WHERE id=1", [])?;
            tx.execute(
                "INSERT INTO wallet_allocations(hold_id,grant_id,reserved) VALUES(1,1,0.25)",
                [],
            )?;
            Ok(())
        })?;
        c.execute(
            "UPDATE wallet_holds SET state='pending',payload=? WHERE id=1",
            [&event.payload],
        )?;
        let costs = || -> Result<_> {
            let f = funds(&c, 1)?;
            let key = one(&c, "SELECT used_quota FROM api_keys WHERE id=1", [])?;
            let gift = one(
                &c,
                "SELECT spent FROM wallet_allocations WHERE hold_id=1",
                [],
            )?;
            Ok((
                scalar(&c, "SELECT count(*) FROM usage_logs", [])?,
                scalar(
                    &c,
                    "SELECT count(*) FROM credit_ledger WHERE reason='usage'",
                    [],
                )?,
                num(&key["used_quota"]),
                num(&gift["spent"]),
                num(&f["balance"]),
                num(&f["gifts"]),
            ))
        };
        for statement in [
            "UPDATE ON wallet_grants",
            "UPDATE ON wallet_allocations",
            "INSERT ON usage_logs",
        ] {
            c.execute_batch(&format!(
                "CREATE TEMP TRIGGER ignore_write BEFORE {statement} BEGIN SELECT RAISE(IGNORE); END;"
            ))?;
            assert!(retry(&c, 1, 0).is_err(), "{statement}");
            c.execute_batch("DROP TRIGGER ignore_write")?;
            journal.check_handoff(&c, &event)?;
            assert_eq!(costs()?, (0, 0, 0., 0., 1.25, 0.25));
        }
        assert_eq!(retry(&c, 1, 0)?, retry(&c, 1, 1)?);
        journal.check_handoff(&c, &event)?;
        assert_eq!(costs()?, (1, 1, 0.5, 0.25, 0.75, 0.));
        Ok(())
    }

    #[test]
    fn failed_debit_keeps_the_original_until_the_primary_has_the_same_meter() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let (c, journal, event) = fixture(dir.path())?;
        let delivery = stage(&journal, &event)?;
        c.execute_batch(
            "CREATE TRIGGER change_meter AFTER UPDATE OF state ON wallet_holds
             WHEN NEW.state='pending' BEGIN
                UPDATE wallet_holds SET payload=json_set(NEW.payload,'$.actual_cost',0.05) WHERE id=NEW.id;
             END;",
        )?;
        c.execute(
            "UPDATE wallet_holds SET state='pending',payload=?",
            [&event.payload],
        )?;
        assert!(delivery.accepted(&c, false).is_none());
        assert!(journal.waiting_for(1));
        assert!(retry(&c, 1, 0).is_err());
        assert!(journal.recover(&c).is_err());
        c.execute("UPDATE wallet_holds SET state='held',payload=NULL", [])?;
        // The same fault during replay must roll back the handoff itself.
        assert!(journal.recover(&c).is_err());
        assert_eq!(
            scalar(
                &c,
                "SELECT count(*) FROM wallet_holds WHERE state='held'",
                []
            )?,
            1
        );
        assert_eq!(scalar(&c, "SELECT count(*) FROM usage_logs", [])?, 0);
        c.execute_batch(
            "DROP TRIGGER change_meter;
             CREATE TRIGGER fail_debit BEFORE INSERT ON usage_logs
             BEGIN SELECT RAISE(ABORT,'simulated debit failure'); END;",
        )?;
        // Once the primary owns the exact payload its retry path is safe.
        journal.recover(&c)?;
        assert!(!journal.waiting_for(1));
        assert_eq!(
            one(&c, "SELECT payload FROM wallet_holds", [])?["payload"],
            event.payload
        );
        c.execute_batch("DROP TRIGGER fail_debit")?;
        // Neither the operator nor the scheduler can charge an inconsistent
        // pending amount even after the local copy has been acknowledged.
        c.execute(
            "UPDATE wallet_holds SET payload=json_set(payload,'$.actual_cost',0.05)",
            [],
        )?;
        for actor in [0, 1] {
            assert_eq!(retry(&c, 1, actor).unwrap_err().0, StatusCode::CONFLICT);
        }
        c.execute("UPDATE wallet_holds SET payload=?", [&event.payload])?;
        assert_eq!(retry(&c, 1, 0)?, retry(&c, 1, 1)?);
        assert_eq!(
            scalar(
                &c,
                "SELECT count(*) FROM credit_ledger WHERE reason='usage'",
                []
            )?,
            1
        );
        assert_eq!(num(&funds(&c, 1)?["balance"]), 0.5);
        Ok(())
    }

    #[test]
    fn partial_lookup_proof_cannot_be_released_as_a_legacy_hold() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let (c, journal, _) = fixture(dir.path())?;
        c.execute(
            "UPDATE wallet_holds SET quote=?",
            [json!({"lookup":{"meter_id":"original"}}).to_string()],
        )?;
        assert_eq!(
            journal.release_interrupted(&c).unwrap_err().0,
            StatusCode::CONFLICT
        );
        assert_eq!(
            scalar(
                &c,
                "SELECT count(*) FROM wallet_holds WHERE state='held' AND released_at IS NULL",
                []
            )?,
            1
        );
        Ok(())
    }

    #[test]
    fn damaged_local_meter_is_not_promoted_or_discarded() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let (c, journal, mut event) = fixture(dir.path())?;
        let mut log = Event::checked_log(&event.payload)?;
        log["actual_cost"] = json!(0.05);
        Arc::get_mut(&mut event).unwrap().payload = log.to_string();
        drop(stage(&journal, &event)?);
        assert!(journal.release_interrupted(&c).is_err());
        assert!(journal.waiting_for(1));
        assert_eq!(scalar(&c, "SELECT count(*) FROM usage_logs", [])?, 0);
        assert_eq!(num(&funds(&c, 1)?["balance"]), 1.);
        assert!(Journal::open(&dir.path().join("site.db"))?.waiting_for(1));
        Ok(())
    }

    #[test]
    fn late_meter_must_match_the_settled_usage_even_without_manual_review() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let (c, journal, mut event) = fixture(dir.path())?;
        drop(stage(&journal, &event)?);
        journal.recover(&c)?;
        let mut log = Event::checked_log(&event.payload)?;
        log["pricing_snapshot"]["cache_read_tokens"] = json!(40);
        log["pricing_snapshot"]["total_ctx"] = json!(140);
        Arc::get_mut(&mut event).unwrap().payload = log.to_string();
        drop(stage(&journal, &event)?);
        assert!(journal.recover(&c).is_err());
        assert!(journal.waiting_for(1));
        assert_eq!(scalar(&c, "SELECT count(*) FROM usage_logs", [])?, 1);
        assert_eq!(num(&funds(&c, 1)?["balance"]), 0.5);
        Ok(())
    }
}
