use super::Sample;
use std::{
    collections::HashMap,
    ffi::OsString,
    time::{Duration, Instant},
};
use sysinfo::{MINIMUM_CPU_UPDATE_INTERVAL, Networks, System};

type Counters = HashMap<OsString, [u64; 2]>;

#[derive(Default)]
pub(super) struct Probe {
    system: Option<System>,
    cpu_at: Option<Instant>,
    network: Option<(Instant, Counters)>,
}

impl Probe {
    pub(super) fn sample(&mut self) -> Sample {
        let mut sample = Sample {
            uptime_secs: System::uptime().ok(),
            ..Sample::default()
        };
        if self.system.is_none() {
            self.system = System::new().ok();
        }
        if let Some(system) = &mut self.system {
            system.refresh_memory();
            if system.total_memory() > 0 {
                sample.memory_total = Some(system.total_memory());
                sample.memory_used = Some(system.used_memory());
                sample.swap_total = Some(system.total_swap());
                sample.swap_used = Some(system.used_swap());
            }
            system.refresh_cpu_usage();
            if !system.cpus().is_empty() {
                sample.logical_cpus = Some(system.cpus().len());
                let usage = f64::from(system.global_cpu_usage());
                let now = Instant::now();
                if let Some(previous) = self.cpu_at.replace(now)
                    && now.duration_since(previous) >= MINIMUM_CPU_UPDATE_INTERVAL
                    && usage.is_finite()
                {
                    sample.cpu_percent = Some(usage.clamp(0., 100.));
                }
            }
        }

        // Query this filesystem directly, including overlay mounts in containers.
        if let Ok(space) = std::env::current_dir().and_then(fs4::statvfs)
            && space.total_space() > 0
        {
            sample.disk_total = Some(space.total_space());
            sample.disk_available = Some(space.available_space());
        }

        let mut counters = Counters::new();
        if let Ok(interfaces) = Networks::new_with_refreshed_list() {
            for (name, data) in &interfaces {
                if name == "lo"
                    || name == "lo0"
                    || name
                        .to_string_lossy()
                        .starts_with("Loopback Pseudo-Interface")
                {
                    continue;
                }
                counters.insert(
                    name.clone(),
                    [data.total_received(), data.total_transmitted()],
                );
            }
        }
        let now = Instant::now();
        if let Some((previous, old)) = &self.network {
            (sample.rx_bps, sample.tx_bps) = rates(old, &counters, now.duration_since(*previous));
        }
        self.network = Some((now, counters));
        sample.at = crate::now();
        sample
    }
}

fn rates(old: &Counters, current: &Counters, elapsed: Duration) -> (Option<f64>, Option<f64>) {
    if elapsed.is_zero() {
        return (None, None);
    }
    // A new interface or a reset counter has no baseline. A measured zero is valid.
    let rate = |direction: usize| {
        current
            .iter()
            .filter_map(|(name, bytes)| bytes[direction].checked_sub(old.get(name)?[direction]))
            .map(|delta| delta as f64)
            .reduce(|sum, delta| sum + delta)
            .map(|bytes| bytes / elapsed.as_secs_f64())
    };
    (rate(0), rate(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_rates_use_elapsed_time_and_match_each_interface_and_direction() {
        let old = Counters::from([
            ("gone".into(), [9_000, 9_000]),
            ("a".into(), [100, 200]),
            ("b".into(), [500, 400]),
        ]);
        let current = Counters::from([
            ("new".into(), [80_000, 80_000]),
            ("a".into(), [150, 300]),
            ("b".into(), [100, 450]),
        ]);
        let elapsed = Duration::from_millis(2500);
        assert_eq!(rates(&old, &current, elapsed), (Some(20.), Some(60.)));
        assert_eq!(rates(&current, &current, elapsed), (Some(0.), Some(0.)));
        assert_eq!(rates(&old, &current, Duration::ZERO), (None, None));
        assert_eq!(rates(&Counters::new(), &current, elapsed), (None, None));
        let reset = Counters::from([("a".into(), [1, 2])]);
        assert_eq!(rates(&old, &reset, elapsed), (None, None));
    }
}
