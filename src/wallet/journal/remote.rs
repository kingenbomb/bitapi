//! Independent receipt storage, never an independent ledger. Network I/O
//! runs outside both SQLite locks and primary database transactions.
use super::*;
use futures_util::{StreamExt, stream};
use std::time::Duration;

mod client;

pub(crate) struct Remote {
    client: client::Client,
    uploads: tokio::sync::Semaphore,
}

impl Remote {
    pub(super) async fn probe(&self, journal: &str) -> Result<()> {
        self.client.probe(journal).await
    }

    pub(crate) fn from_env() -> anyhow::Result<Option<Self>> {
        Ok(client::Client::from_env()?.map(|client| Self {
            client,
            uploads: tokio::sync::Semaphore::new(8),
        }))
    }
}

// The two cursors advance independently. A corrupt object must not starve
// later receipts, or holds for which the remote store has no receipt.
#[derive(Default)]
struct Sweep {
    after: String,
    hold: i64,
    unsaved: Option<(i64, i64)>,
    uploaded: BTreeSet<String>,
}

impl Journal {
    pub(crate) fn remote_enabled(&self) -> bool {
        self.remote.is_some()
    }

    async fn upload(&self, remote: &Remote, event: &Event) -> Result<()> {
        // Leave room for recovery reads and conditional acknowledgements.
        let _slot = tokio::time::timeout(Duration::from_secs(2), remote.uploads.acquire())
            .await
            .map_err(|_| Error::upstream("远程计量写入繁忙"))?
            .map_err(|_| Error::internal())?;
        // Retain the exact serialized log. Decoding and re-encoding monetary
        // fields here would break identity checks against a local copy.
        let sealed = json!({
            "version":1,"journal":self.id,"rescue":self.rescue_id,
            "nonce": event.nonce,"hold": event.hold,"payer": event.payer,
            "payload":event.payload,
        })
        .to_string();
        remote.client.put(&self.id, &event.nonce, &sealed).await
    }

    fn unpack(&self, nonce: &str, raw: &str) -> Result<Event> {
        let conflict = || Error::conflict("远程计量凭据与预占标识不符");
        let v: Value = serde_json::from_str(raw).map_err(|_| conflict())?;
        if v["version"] != 1
            || v["journal"] != self.id
            || v["rescue"] != self.rescue_id
            || v["nonce"] != nonce
            || !v["payload"].is_string()
        {
            return Err(conflict());
        }
        Ok(Event {
            hold: v["hold"].as_i64().filter(|n| *n > 0).ok_or_else(conflict)?,
            payer: v["payer"]
                .as_i64()
                .filter(|n| *n > 0)
                .ok_or_else(conflict)?,
            nonce: nonce.to_owned(),
            payload: text(&v["payload"]).to_owned(),
        })
    }

    pub(in crate::wallet) async fn stage_final(
        self: &Arc<Self>,
        ticket: Ticket,
        freeze: impl FnOnce(&Ticket) -> Result<Value> + Send + 'static,
    ) -> Result<(Value, Delivery)> {
        // Keep freezing and local staging in one blocking job. Even if the
        // caller goes away between them the receipt will still be staged.
        let (send, ready) = if self.remote_enabled() {
            let (tx, rx) = tokio::sync::oneshot::channel();
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };
        let journal = self.clone();
        let mut local = tokio::task::spawn_blocking(move || -> Result<_> {
            let usage = freeze(&ticket)?;
            let event = Self::frozen(&ticket, usage.to_string());
            if let Some(tx) = send {
                let _ = tx.send(event.clone());
            }
            let (delivery, durable) = journal.stage_local(event);
            Ok(((usage, delivery), durable))
        });
        let finish = |result: std::result::Result<_, tokio::task::JoinError>| {
            result.map_err(|_| Error::internal())?
        };
        let (Some(remote), Some(ready)) = (&self.remote, ready) else {
            return Ok(finish(local.await)?.0);
        };
        let Ok(event) = ready.await else {
            return Ok(finish(local.await)?.0);
        };
        // A slow local fsync may finish during the independent upload.
        // Don't let a remote outage delay a locally durable checkout.
        let upload = self.upload(remote, &event);
        tokio::pin!(upload);
        let (result, confirmation) =
            match tokio::time::timeout(Duration::from_millis(25), &mut local).await {
                Ok(done) => {
                    let (result, durable) = finish(done)?;
                    if durable {
                        return Ok(result);
                    }
                    (result, upload.await)
                }
                Err(_) => tokio::select! {
                    done = &mut local => {
                        let (result, durable) = finish(done)?;
                        if durable { return Ok(result); }
                        (result, upload.await)
                    }
                    confirmation = &mut upload => (finish(local.await)?.0, confirmation),
                },
            };
        if confirmation.is_err() {
            eprintln!(
                "bit-api: remote meter not confirmed for hold {}",
                event.hold
            );
        }
        Ok(result)
    }

