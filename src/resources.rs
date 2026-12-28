//! Bounded, instance-local history. Reading the admin page never starts a probe.
mod probe;
mod store;

use crate::{Error, Result, now};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

const INTERVAL_SECS: i64 = 5;
const FIVE_MINUTES: i64 = 300;
const HOUR: i64 = 3600;
const DAY: i64 = 24 * HOUR;
const LIMIT: usize = (FIVE_MINUTES / INTERVAL_SECS + 1) as usize;
const HISTORY_LIMIT: usize = (DAY / INTERVAL_SECS + 1) as usize;

#[derive(Clone, Default, Deserialize, Serialize)]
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

pub(super) struct History {
    samples: Mutex<VecDeque<Sample>>,
    persistent: AtomicBool,
}

impl Default for History {
    fn default() -> Self {
        // Allocate the bounded ring once instead of doubling it on the last resize.
        Self {
            samples: Mutex::new(VecDeque::with_capacity(HISTORY_LIMIT)),
            persistent: AtomicBool::new(false),
        }
    }
}

// Group only readings inside the requested interval. The two boundary buckets
// can be partial, and the last reading supplies the timestamp and gauges.
fn summarize(history: &VecDeque<Sample>, mut start: usize, end: usize, step: i64) -> Vec<Sample> {
    let mut result = Vec::new();
    while start < end {
        let bucket = history[start].at.div_euclid(step);
        let mut next = start + 1;
        while next < end && history[next].at.div_euclid(step) == bucket {
            next += 1;
        }
        let mean = |read: fn(&Sample) -> Option<f64>| {
            let mut count = 0;
            let mut sum = 0.;
            for value in history.range(start..next).filter_map(read) {
                count += 1;
                sum += value;
            }
            (count > 0).then(|| sum / f64::from(count))
        };
        let mut sample = history[next - 1].clone();
        sample.cpu_percent = mean(|s| s.cpu_percent);
        sample.rx_bps = mean(|s| s.rx_bps);
        sample.tx_bps = mean(|s| s.tx_bps);
        sample.memory_used = mean(|s| s.memory_used.map(|n| n as f64)).map(|n| n.round() as u64);
        sample.memory_total = mean(|s| s.memory_total.map(|n| n as f64)).map(|n| n.round() as u64);
        result.push(sample);
        start = next;
    }
    result
}

impl History {
    fn record(&self, sample: Sample) {
        let mut samples = self.samples.lock().unwrap_or_else(|e| e.into_inner());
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
        while samples.len() >= HISTORY_LIMIT
            || samples.front().is_some_and(|s| s.at < sample.at - DAY)
        {
            samples.pop_front();
        }
        samples.push_back(sample);
    }

    pub(super) async fn collect(self: Arc<Self>, db: PathBuf) {
        let mut tick = tokio::time::interval(Duration::from_secs(INTERVAL_SECS as u64));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut probe = probe::Probe::default();
        let mut writer = store::Writer::new(&db);
        loop {
            tick.tick().await;
            // One writer owns the file. Never do file I/O under the snapshot lock.
            let history = self.clone();
            match tokio::task::spawn_blocking(move || {
                let sample = probe.sample();
                writer.record(&history, sample);
                (probe, writer)
            })
            .await
            {
                Ok(next) => (probe, writer) = next,
                Err(e) => {
                    eprintln!("Resource sampling failed: {e}");
                    probe = probe::Probe::default();
                    writer = store::Writer::new(&db);
                    self.persistent.store(false, Ordering::Relaxed);
                }
            }
        }
    }

    pub(super) fn snapshot(&self, window: &str) -> Result<Value> {
        self.snapshot_at(window, now())
    }

