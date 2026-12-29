//! Advisory checkpoints for Responses. Only the complete settlement journal
//! can authorize a debit. No payload, message, or estimated token count here.
use super::*;

pub(crate) fn native_progress_usage(raw: &Value) -> Option<Value> {
    let count = |v: &Value| v.as_i64().filter(|n| *n >= 0);
    let mut out = json!({});
    for (key, alias, detail) in [
        ("input_tokens", "prompt_tokens", "cached_tokens"),
        ("output_tokens", "completion_tokens", "reasoning_tokens"),
    ] {
        if let Some(n) = count(&raw[key]).or_else(|| count(&raw[alias])) {
            out[key] = json!(n);
        }
        let details = format!("{key}_details");
        if let Some(n) = count(&raw[&details][detail])
            .or_else(|| count(&raw[format!("{alias}_details")][detail]))
        {
            out[details][detail] = json!(n);
        }
    }
    if let Some(n) = count(&raw["total_tokens"]) {
        out["total_tokens"] = json!(n);
    }
    (!out.as_object()?.is_empty()).then_some(out)
}

struct Binding {
    hold: i64,
    payer: i64,
    nonce: String,
    request: String,
    db: Db,
    journal: Arc<wallet::Journal>,
}

impl Binding {
    async fn save(self: &Arc<Self>, seq: i64, snapshot: Value) -> bool {
        let target = self.clone();
        let payload = snapshot.to_string();
        if matches!(
            tokio::task::spawn_blocking(move || target.journal.save_progress(
                target.hold,
                target.payer,
                &target.nonce,
                seq,
                &payload
            ))
            .await,
            Ok(Ok(()))
        ) {
            return true;
        }
        // The primary can remain healthy while both local volumes are full.
        // Change only the quote on this exact, still running reservation.
        let binding = self.clone();
        // The connection may already be in a blocking transaction when the
        // wait expires. Recheck the state and sequence inside that transaction.
        let fallback = self.db.run(move |c| {
            write(c, |tx| {
                let row = one(
                    tx,
                    "SELECT quote FROM wallet_holds
                WHERE id=? AND user_id=? AND request_id=? AND state='held'
                AND released_at IS NULL AND usage_id IS NULL AND payload IS NULL",
                    params![binding.hold, binding.payer, binding.request],
                )?;
                let mut quote = decode(&row["quote"], Value::Null);
                if quote["meter_id"] != binding.nonce
                    || !quote["meter_missing"].is_null()
                    || int(&quote["native_progress"]["seq"]) >= seq
                {
                    return Err(Error::internal());
                }
                quote["native_progress"] = snapshot;
                if tx.execute(
                    "UPDATE wallet_holds SET quote=? WHERE id=? AND quote=?
                AND state='held' AND released_at IS NULL AND usage_id IS NULL AND payload IS NULL",
                    params![quote.to_string(), binding.hold, text(&row["quote"])],
                )? != 1
                {
                    return Err(Error::internal());
                }
                Ok(())
            })
        });
        matches!(
            tokio::time::timeout(Duration::from_millis(80), fallback).await,
            Ok(Ok(()))
        )
    }
}

pub(super) struct Recorder {
    binding: Arc<Binding>,
    snapshot: Value,
    seq: i64,
    measurements: u32,
    written: Option<Instant>,
    warned: bool,
}

impl Recorder {
    pub(super) fn new(
        app: &App,
        ticket: &Ticket,
        route: &Route,
        upstream_id: Option<&str>,
    ) -> Option<Self> {
        if route.shared
            || route.injected
            || route.aid <= 0
            || ticket.id <= 0
            || ticket.meter_id.is_empty()
        {
            return None;
        }
        let mut snapshot =
            json!({"request_id":ticket.rid,"channel":route.name,"account_id":route.aid});
        if let Some(id) = upstream_id.filter(|s| valid_upstream_id(s)) {
            snapshot["upstream_request_id"] = json!(id);
        }
        Some(Self {
            binding: Arc::new(Binding {
                hold: ticket.id,
                payer: ticket.uid,
                request: ticket.rid.clone(),
                nonce: ticket.meter_id.clone(),
                db: app.db.clone(),
                journal: app.meters.clone(),
            }),
            snapshot,
            seq: 0,
            measurements: 0,
            written: None,
            warned: false,
        })
    }

    pub(super) async fn observe(&mut self, id: Option<&str>, raw: &Value, phase: &'static str) {
        let usage = native_progress_usage(raw);
        let id = id.filter(|s| valid_upstream_id(s));
        // A bare error may be followed by usage or a terminal event. It
        // still ends the call as a failure even if the tail looks successful.
        let phase = match text(&self.snapshot["phase"]) {
            "conflict" => "conflict",
            "failed" if phase != "conflict" => "failed",
            _ => phase,
        };
        let interim = matches!(phase, "started" | "partial");
        let phase = if interim && usage.is_none() {
            "started"
        } else {
            phase
        };
        let before = &self.snapshot["usage"];
        let changed_id = self.snapshot["response_id"].as_str() != id;
        let changed_usage = usage.as_ref().unwrap_or(&Value::Null) != before;
        if self.snapshot["phase"] == phase && !changed_id && !changed_usage && !self.warned {
            return;
        }
        // Never throttle a new identifier, a new dimension, or a terminal
        // transition. Bound synchronous disk traffic on per-token updates.
        if interim
            && !changed_id
            && (self.measurements >= 3 || self.warned && !changed_usage)
            && self
                .written
                .is_some_and(|t| t.elapsed() < Duration::from_secs(1))
            && !usage.as_ref().is_some_and(|u| {
                [
                    "input_tokens",
                    "output_tokens",
                    "total_tokens",
                    "input_tokens_details",
                    "output_tokens_details",
                ]
                .iter()
                .any(|key| before[*key].is_null() && !u[*key].is_null())
            })
        {
            return;
        }
        if let Some(id) = id {
            self.snapshot["response_id"] = json!(id);
        }
        if let Some(usage) = usage {
            self.snapshot["usage"] = usage;
            if changed_usage {
                self.measurements = self.measurements.saturating_add(1);
            }
        }
        if phase == "started" && id.is_none() && self.snapshot["upstream_request_id"].is_null() {
            return;
        }
        self.seq += 1;
        self.snapshot["phase"] = json!(phase);
        self.snapshot["seq"] = json!(self.seq);
        self.snapshot["at"] = json!(now());
        let saved = self.binding.save(self.seq, self.snapshot.clone()).await;
        self.written = Some(Instant::now());
        if !saved && !self.warned {
            eprintln!(
                "Responses meter checkpoint unavailable for hold {}",
                self.binding.hold
            );
        }
        self.warned = !saved;
    }
}
