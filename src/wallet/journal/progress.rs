//! Incomplete observations are for manual reconciliation only. Never expose
//! them to delivery replay, pending admission, or settlement.
use super::*;
use std::{
    sync::TryLockError,
    time::{Duration, Instant},
};

type Key = (i64, i64, String);

// Local is locked while a connection is borrowed. An external writer must
// not make a nonessential observation hold that lock ahead of a final meter.
fn try_now(
    disk: &rusqlite::Connection,
    operation: impl FnOnce() -> rusqlite::Result<usize>,
) -> rusqlite::Result<usize> {
    disk.busy_timeout(Duration::ZERO)?;
    let result = operation();
    disk.busy_timeout(METER_BUSY_TIMEOUT)?;
    result
}

#[derive(Default)]
pub(super) struct Interrupted {
    copies: BTreeMap<Key, Vec<Value>>,
    accepted: Vec<(Key, i64)>,
}

// Keep non-streaming ACKs off the progress table, including after a restart
// with a final receipt on one volume and an observation on the other.
pub(super) fn nonces(
    primary: &rusqlite::Connection,
    rescue: &rusqlite::Connection,
) -> Result<BTreeSet<String>> {
    let mut nonces = BTreeSet::new();
    for disk in [primary, rescue] {
        let mut stmt = disk.prepare("SELECT nonce FROM meter_progress")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            if let Ok(nonce) = row.get::<_, String>(0) {
                nonces.insert(nonce);
            }
        }
    }
    Ok(nonces)
}

fn valid(value: &Value, seq: i64) -> bool {
    seq > 0
        && value["seq"] == seq
        && !text(&value["request_id"]).is_empty()
        && !text(&value["channel"]).is_empty()
        && int(&value["account_id"]) > 0
        && (value["at"].is_null() || value["at"].is_u64())
        && matches!(
            text(&value["phase"]),
            "started" | "partial" | "terminal" | "failed" | "conflict"
        )
        && ["upstream_request_id", "response_id"]
            .into_iter()
            .all(|k| value[k].is_null() || gateway::valid_upstream_id(text(&value[k])))
        && (value["usage"].is_null()
            || gateway::native_progress_usage(&value["usage"]).as_ref() == Some(&value["usage"]))
        && value.as_object().is_some_and(|fields| {
            fields.keys().all(|k| {
                matches!(
                    k.as_str(),
                    "seq"
                        | "request_id"
                        | "channel"
                        | "account_id"
                        | "upstream_request_id"
                        | "response_id"
                        | "usage"
                        | "phase"
                        | "at"
                )
            })
        })
}

// Accept delayed copies only as whole observations. A corrected counter can
// decrease, and optional identifiers can first appear later in the stream.
fn compatible(earlier: &Value, later: &Value) -> bool {
    if earlier["seq"] == later["seq"] {
        return earlier == later;
    }
    [
        "request_id",
        "channel",
        "account_id",
        "upstream_request_id",
        "response_id",
    ]
    .into_iter()
    .all(|k| earlier[k].is_null() || earlier[k] == later[k])
}

impl Journal {
    pub(crate) fn save_progress(
        &self,
        hold: i64,
        payer: i64,
        nonce: &str,
        seq: i64,
        payload: &str,
    ) -> Result<()> {
        let value: Value = serde_json::from_str(payload).unwrap_or_default();
        if hold <= 0 || payer <= 0 || nonce.is_empty() || !valid(&value, seq) {
            return Err(Error::conflict("流式用量参考格式不正确"));
        }
        // Ordinary FULL-sync contention can clear quickly. A blocked final
        // receipt can take seconds, so leave its writer alone in that case.
        let started = Instant::now();
        let mut disk = loop {
            match self.disk.try_lock() {
                Ok(disk) => break disk,
                Err(TryLockError::WouldBlock) if started.elapsed() < Duration::from_millis(12) => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(_) => return Err(Error::internal()),
            }
        };
        const UPSERT: &str =
            "INSERT INTO meter_progress(hold,payer,nonce,seq,payload) VALUES(?,?,?,?,?)
             ON CONFLICT(hold,payer,nonce) DO UPDATE SET seq=excluded.seq,payload=excluded.payload
             WHERE (seq=excluded.seq AND payload=excluded.payload)
                OR (seq<excluded.seq AND json_extract(payload,'$.request_id')=?
                   AND json_extract(payload,'$.channel')=? AND json_extract(payload,'$.account_id')=?
                   AND (json_extract(payload,'$.response_id') IS NULL OR json_extract(payload,'$.response_id')=?)
                   AND (json_extract(payload,'$.upstream_request_id') IS NULL OR json_extract(payload,'$.upstream_request_id')=?))";
        let store = |c: &rusqlite::Connection| {
            try_now(c, || {
                c.execute(
                    UPSERT,
                    params![
                        hold,
                        payer,
                        nonce,
                        seq,
                        payload,
                        text(&value["request_id"]),
                        text(&value["channel"]),
                        int(&value["account_id"]),
                        value["response_id"].as_str(),
                        value["upstream_request_id"].as_str()
                    ],
                )
            })
        };
        if store(&disk.connection).or_else(|_| store(&disk.rescue))? != 1 {
            return Err(Error::conflict("已有更新或不同的流式用量参考"));
        }
        disk.progress.insert(nonce.to_owned());
        Ok(())
    }