    fn snapshot_at(&self, window: &str, server_time: i64) -> Result<Value> {
        let (window_secs, sample_secs) = match window {
            "5m" => (FIVE_MINUTES, INTERVAL_SECS),
            "1h" => (HOUR, 30),
            "24h" => (DAY, FIVE_MINUTES),
            _ => return Err(Error::bad("window 仅支持 5m、1h 或 24h")),
        };
        let history = self.samples.lock().map_err(|_| Error::internal())?;
        let start = history.partition_point(|s| s.at < server_time - window_secs);
        let end = history.partition_point(|s| s.at <= server_time);
        let latest = history.range(start..end).next_back().cloned();
        let samples = if window_secs == FIVE_MINUTES {
            history
                .range(start.max(end.saturating_sub(LIMIT))..end)
                .cloned()
                .collect()
        } else {
            summarize(&history, start, end, sample_secs)
        };
        drop(history);
        Ok(json!({
            "server_time": server_time,
            "interval_secs": INTERVAL_SECS,
            "window_secs": window_secs,
            "sample_secs": sample_secs,
            "history_persistent": self.persistent.load(Ordering::Relaxed),
            "latest": latest,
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
        let data = history.snapshot("5m")?;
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
        let data = history.snapshot("5m")?;
        assert_eq!(data["samples"].as_array().unwrap().len(), LIMIT);
        assert_eq!(data["samples"][0]["at"], end - 180);
        assert!(data["samples"][0]["rx_bps"].is_null());
        add(end - 500);
        assert_eq!(history.snapshot("5m")?["samples"], json!([]));
        add(end);
        assert_eq!(
            history.snapshot("5m")?["samples"].as_array().unwrap().len(),
            1
        );
        Ok(())
    }

    #[test]
    fn each_window_is_bounded_and_includes_both_edges() -> Result<()> {
        let history = History::default();
        let end = DAY * 2 + 15;
        for at in (end - DAY - 10..=end).step_by(INTERVAL_SECS as usize) {
            history.record(Sample {
                at,
                ..Default::default()
            });
        }
        assert_eq!(history.samples.lock().unwrap().len(), HISTORY_LIMIT);
        for (window, span, step, limit) in [
            ("5m", FIVE_MINUTES, 5, 61),
            ("1h", HOUR, 30, 121),
            ("24h", DAY, 300, 289),
        ] {
            let data = history.snapshot_at(window, end)?;
            assert_eq!(data["interval_secs"], 5);
            assert_eq!(data["window_secs"], span);
            assert_eq!(data["sample_secs"], step);
            assert_eq!(data["latest"]["at"], end);
            let samples = data["samples"].as_array().unwrap();
            assert_eq!(samples.len(), limit);
            assert_eq!(samples.last().unwrap()["at"], end);
            assert!(
                samples
                    .windows(2)
                    .all(|p| p[0]["at"].as_i64() < p[1]["at"].as_i64())
            );
        }
        history.record(Sample {
            at: end - DAY * 2,
            ..Default::default()
        });
        let expired = history.snapshot_at("24h", end)?;
        assert_eq!(expired["samples"], json!([]));
        assert!(expired["latest"].is_null());
        assert_eq!(history.samples.lock().unwrap().len(), 1);
        // A burst of early ticks must stay bounded even before age-based eviction.
        for at in end..=end + HISTORY_LIMIT as i64 {
            history.record(Sample {
                at,
                ..Default::default()
            });
        }
        let samples = history.samples.lock().unwrap();
        assert_eq!(samples.len(), HISTORY_LIMIT);
        assert_eq!(samples.front().unwrap().at, end + 1);
        Ok(())
    }

    #[test]
    fn averages_only_in_window_measurements_and_preserves_the_actual_latest() -> Result<()> {
        for (window, span) in [("1h", HOUR), ("24h", DAY)] {
            let history = History::default();
            let start = DAY + 15;
            let end = start + span;
            for (at, cpu_percent, rx_bps, memory_used) in [
                (start - 5, Some(100.), Some(50.), Some(90)),
                (start, Some(0.), None, Some(20)),
                (start + 5, Some(50.), Some(10.), Some(40)),
                (end - 5, Some(30.), Some(0.), Some(30)),
                (end, None, Some(50.), None),
            ] {
                history.record(Sample {
                    at,
                    cpu_percent,
                    rx_bps,
                    memory_used,
                    memory_total: memory_used.map(|_| 100),
                    disk_available: Some(at as u64),
                    ..Default::default()
                });
            }
            let data = history.snapshot_at(window, end)?;
            let samples = data["samples"].as_array().unwrap();
            assert_eq!(samples.len(), 2);
            assert_eq!(samples[0]["at"], start + 5);
            assert_eq!(samples[0]["cpu_percent"], 25.);
            assert_eq!(samples[0]["rx_bps"], 10.);
            assert_eq!(samples[0]["memory_used"], 30);
            assert_eq!(samples[1]["memory_used"], 30);
            assert_eq!(samples[1]["memory_total"], 100);
            assert_eq!(samples[1]["cpu_percent"], 30.);
            assert_eq!(samples[1]["rx_bps"], 25.);
            assert!(samples[1]["tx_bps"].is_null());
            assert_eq!(samples[1]["disk_available"], end);
            assert_eq!(data["latest"]["rx_bps"], 50.);
            assert!(data["latest"]["cpu_percent"].is_null());
            assert!(data["latest"]["memory_used"].is_null());
        }
        Ok(())
    }
}
