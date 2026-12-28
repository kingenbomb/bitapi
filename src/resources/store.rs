//! One bounded file next to BITAPI_DB. Each slot is independently recoverable:
//! a torn write cannot invalidate the other samples or a shared write cursor.
use super::{DAY, HISTORY_LIMIT, History, Ordering, Sample, VecDeque};
use crate::disk;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

const MAGIC: &[u8] = b"bit-api:metrics:1\n";
const SLOT: usize = 512;
const MAX_BYTES: u64 = (MAGIC.len() + SLOT * HISTORY_LIMIT) as u64;

fn encode(sample: &Sample) -> io::Result<[u8; SLOT]> {
    let mut row = [b' '; SLOT];
    let (hash, json) = row.split_at_mut(32);
    serde_json::to_writer(&mut &mut *json, sample)?;
    hash.copy_from_slice(&Sha256::digest(json));
    Ok(row)
}

fn decode(row: &[u8]) -> Option<Sample> {
    let (hash, json) = row.split_at(32);
    if hash != &Sha256::digest(json)[..] {
        return None;
    }
    serde_json::from_slice(json).ok()
}

struct Store {
    file: File,
    // Physical order can wrap. Reconstruct chronological order on open.
    live: VecDeque<(i64, usize)>,
    free: Vec<usize>,
}

impl Store {
    fn open(path: &Path, now: i64, history: &History) -> io::Result<Self> {
        let mut options = OpenOptions::new();
        options.read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match fs::symlink_metadata(path) {
            Ok(m) if !m.is_file() => return Err(io::Error::other("invalid history path")),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                check_space(path, 0)?;
                options.create_new(true);
            }
            Err(e) => return Err(e),
        }
        let mut file = options.open(path)?;
        file.try_lock()?;
        let len = file.metadata()?.len();
        if len == 0 {
            check_space(path, 0)?;
            file.write_all(MAGIC)?;
        } else {
            let mut magic = [0; MAGIC.len()];
            file.read_exact(&mut magic)?;
            if magic != MAGIC {
                return Err(io::Error::other("unknown history format"));
            }
        }
        // Bound reads even for a damaged file and discard an incomplete tail.
        let count = (len.min(MAX_BYTES).saturating_sub(MAGIC.len() as u64) as usize) / SLOT;
        let mut rows = vec![0; count * SLOT];
        file.read_exact(&mut rows)?;
        let mut store = Self {
            file,
            live: VecDeque::new(),
            free: (count..HISTORY_LIMIT).rev().collect(),
        };
        let mut restored = Vec::with_capacity(count);
        for (slot, row) in rows.as_chunks::<SLOT>().0.iter().enumerate() {
            if row == &[0; SLOT] {
                store.free.push(slot);
            } else if let Some(sample) = decode(row).filter(|s| (now - DAY..=now).contains(&s.at)) {
                restored.push((sample, slot));
            } else {
                // Queue unusable slots for expiry. Loading valid history must
                // succeed even if the disk can't accept cleanup writes yet.
                store.live.push_back((i64::MIN, slot));
            }
        }
        restored.sort_unstable_by_key(|(s, _)| s.at);
        store
            .live
            .extend(restored.iter().map(|(s, slot)| (s.at, *slot)));
        let mut samples = history.samples.lock().unwrap_or_else(|e| e.into_inner());
        // If the file became accessible after startup, preserve newer RAM samples.
        for (sample, _) in restored.into_iter().rev() {
            if samples.len() < HISTORY_LIMIT && samples.front().is_none_or(|s| s.at > sample.at) {
                samples.push_front(sample);
            }
        }
        Ok(store)
    }

    fn write_slot(&mut self, slot: usize, row: &[u8; SLOT]) -> io::Result<()> {
        debug_assert!(slot < HISTORY_LIMIT);
        let offset = (MAGIC.len() + slot * SLOT) as u64;
        self.file.seek(SeekFrom::Start(offset))?;
        self.file.write_all(row)
    }

    fn prepare(&mut self, path: &Path, now: i64) -> io::Result<()> {
        let len = self.file.metadata()?.len();
        let complete = len.min(MAX_BYTES).saturating_sub(MAGIC.len() as u64) / SLOT as u64;
        let size = MAGIC.len() as u64 + complete * SLOT as u64;
        if len > size {
            self.file.set_len(size)?;
        }
        if self
            .live
            .back()
            .is_some_and(|&(at, _)| !(now - DAY..=now).contains(&at))
        {
            // No live data after a long outage or a clock rollback.
            self.file.set_len(MAGIC.len() as u64)?;
            self.live.clear();
            self.free = (0..HISTORY_LIMIT).rev().collect();
            return check_space(path, MAGIC.len() as u64);
        }
        check_space(path, size)?;
        while let Some(&(at, slot)) = self.live.front() {
            if at >= now - DAY {
                break;
            }
            self.write_slot(slot, &[0; SLOT])?;
            self.free.push(slot);
            self.live.pop_front();
        }
        Ok(())
    }

    fn append(&mut self, sample: &Sample) -> io::Result<()> {
        if self.live.back().is_some_and(|&(at, _)| at >= sample.at) {
            return Ok(());
        }
        let row = encode(sample)?;
        // Keep the slot available for retry if even a partial write fails.
        let slot = self.free.last().copied().unwrap_or_else(|| self.live[0].1);
        self.write_slot(slot, &row)?;
        if self.free.pop().is_none() {
            self.live.pop_front();
        }
        self.live.push_back((sample.at, slot));
        Ok(())
    }
}