    pub(super) fn interrupted_progress(&self) -> Result<Interrupted> {
        let mut stored = Vec::new();
        {
            let disks = self.disk.lock().map_err(|_| Error::internal())?;
            for disk in [&disks.connection, &disks.rescue] {
                let mut stmt =
                    disk.prepare("SELECT hold,payer,nonce,seq,payload FROM meter_progress")?;
                let mut rows = stmt.query([])?;
                while let Some(row) = rows.next()? {
                    if let (Ok(hold), Ok(payer), Ok(nonce), Ok(seq), Ok(payload)) = (
                        row.get(0),
                        row.get(1),
                        row.get(2),
                        row.get(3),
                        row.get::<_, String>(4),
                    ) {
                        stored.push(((hold, payer, nonce), seq, payload));
                    }
                }
            }
        }
        let mut observations = Interrupted::default();
        for (key, seq, raw) in stored {
            if let Ok(value) = serde_json::from_str(&raw)
                && valid(&value, seq)
            {
                observations.copies.entry(key).or_default().push(value);
            }
        }
        Ok(observations)
    }
}

impl Interrupted {
    pub(super) fn merge(&mut self, h: &Value, quote: &mut Value) -> bool {
        let key = (
            int(&h["id"]),
            int(&h["user_id"]),
            text(&quote["meter_id"]).to_owned(),
        );
        let Some(mut copies) = self.copies.remove(&key) else {
            return false;
        };
        if let Some(existing) = quote.get("native_progress") {
            if !valid(existing, int(&existing["seq"])) {
                return false;
            }
            copies.push(existing.clone());
        }
        copies.sort_by_key(|v| int(&v["seq"]));
        if copies.iter().any(|v| v["request_id"] != h["request_id"])
            || copies.windows(2).any(|w| !compatible(&w[0], &w[1]))
        {
            eprintln!(
                "bit-api: conflicting stream observations for hold {}",
                key.0
            );
            return false;
        }
        let latest = copies.pop().expect("at least one local observation");
        self.accepted.push((key, int(&latest["seq"])));
        quote["native_progress"] = latest;
        true
    }

    pub(super) fn acknowledge(self, journal: &Journal, c: &Connection) {
        let clear = |(hold, payer, nonce): Key, seq| {
            if let Ok(mut disk) = journal.disk.lock() {
                disk.clear_progress(hold, payer, &nonce, seq);
            }
        };
        for (key, seq) in self.accepted {
            clear(key, seq);
        }
        // A crash or locked rescue disk can leave progress after the final
        // ACK. Check only these leftover keys, never scan historical holds.
        for (key, copies) in self.copies {
            let Ok(h) = one(
                c,
                "SELECT * FROM wallet_holds WHERE id=? AND user_id=? AND
                 ((state='settled' AND usage_id IS NOT NULL) OR
                  (state='pending' AND payload IS NOT NULL AND released_at IS NULL))",
                params![key.0, key.1],
            ) else {
                break;
            };
            let quote = decode(&h["quote"], Value::Null);
            if journal.matches(&quote)
                && quote["meter_id"] == key.2
                && copies.iter().all(|v| v["request_id"] == h["request_id"])
                && (h["state"] == "settled"
                    || Event::checked_log(text(&h["payload"]))
                        .and_then(|log| validate_meter(&h, &quote, &log))
                        .is_ok())
            {
                clear(key, i64::MAX);
            }
        }
    }
}

impl Local {
    pub(super) fn clear_progress(&mut self, hold: i64, payer: i64, nonce: &str, seq: i64) {
        self.progress.remove(nonce);
        for disk in [&self.connection, &self.rescue] {
            if try_now(disk, || {
                disk.execute(
                    "DELETE FROM meter_progress WHERE hold=? AND payer=? AND nonce=? AND seq<=?",
                    params![hold, payer, nonce, seq],
                )
            })
            .is_err()
            {
                eprintln!("bit-api: stream observation cleanup failed for hold {hold}");
            }
        }
    }
}
