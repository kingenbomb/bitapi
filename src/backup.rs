//! Back up the SQLite snapshot including WAL changes. Rotate only this database's Rust snapshots.
use crate::storage::Connection;
use crate::{db::*, *};
use rusqlite::{OpenFlags, backup::StepResult};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Instant, UNIX_EPOCH},
};
struct Store {
    dir: PathBuf,
    prefix: String,
    interval: i64,
    keep: usize,
    max_bytes: u64,
}
#[derive(serde::Serialize)]
struct Snapshot {
    name: String,
    mtime: f64,
    size: u64,
}
#[derive(Default)]
struct Inventory {
    snapshots: Vec<Snapshot>,
    partial_bytes: u64,
}
fn capacity_error() -> Error {
    Error::new(
        StatusCode::INSUFFICIENT_STORAGE,
        "备份容量或磁盘可用空间不足，未轮换已有备份".into(),
    )
}
fn io(_: std::io::Error) -> Error {
    Error::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        "无法访问备份目录或文件".into(),
    )
}
impl Store {
    fn open(app: &App, c: &Connection) -> Result<Self> {
        let path = app.cfg.path.canonicalize().map_err(io)?;
        let output = opt("BACKUP_DIR", "");
        let dir = if output.is_empty() {
            path.parent().unwrap_or(Path::new(".")).join("backups")
        } else {
            PathBuf::from(output)
        };
        let digest = crate::sha256_hex(path.as_os_str().as_encoded_bytes());
        let prefix = format!("bitapi-rust-{}-", &digest[..16]);
        let interval = int(&setting(c, "backup_interval", json!(86400))?);
        let keep = int(&setting(c, "backup_keep", json!(7))?).max(0) as usize;
        Ok(Self {
            dir,
            prefix,
            interval,
            keep,
            max_bytes: disk::budget("BACKUP", 16 * 1024 * 1024 * 1024),
        })
    }
    fn inventory(&self, cleanup_at: Option<u64>) -> Result<Inventory> {
        let mut files = Inventory::default();
        if !self.dir.try_exists().map_err(io)? {
            return Ok(files);
        }
        for item in fs::read_dir(&self.dir).map_err(io)? {
            let item = item.map_err(io)?;
            let Ok(name) = item.file_name().into_string() else {
                continue;
            };
            let Some((part, ext)) = name
                .strip_prefix(&self.prefix)
                .and_then(|v| v.split_once('.'))
            else {
                continue;
            };
            let Some((stamp, nonce)) = part.split_once('-') else {
                continue;
            };
            if !matches!(
                ext,
                "db" | "partial" | "partial-journal" | "partial-wal" | "partial-shm"
            ) || !stamp.bytes().all(|b| b.is_ascii_digit())
                || nonce.len() != 16
                || !nonce.bytes().all(|b| b.is_ascii_hexdigit())
            {
                continue;
            }
            let Ok(stamp) = stamp.parse::<u64>() else {
                continue;
            };
            // DirEntry metadata never follows symlinks. A status read may race
            // publication of a partial file or removal of its journal.
            let info = match item.metadata() {
                Ok(info) if info.is_file() => info,
                Ok(_) => continue,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(io(e)),
            };
            let modified = info.modified().map_err(io)?.duration_since(UNIX_EPOCH).ok();
            if ext == "db" {
                files.snapshots.push(Snapshot {
                    name,
                    mtime: modified.unwrap_or_default().as_secs_f64(),
                    size: info.len(),
                });
            } else if let Some(cutoff) = cleanup_at.and_then(|at| at.checked_sub(86400))
                && stamp <= cutoff
                && modified.is_some_and(|t| t.as_secs() <= cutoff)
            {
                // Only the lock holder may reap a previous process's abandoned work.
                fs::remove_file(item.path()).map_err(io)?;
            } else {
                files.partial_bytes = files.partial_bytes.saturating_add(info.len());
            }
        }
        files
            .snapshots
            .sort_unstable_by(|a, b| b.mtime.total_cmp(&a.mtime));
        Ok(files)
    }
    fn next(&self, files: &Inventory) -> Option<f64> {
        files
            .snapshots
            .first()
            .filter(|_| self.interval > 0)
            .map(|f| f.mtime + self.interval as f64)
    }
    fn status(&self) -> Result<Value> {
        let files = self.inventory(None)?;
        let total = files.snapshots.iter().map(|v| v.size).sum::<u64>();
        Ok(
            json!({"dir":self.dir,"latest":files.snapshots.first(),"count":files.snapshots.len(),
            "total_size":total,"max_bytes":self.max_bytes,"partial_bytes":files.partial_bytes,
            "next_at":self.next(&files),"interval":self.interval,"keep":self.keep}),
        )
    }
    // The old set stays on disk until the new snapshot has passed quick_check.
    // Count only the copies that will remain against the final size budget.
    fn plan(&self, files: &Inventory, available: u64) -> (usize, u64) {
        let retained = if self.keep == 0 {
            files.snapshots.len()
        } else {
            (self.keep - 1).min(files.snapshots.len())
        };
        let budget = files.snapshots[..retained].iter().fold(
            self.max_bytes.saturating_sub(files.partial_bytes),
            |remaining, v| remaining.saturating_sub(v.size),
        );
        (retained, budget.min(available))
    }
    fn copy(&self, source: &rusqlite::Connection, dest: &mut rusqlite::Connection) -> Result<()> {
        // run_to_completion retries lock conflicts forever. Use the source
        // connection's wait policy, without timing out a progressing large copy.
        let timeout = source.query_row("PRAGMA busy_timeout", [], |row| row.get(0))?;
        let mut progress = Instant::now();
        let backup = rusqlite::backup::Backup::new(source, dest)?;
        loop {
            match backup.step(256) {
                Ok(StepResult::Done) => return Ok(()),
                Ok(StepResult::More) => progress = Instant::now(),
                Ok(_) if progress.elapsed() >= Duration::from_millis(timeout) => {
                    return Err(Error::conflict("数据库备份等待锁超时，请稍后重试"));
                }
                Ok(_) => {}
                Err(e) if e.sqlite_error_code() == Some(rusqlite::ErrorCode::DiskFull) => {
                    return Err(capacity_error());
                }
                Err(e) => return Err(e.into()),
            }
            // Other writers can consume the reserve while a snapshot is copied.
            if !disk::has_space(&self.dir, 0) {
                return Err(capacity_error());
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    fn save(&self, c: &Connection, files: &Inventory) -> Result<Value> {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&self.dir).map_err(io)?;
        let (retained, limit) = self.plan(files, disk::available(&self.dir));
        let source = c.local()?;
        let page_size = source.query_row("PRAGMA page_size", [], |row| row.get::<_, u64>(0))?;
        // page_count includes committed pages still in WAL, unlike file metadata.
        let pages = source.query_row("PRAGMA page_count", [], |row| row.get::<_, u64>(0))?;
        let max_pages = (limit / page_size).min(u32::MAX as u64 - 1);
        if max_pages == 0 || pages > max_pages {
            return Err(capacity_error());
        }
        let name = format!(
            "{}{}-{}.db",
            self.prefix,
            now(),
            crate::identifiers::random_hex::<8>()
        );
        let path = self.dir.join(&name);
        let temp = path.with_extension("partial");
        let mut opts = fs::OpenOptions::new();
        opts.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        drop(opts.open(&temp).map_err(io)?);
        let saved = (|| -> Result<()> {
            let mut dest =
                rusqlite::Connection::open_with_flags(&temp, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
            // The online source can grow between steps. Limit only the temporary copy.
            dest.pragma_update(None, "page_size", page_size)?;
            dest.pragma_update(None, "max_page_count", max_pages)?;
            self.copy(source, &mut dest)?;
            if dest.query_row("PRAGMA quick_check", [], |row| row.get::<_, String>(0))? != "ok" {
                return Err(Error::internal());
            }
            drop(dest);
            if temp.metadata().map_err(io)?.len() > limit || !disk::has_space(&self.dir, 0) {
                return Err(capacity_error());
            }
            fs::rename(&temp, &path).map_err(io)?;
            Ok(())
        })();
        if let Err(e) = saved {
            let _ = fs::remove_file(&temp);
            return Err(e);
        }
        let mut pruned = 0;
        for old in &files.snapshots[retained..] {
            fs::remove_file(self.dir.join(&old.name)).map_err(io)?;
            pruned += 1;
        }
        Ok(
            json!({"ok":true,"name":name,"size":path.metadata().map_err(io)?.len(),"pruned":pruned,"status":self.status()?}),
        )
    }
}
pub fn run(app: &App, c: &Connection, manual: bool) -> Result<Value> {
    if c.is_postgres() {
        return if manual {
            Err(Error::bad("PostgreSQL 请使用 pg_dump 或托管备份"))
        } else {
            Ok(Value::Null)
        };
    }
    let _guard = match app.backup_lock.try_lock() {
        Ok(guard) => guard,
        Err(std::sync::TryLockError::WouldBlock) if !manual => return Ok(Value::Null),
        Err(std::sync::TryLockError::WouldBlock) => return Err(Error::conflict("正在备份数据库")),
        Err(_) => return Err(Error::internal()),
    };
    let execute = || {
        let store = Store::open(app, c)?;
        let at = now();
        let files = store.inventory(Some(at as u64))?;
        if !manual
            && (store.interval <= 0 || store.next(&files).is_some_and(|next| next > at as f64))
        {
            return Ok(Value::Null);
        }
        store.save(c, &files)
    };
    execute().inspect_err(|_| {
        app.alert(
            "backup.failed",
            "db",
            "数据库备份失败",
            "请检查备份目录与剩余空间",
            json!({"manual":manual}),
        )
    })
}
pub fn status(app: &App, c: &Connection) -> Result<Value> {
    if c.is_postgres() {
        return Ok(
            json!({"driver":"postgresql","external":true,"interval":0,"keep":0,"count":0,"total_size":0,"latest":null,"next_at":null}),
        );
    }
    Store::open(app, c)?.status()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(dir: &Path) -> Store {
        Store {
            dir: dir.to_owned(),
            prefix: "bitapi-rust-0123456789abcdef-".into(),
            interval: 0,
            keep: 1,
            max_bytes: 100,
        }
    }

    #[test]
    fn online_copy_honors_lock_timeout_and_maps_sqlite_full() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let store = store(dir.path());
        let source = rusqlite::Connection::open_in_memory()?;
        let mut target = rusqlite::Connection::open_in_memory()?;
        source.busy_timeout(Duration::ZERO)?;
        source.execute_batch(
            "CREATE TABLE data(v BLOB); BEGIN; INSERT INTO data VALUES(zeroblob(65536));",
        )?;
        assert_eq!(
            store.copy(&source, &mut target).unwrap_err().0,
            StatusCode::CONFLICT
        );
        source.execute_batch("COMMIT")?;
        target.pragma_update(None, "max_page_count", 2)?;
        assert_eq!(
            store.copy(&source, &mut target).unwrap_err().0,
            StatusCode::INSUFFICIENT_STORAGE
        );
        target.pragma_update(None, "max_page_count", 100)?;
        store.copy(&source, &mut target)?;
        assert_eq!(
            target.query_row("SELECT length(v) FROM data", [], |r| r.get::<_, i64>(0))?,
            65536
        );
        Ok(())
    }

    #[test]
    fn interrupted_work_requires_owner_and_both_expiry_times() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let store = store(dir.path());
        let cutoff = 1_700_000_000;
        let file = |name: &str, modified: u64| -> std::io::Result<PathBuf> {
            let path = dir.path().join(name);
            fs::write(&path, b"ab")?;
            fs::File::options()
                .write(true)
                .open(&path)?
                .set_modified(UNIX_EPOCH + Duration::from_secs(modified))?;
            Ok(path)
        };
        let base = format!("{}{cutoff}-0123456789abcdef", store.prefix);
        let stale = file(&format!("{base}.partial"), cutoff)?;
        let journal = file(&format!("{base}.partial-journal"), cutoff)?;
        let keep = [
            file(&format!("{base}.db"), cutoff)?,
            file(&format!("{base}.partial-other"), cutoff)?,
            file(&format!("{base}.partial-wal"), cutoff + 1)?,
            file(
                &format!("{}1700000001-0123456789abcdef.partial", store.prefix),
                cutoff,
            )?,
            file(
                "bitapi-rust-ffffffffffffffff-1700000000-0123456789abcdef.partial",
                cutoff,
            )?,
            file(&format!("{}{cutoff}-short.partial", store.prefix), cutoff)?,
        ];
        assert_eq!(store.status()?["partial_bytes"], 8);
        assert!(stale.exists() && journal.exists());
        let files = store.inventory(Some(cutoff + 86400))?;
        assert!(!stale.exists() && !journal.exists());
        assert!(keep.iter().all(|path| path.exists()));
        assert_eq!(files.partial_bytes, 4);
        assert_eq!(files.snapshots.len(), 1);
        Ok(())
    }

    #[test]
    fn final_budget_never_credits_rotated_files_to_staging_space() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let mut store = store(dir.path());
        let old = dir
            .path()
            .join(format!("{}1700000000-0123456789abcdef.db", store.prefix));
        fs::write(&old, [0u8; 80])?;
        let files = store.inventory(None)?;
        assert_eq!(store.plan(&files, 40), (0, 40));
        assert_eq!(store.plan(&files, 200), (0, 100));
        let c = Connection::open_in_memory()?;
        c.execute_batch("CREATE TABLE sample(id INTEGER)")?;
        let error = store.save(&c, &files).unwrap_err();
        assert_eq!(error.0, StatusCode::INSUFFICIENT_STORAGE);
        assert_eq!(fs::read(old)?, vec![0u8; 80]);
        assert_eq!(fs::read_dir(dir.path())?.count(), 1);
        store.keep = 0;
        assert_eq!(store.plan(&files, 200), (1, 20));
        store.max_bytes = 0;
        assert_eq!(store.plan(&files, 200), (1, 0));
        Ok(())
    }
}