    // Continue trying while the process still has the only copy. A failed
    // primary checkout must not prevent this path from reaching the store.
    async fn retry_uploads(&self, remote: &Remote, sweep: &mut Sweep) {
        if !self.unavailable.load(Ordering::Acquire) {
            sweep.uploaded.clear();
            sweep.unsaved = None;
            return;
        }
        let batch = {
            let Ok(disk) = self.disk.try_lock() else {
                return;
            };
            let batch: Vec<_> = disk
                .unsaved
                .iter()
                .filter(|(k, v)| Some(**k) > sweep.unsaved && !sweep.uploaded.contains(&v.nonce))
                .take(16)
                .map(|(_, e)| e.clone())
                .collect();
            sweep.unsaved = (batch.len() == 16).then(|| {
                let last = batch.last().unwrap();
                (last.payer, last.hold)
            });
            batch
        };
        let mut uploads = stream::iter(batch)
            .map(|event| async move { self.upload(remote, &event).await.ok().map(|_| event) })
            .buffer_unordered(4);
        while let Some(next) = uploads.next().await {
            if let Some(event) = next {
                sweep.uploaded.insert(event.nonce.clone());
            }
        }
    }

    // Only an atomic absence confirmation on the store can unlock review.
    async fn mark(&self, db: &Db, id: i64, nonce: String, flag: &'static str) -> Result<()> {
        let journal = self.id.clone();
        db.run(move |c| {
            write(c, |tx| {
                let h = one(
                    tx,
                    concat!(
                        "SELECT h.quote FROM wallet_holds h WHERE h.id=? AND ",
                        missing_meter_sql!()
                    ),
                    [id],
                )?;
                let mut quote = decode(&h["quote"], Value::Null);
                if quote["journal_id"] != journal
                    || quote["meter_id"] != nonce
                    || !remote_wait(&quote)
                {
                    return Ok(());
                }
                if quote["remote_conflict"] == 1 || !quote[flag].is_null() {
                    // Only a valid replacement may clear an integrity failure.
                    return Ok(());
                }
                quote[flag] = json!(if flag == "remote_miss_at" { now() } else { 1 });
                tx.execute(
                    "UPDATE wallet_holds SET quote=? WHERE id=? AND quote=?
                AND state='held' AND released_at IS NULL AND payload IS NULL AND usage_id IS NULL",
                    params![quote.to_string(), id, text(&h["quote"])],
                )?;
                Ok(())
            })
        })
        .await
    }

    async fn pull(
        self: &Arc<Self>,
        db: &Db,
        remote: &Remote,
        nonce: &str,
        expected: Option<i64>,
        check_absence: Option<i64>,
    ) -> Result<()> {
        let Some((bytes, etag)) = remote.client.get(&self.id, nonce).await? else {
            if let (Some(id), Some(first_miss)) = (expected, check_absence) {
                if first_miss == 0 {
                    self.mark(db, id, nonce.to_owned(), "remote_miss_at")
                        .await?;
                } else if now() >= first_miss.saturating_add(15) {
                    remote.client.confirm_absent(&self.id, nonce).await?;
                    self.mark(db, id, nonce.to_owned(), "remote_absent").await?;
                }
            }
            return Ok(());
        };
        let event = self.unpack(nonce, &bytes)?;
        if expected.is_some_and(|id| id != event.hold) {
            return Err(Error::conflict("远程计量预占编号不一致"));
        }
        let journal = self.clone();
        let accepted = db
            .run(move |c| {
                let log = Event::checked_log(&event.payload)?;
                let h = journal.load_hold(c, &event, &log)?;
                let quote = decode(&h["quote"], Value::Null);
                if quote["remote_meter"] != 1 {
                    return Err(Error::conflict("原预占未绑定远程计量"));
                }
                if h["state"] == "held" {
                    // A worker may already be settling this event. Only a restart
                    // can designate a held call as interrupted.
                    if quote["meter_missing"] != 1 {
                        return Ok(false);
                    }
                    journal.handoff(c, &event, true)?;
                }
                journal.check_handoff(c, &event)?;
                Ok(true)
            })
            .await?;
        if accepted {
            remote.client.delete(&self.id, nonce, &etag).await?;
        }
        Ok(())
    }