fn check_space(path: &Path, len: u64) -> io::Result<()> {
    // Budget all remaining growth, including space for a filesystem block.
    let extra = MAX_BYTES.saturating_sub(len) + 4096;
    if !disk::has_space(path.parent().unwrap_or(Path::new(".")), extra) {
        return Err(io::Error::other("disk reserve reached"));
    }
    Ok(())
}

pub(super) struct Writer {
    path: PathBuf,
    store: Option<Store>,
    failed: bool,
}

impl Writer {
    pub(super) fn new(db: &Path) -> Self {
        let mut name = db.as_os_str().to_owned();
        name.push(".resources");
        Self {
            path: name.into(),
            store: None,
            failed: false,
        }
    }

    pub(super) fn record(&mut self, history: &History, sample: Sample) {
        let result = self.persist(history, &sample);
        if let Err(e) = &result {
            if !self.failed {
                eprintln!("Resource history is memory-only: {e}");
            }
        } else if self.failed {
            eprintln!("Resource history persistence resumed");
        }
        self.failed = result.is_err();
        history.persistent.store(!self.failed, Ordering::Relaxed);
        history.record(sample);
    }

    fn persist(&mut self, history: &History, sample: &Sample) -> io::Result<()> {
        if self.store.is_none() {
            self.store = Some(Store::open(&self.path, sample.at, history)?);
        }
        let store = self.store.as_mut().unwrap();
        store.prepare(&self.path, sample.at)?;
        if self.failed {
            // Catch up only after an outage. Normal ticks write a single sample.
            let last = store.live.back().map_or(0, |&(at, _)| at);
            let missed: Vec<_> = history
                .samples
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .filter(|s| s.at > last && (sample.at - DAY..sample.at).contains(&s.at))
                .cloned()
                .collect();
            for s in missed {
                store.append(&s)?;
            }
        }
        store.append(sample)?;
        store.file.sync_data()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reading(at: i64) -> Sample {
        Sample {
            at,
            cpu_percent: Some(0.),
            memory_total: Some(8192),
            ..Default::default()
        }
    }

    #[test]
    fn full_width_readings_fit_one_slot() -> io::Result<()> {
        let sample = Sample {
            at: i64::MAX,
            logical_cpus: Some(usize::MAX),
            cpu_percent: Some(f64::MIN_POSITIVE),
            rx_bps: Some(f64::MAX),
            tx_bps: Some(f64::MIN_POSITIVE),
            memory_used: Some(u64::MAX),
            memory_total: Some(u64::MAX),
            swap_used: Some(u64::MAX),
            swap_total: Some(u64::MAX),
            disk_total: Some(u64::MAX),
            disk_available: Some(u64::MAX),
            uptime_secs: Some(u64::MAX),
        };
        let restored = decode(&encode(&sample)?).unwrap();
        assert_eq!(restored.disk_available, Some(u64::MAX));
        assert_eq!(restored.logical_cpus, Some(usize::MAX));
        Ok(())
    }

    #[test]
    fn wraps_at_capacity_and_restores_in_time_order() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("test.db.resources");
        let mut store = Store::open(&path, DAY, &History::default())?;
        // Extra samples arrive faster than the regular 5s interval.
        let end = DAY + HISTORY_LIMIT as i64 + 10;
        for at in DAY..=end {
            store.append(&reading(at))?;
        }
        assert_eq!(store.file.metadata()?.len(), MAX_BYTES);
        assert_eq!(MAX_BYTES, 8_847_890);
        drop(store);
        let history = History::default();
        let mut store = Store::open(&path, end, &history)?;
        let samples = history.samples.lock().unwrap();
        assert_eq!(samples.len(), HISTORY_LIMIT);
        assert_eq!(samples.front().unwrap().at, DAY + 11);
        assert_eq!(samples.back().unwrap().at, end);
        assert!(samples.iter().map(|s| s.at).is_sorted());
        drop(samples);
        store.prepare(&path, end + DAY)?;
        assert_eq!(store.live.len(), 1);
        store.append(&reading(end + DAY))?;
        assert_eq!(store.file.metadata()?.len(), MAX_BYTES);
        drop(store);
        let bytes = fs::read(&path)?;
        assert_eq!(
            bytes[MAGIC.len()..]
                .as_chunks::<SLOT>()
                .0
                .iter()
                .filter(|row| row.iter().any(|&n| n != 0))
                .count(),
            2
        );
        assert_eq!(fs::read_dir(dir.path())?.count(), 1);
        Ok(())
    }

