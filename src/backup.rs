//! Back up the SQLite snapshot including WAL changes. Rotate only this database's Rust snapshots.
use crate::storage::Connection;
use crate::{db::*, *};
use rusqlite::OpenFlags;
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};
struct Store {
    dir: PathBuf,
    prefix: String,
    interval: i64,
    keep: usize,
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
        let digest = hex::encode(Sha256::digest(path.as_os_str().as_encoded_bytes()));
        let prefix = format!("bitapi-rust-{}-", &digest[..16]);
        let interval = int(&setting(c, "backup_interval", json!(86400))?);
        let keep = int(&setting(c, "backup_keep", json!(7))?).max(0) as usize;
        Ok(Self {
            dir,
            prefix,
            interval,
            keep,
        })
    }
    fn files(&self) -> Result<Vec<Value>> {
        let mut files = vec![];
        if !self.dir.try_exists().map_err(io)? {
            return Ok(files);
        }
        for item in fs::read_dir(&self.dir).map_err(io)? {
            let item = item.map_err(io)?;
            let Ok(name) = item.file_name().into_string() else {
                continue;
            };
            let Some(part) = name
                .strip_prefix(&self.prefix)
                .and_then(|v| v.strip_suffix(".db"))
            else {
                continue;
            };
            let Some((stamp, nonce)) = part.split_once('-') else {
                continue;
            };
            if stamp.parse::<u64>().is_err()
                || nonce.len() != 16
                || !nonce.bytes().all(|b| b.is_ascii_hexdigit())
                || !item.file_type().map_err(io)?.is_file()
            {
                continue;
            }
            let info = item.metadata().map_err(io)?;
            let t = info
                .modified()
                .map_err(io)?
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs_f64();
            files.push(json!({"name":name,"mtime":t,"size":info.len()}));
        }
        files.sort_unstable_by(|a, b| num(&b["mtime"]).total_cmp(&num(&a["mtime"])));
        Ok(files)
    }
    fn status(&self) -> Result<Value> {
        let files = self.files()?;
        let latest = files.first();
        let next = latest
            .filter(|_| self.interval > 0)
            .map(|f| num(&f["mtime"]) + self.interval as f64);
        Ok(
            json!({"dir":self.dir,"latest":latest,"count":files.len(),"total_size":files.iter().map(|v|int(&v["size"])).sum::<i64>(),
            "next_at":next,"interval":self.interval,"keep":self.keep}),
        )
    }
    fn save(&self, c: &Connection) -> Result<Value> {
        #[cfg(unix)]
        let dir_existed = self.dir.exists();
        fs::create_dir_all(&self.dir).map_err(io)?;
        #[cfg(unix)]
        if !dir_existed {
            use std::os::unix::fs::PermissionsExt;
            if let Err(e) = fs::set_permissions(&self.dir, fs::Permissions::from_mode(0o700)) {
                eprintln!("bit-api: backup dir chmod 0700 failed: {e}");
            }
        }
        let name = format!("{}{}-{}.db", self.prefix, now(), auth::random_hex::<8>());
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
            {
                let backup = rusqlite::backup::Backup::new(c.local()?, &mut dest)?;
                backup.run_to_completion(256, Duration::from_millis(2), None)?;
            }
            if dest.query_row("PRAGMA quick_check", [], |row| row.get::<_, String>(0))? != "ok" {
                return Err(Error::internal());
            }
            drop(dest);
            fs::rename(&temp, &path).map_err(io)?;
            Ok(())
        })();
        if let Err(e) = saved {
            let _ = fs::remove_file(&temp);
            return Err(e);
        }
        let mut pruned = 0;
        if self.keep > 0 {
            for old in self
                .files()?
                .iter()
                .filter(|v| v["name"] != name)
                .skip(self.keep - 1)
            {
                fs::remove_file(self.dir.join(text(&old["name"]))).map_err(io)?;
                pruned += 1;
            }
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
    let store = Store::open(app, c)?;
    let _guard = match app.backup_lock.try_lock() {
        Ok(guard) => guard,
        Err(std::sync::TryLockError::WouldBlock) if !manual => return Ok(Value::Null),
        Err(std::sync::TryLockError::WouldBlock) => return Err(Error::conflict("正在备份数据库")),
        Err(_) => return Err(Error::internal()),
    };
    if !manual {
        if store.interval <= 0 {
            return Ok(Value::Null);
        }
        let status = store.status()?;
        if num(&status["next_at"]) > now() as f64 {
            return Ok(Value::Null);
        }
    }
    store.save(c).inspect_err(|_| {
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
