//! Short, instance-local history. Reading the admin page never starts a probe.
mod probe;

use crate::{Error, Result, now};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};

const INTERVAL_SECS: i64 = 5;
const WINDOW_SECS: i64 = 300;
const LIMIT: usize = (WINDOW_SECS / INTERVAL_SECS + 1) as usize;

#[derive(Clone, Default, Serialize)]
struct Sample {
    at: i64,
    cpu_percent: Option<f64>,
    logical_cpus: Option<usize>,
    memory_total: Option<u64>,
    memory_used: Option<u64>,
    swap_total: Option<u64>,
    swap_used: Option<u64>,
    disk_total: Option<u64>,
    disk_available: Option<u64>,
    // Bytes per second across non-loopback interfaces.
    rx_bps: Option<f64>,
    tx_bps: Option<f64>,
    uptime_secs: Option<u64>,
}

#[derive(Default)]
pub(super) struct History(Mutex<VecDeque<Sample>>);

impl History {
    fn record(&self, sample: Sample) {
        let mut samples = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(last) = samples.back() {
            // A slow probe can finish in the same second as the next tick.
            // Keep its longer measurement interval. Only reset on a clock rollback.
            if last.at == sample.at {
                return;
            }
            if last.at > sample.at {
                samples.clear();
            }
        }
        while samples.len() >= LIMIT
            || samples
                .front()
                .is_some_and(|s| s.at < sample.at - WINDOW_SECS)
        {
            samples.pop_front();
        }
        samples.push_back(sample);
    }

    pub(super) async fn collect(self: Arc<Self>) {
        let mut tick = tokio::time::interval(Duration::from_secs(INTERVAL_SECS as u64));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut probe = probe::Probe::default();
        loop {
            tick.tick().await;
            // Keep OS calls off the reactor, outside the lock and the database pool.
            match tokio::task::spawn_blocking(move || {
                let sample = probe.sample();
                (probe, sample)
            })
            .await
            {
                Ok((next, sample)) => {
                    self.record(sample);
                    probe = next;
                }
                Err(e) => {
                    eprintln!("Resource sampling failed: {e}");
                    probe = probe::Probe::default();
                }
            }
        }
    }

    pub(super) fn snapshot(&self) -> Result<Value> {
        let mut samples = self.0.lock().map_err(|_| Error::internal())?.clone();
        let server_time = now();
        samples.retain(|s| (server_time - WINDOW_SECS..=server_time).contains(&s.at));
        Ok(json!({
            "server_time": server_time,
            "interval_secs": INTERVAL_SECS,
            "window_secs": WINDOW_SECS,
            "samples": samples
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delayed_ticks_in_the_same_second_keep_the_original_sample_and_history() -> Result<()> {
        let history = History::default();
        let end = now();
        for (at, rx_bps) in [(end - 5, None), (end, Some(20.)), (end, Some(90.))] {
            history.record(Sample {
                at,
                rx_bps,
                ..Default::default()
            });
        }
        let data = history.snapshot()?;
        assert_eq!(data["samples"].as_array().unwrap().len(), 2);
        assert_eq!(data["samples"][1]["rx_bps"], 20.);
        Ok(())
    }

    #[test]
    fn retains_a_bounded_timeline_without_inventing_rates() -> Result<()> {
        let history = History::default();
        let end = now();
        let add = |at| {
            history.record(Sample {
                at,
                ..Default::default()
            })
        };
        for i in (0..=90).rev() {
            add(end - i * 3);
        }
        let data = history.snapshot()?;
        assert_eq!(data["samples"].as_array().unwrap().len(), LIMIT);
        assert_eq!(data["samples"][0]["at"], end - 180);
        assert!(data["samples"][0]["rx_bps"].is_null());
        add(end - 500);
        assert_eq!(history.snapshot()?["samples"], json!([]));
        add(end);
        assert_eq!(history.snapshot()?["samples"].as_array().unwrap().len(), 1);
        Ok(())
    }
}