    #[test]
    fn restart_discards_expired_future_corrupt_and_partial_records() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("test.db.resources");
        let mut bytes = MAGIC.to_vec();
        let mut broken = encode(&reading(DAY + 5))?;
        broken[32] ^= 1;
        bytes.extend(encode(&reading(DAY - 1))?);
        bytes.extend(encode(&reading(DAY))?);
        bytes.extend(broken);
        bytes.extend(encode(&reading(DAY + 10))?);
        bytes.extend(encode(&reading(2 * DAY + 1))?);
        bytes.extend_from_slice(&broken[..100]);
        fs::write(&path, bytes)?;
        let history = History::default();
        let mut store = Store::open(&path, 2 * DAY, &history)?;
        let restored: Vec<_> = history
            .samples
            .lock()
            .unwrap()
            .iter()
            .map(|s| s.at)
            .collect();
        assert_eq!(restored, [DAY, DAY + 10]);
        assert_eq!(
            store.file.metadata()?.len() as usize,
            MAGIC.len() + 5 * SLOT + 100
        );
        store.prepare(&path, 2 * DAY)?;
        drop(store);
        let bytes = fs::read(&path)?;
        assert_eq!(bytes.len(), MAGIC.len() + 5 * SLOT);
        for i in [0, 2, 4] {
            let pos = MAGIC.len() + i * SLOT;
            assert_eq!(bytes[pos..pos + SLOT], [0; SLOT]);
        }
        Ok(())
    }

    #[test]
    fn long_outage_or_clock_rollback_resets_the_file_before_reuse() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let db = dir.path().join("test.db");
        let mut writer = Writer::new(&db);
        let history = History::default();
        for at in [DAY, DAY + 5, DAY + 10, 2 * DAY + 11, DAY + 2] {
            writer.record(&history, reading(at));
            assert!(history.persistent.load(Ordering::Relaxed));
            if at == 2 * DAY + 11 || at == DAY + 2 {
                let len = writer.store.as_ref().unwrap().file.metadata()?.len();
                assert_eq!(len as usize, MAGIC.len() + SLOT);
                assert_eq!(history.samples.lock().unwrap().len(), 1);
            }
        }
        let path = writer.path.clone();
        drop(writer);
        let recovered = History::default();
        let _store = Store::open(&path, DAY + 10, &recovered)?;
        let samples = recovered.samples.lock().unwrap();
        assert_eq!(samples.len(), 1);
        assert_eq!(samples[0].at, DAY + 2);
        Ok(())
    }

    #[test]
    fn inaccessible_file_keeps_sampling_and_recovers_without_a_restart() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let mut writer = Writer::new(&dir.path().join("test.db"));
        let history = History::default();
        let lock = Store::open(&writer.path, DAY, &History::default())?;
        writer.record(&history, reading(DAY));
        assert!(!history.persistent.load(Ordering::Relaxed));
        assert_eq!(history.samples.lock().unwrap().len(), 1);
        drop(lock);
        writer.record(&history, reading(DAY + 5));
        assert!(history.persistent.load(Ordering::Relaxed));
        let path = writer.path.clone();
        drop(writer);
        let recovered = History::default();
        let _store = Store::open(&path, DAY + 5, &recovered)?;
        let samples = recovered.samples.lock().unwrap();
        assert_eq!(samples.len(), 2);
        assert_eq!(samples[0].at, DAY);
        assert_eq!(samples[1].at, DAY + 5);
        Ok(())
    }
}