    async fn sweep_remote(
        self: &Arc<Self>,
        db: &Db,
        remote: &Remote,
        sweep: &mut Sweep,
    ) -> Result<()> {
        self.retry_uploads(remote, sweep).await;
        // Listing is also used to ACK orphaned duplicates. A failed listing
        // must not block fetching a known receipt, but cannot prove absence.
        let listed = remote.client.list(&self.id, &sweep.after).await;
        let ids = listed.as_deref().unwrap_or_default();
        sweep.after = if ids.len() == 64 {
            ids.last().unwrap().clone()
        } else {
            String::new()
        };
        let after = sweep.hold;
        let missing = db
            .run(move |c| {
                rows(
                    c,
                    concat!(
                        "SELECT h.id,json_extract(h.quote,'$.meter_id') nonce,
                    CAST(json_extract(h.quote,'$.remote_miss_at') AS BIGINT) first_miss,
                    json_extract(h.quote,'$.remote_conflict') integrity_failure
                 FROM wallet_holds h WHERE h.id>? AND h.state IN ('held','pending') AND ",
                        missing_meter_sql!(),
                        " AND ",
                        remote_wait_sql!(),
                        " ORDER BY h.id LIMIT 32"
                    ),
                    [after],
                )
            })
            .await?;
        sweep.hold = if missing.len() == 32 {
            int(&missing.last().unwrap()["id"])
        } else {
            0
        };
        let mut jobs: BTreeMap<_, _> = ids.iter().map(|n| (n.clone(), (None, None))).collect();
        for h in missing {
            let nonce = text(&h["nonce"]).to_owned();
            let check_absence =
                (listed.is_ok() && !jobs.contains_key(&nonce) && h["integrity_failure"].is_null())
                    .then(|| int(&h["first_miss"]));
            jobs.insert(nonce, (Some(int(&h["id"])), check_absence));
        }
        stream::iter(jobs)
            .for_each_concurrent(4, |(nonce, (id, check_absence))| async move {
                if let Err(error) = self.pull(db, remote, &nonce, id, check_absence).await {
                    if error.0 == StatusCode::CONFLICT
                        && let Some(id) = id
                    {
                        let _ = self.mark(db, id, nonce, "remote_conflict").await;
                    }
                    eprintln!(
                        "bit-api: remote meter verification deferred (hold {id:?}, status {})",
                        error.0.as_u16()
                    );
                }
            })
            .await;
        listed.map(|_| ())
    }

    pub(crate) async fn remote_worker(
        self: Arc<Self>,
        db: Db,
        mut shutdown: tokio::sync::watch::Receiver<bool>,
    ) {
        let Some(remote) = &self.remote else { return };
        let mut sweep = Sweep::default();
        let mut tick = tokio::time::interval(Duration::from_secs(5));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut unavailable = false;
        loop {
            tokio::select! {
                biased;
                _=shutdown.changed()=>return,
                _=tick.tick()=>(),
            }
            let result = tokio::select! {
                _=shutdown.changed()=>return,
                result=self.sweep_remote(&db,remote,&mut sweep)=>result,
            };
            if result.is_err() && !unavailable {
                eprintln!("bit-api: remote meter recovery unavailable, will retry");
            }
            unavailable = result.is_err();
        }
    }
}
