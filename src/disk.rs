//! Byte budgets for replaceable files and admission control for durable records.
//! Never put a filesystem or database hard stop in the settlement path.
use crate::{App, Error, Result, db::scalar, now, opt, privacy::Vault, storage::Connection};
use axum::http::StatusCode;
use serde::Serialize;
use std::{path::Path, time::Duration};

mod cleanup;
pub(crate) use cleanup::expired_status;

pub use crate::market::is_transient_directory as is_plugin_transient_directory;

const GIB: u64 = 1 << 30;

pub fn budget(area: &str, default_bytes: u64) -> u64 {
    opt(&format!("{area}_MAX_BYTES"), "")
        .trim()
        .parse()
        .unwrap_or(default_bytes)
}

fn reserve() -> u64 {
    opt("DISK_RESERVE_BYTES", "").trim().parse().unwrap_or(GIB)
}

fn free(path: &Path) -> Option<u64> {
    let dir = if path.as_os_str().is_empty() {
        Path::new(".")
    } else {
        path
    };
    fs4::statvfs(dir).ok().map(|space| space.available_space())
}

/// Bytes available to a new optional write, after retaining the safety margin.
pub fn available(path: &Path) -> u64 {
    available_after(path, reserve())
}

// A dedicated plugin volume need not hold space for database settlements.
// Shared storage keeps the global reserve unless explicitly configured.
pub(crate) fn plugin_available(path: &Path) -> u64 {
    let margin = opt("PLUGIN_DISK_RESERVE_BYTES", "")
        .trim()
        .parse()
        .unwrap_or_else(|_| reserve());
    available_after(path, margin)
}

fn available_after(path: &Path, margin: u64) -> u64 {
    free(path).unwrap_or_default().saturating_sub(margin)
}

pub fn has_space(path: &Path, extra: u64) -> bool {
    free(path).is_some_and(|left| fits(left, reserve(), extra))
}

fn fits(left: u64, margin: u64, extra: u64) -> bool {
    left.checked_sub(margin)
        .is_some_and(|usable| usable >= extra)
}

fn full() -> Error {
    Error::new(
        StatusCode::INSUFFICIENT_STORAGE,
        "存储容量不足，请联系管理员检查数据库和磁盘空间".into(),
    )
    .with_code("storage_capacity")
}

fn directory(c: &Connection) -> Option<&Path> {
    c.local()
        .ok()?
        .path()
        .filter(|s| !s.is_empty())
        .and_then(|s| Path::new(s).parent())
}

pub(crate) fn ensure_local(c: &Connection, extra: u64) -> Result<()> {
    if directory(c).is_some_and(|dir| !has_space(dir, extra)) {
        return Err(full());
    }
    Ok(())
}

// Files containing reusable SQLite pages can stay large after cleanup. These
// pages are available for the next write, so only count live pages here.
fn sqlite_used(c: &Connection) -> Result<u64> {
    let bytes = scalar(
        c,
        "SELECT (page_count-freelist_count)*page_size
        FROM pragma_page_count,pragma_freelist_count,pragma_page_size",
        [],
    )?;
    Ok(bytes.max(0) as u64)
}

// WAL belongs to the whole cluster, including segments retained for recovery.
// A normal application role may not have permission to list it. Do not try to
// reclaim files or change the cluster's configuration from a request worker.
fn postgres_wal(c: &Connection) -> Result<(Option<u64>, u64)> {
    // PG checks permissions even for a FROM function in a skipped CASE arm.
    let (can_read, default) = c.query_row(
        "SELECT pg_catalog.has_function_privilege('pg_catalog.pg_ls_waldir()', 'EXECUTE')::int,
            pg_catalog.pg_size_bytes(current_setting('max_wal_size')),
            pg_catalog.pg_size_bytes(current_setting('wal_keep_size'))",
        [],
        |r| {
            let allowed = r.get::<i64>(0)? != 0;
            let target = r.get::<i64>(1)? as u64;
            let keep = r.get::<i64>(2)? as u64;
            let default = (4 * GIB).max(target.saturating_mul(2).saturating_add(keep));
            Ok((allowed, default))
        },
    )?;
    let used = if can_read {
        Some(scalar(
            c,
            "SELECT coalesce(sum(size),0)::bigint FROM pg_catalog.pg_ls_waldir()",
            [],
        )? as u64)
    } else {
        None
    };
    Ok((used, budget("POSTGRES_WAL", default)))
}

#[derive(Clone, Copy, Serialize)]
pub(crate) struct Capacity {
    checked_at: i64,
    postgres: bool,
    database_bytes: u64,
    database_max_bytes: u64,
    wal_bytes: Option<u64>,
    wal_max_bytes: Option<u64>,
    available_bytes: Option<u64>,
    reserve_bytes: u64,
}

impl Capacity {
    pub(crate) fn read(c: &Connection, vault: &Vault) -> Result<Self> {
        let postgres = c.is_postgres();
        // Only a known local mount can tell us about a PostgreSQL server's disk.
        // A remote server can share neither this cwd nor this host's filesystem.
        let volume = opt("POSTGRES_VOLUME", "");
        let dir = if postgres {
            (!volume.is_empty()).then(|| Path::new(&volume))
        } else {
            directory(c)
        };
        let available_bytes = dir
            .map(|path| {
                free(path).ok_or_else(|| {
                    Error::bad("无法读取数据库卷可用空间，请核对数据目录和 BITAPI_POSTGRES_VOLUME")
                })
            })
            .transpose()?;
        let database_bytes = if postgres {
            // pg_total_relation_size includes indexes and TOAST. Do not charge
            // unrelated schemas in a shared PostgreSQL database to this site.
            scalar(
                c,
                "SELECT coalesce(sum(pg_total_relation_size(t.oid)),0)::bigint
                FROM pg_class t JOIN pg_namespace n ON t.relnamespace=n.oid
                WHERE n.nspname IN ('bitapi','bitapi_privacy') AND t.relkind='r'",
                [],
            )? as u64
        } else {
            sqlite_used(c)?.saturating_add(vault.run(sqlite_used)?)
        };
        let (wal_bytes, wal_max_bytes) = if postgres {
            let (used, limit) = postgres_wal(c)?;
            (used, Some(limit))
        } else {
            (None, None)
        };
        Ok(Self {
            checked_at: now(),
            postgres,
            database_bytes,
            database_max_bytes: budget("DB", 64 * GIB),
            wal_bytes,
            wal_max_bytes,
            available_bytes,
            reserve_bytes: reserve(),
        })
    }

    fn blocked(self) -> bool {
        self.database_bytes >= self.database_max_bytes
            || self
                .wal_bytes
                .zip(self.wal_max_bytes)
                .is_some_and(|(used, limit)| used >= limit)
            || self
                .available_bytes
                .is_some_and(|bytes| bytes <= self.reserve_bytes)
    }
}

impl App {
    pub(crate) fn admit_growth(&self) -> Result<()> {
        if self
            .capacity
            .lock()
            .map_err(|_| Error::internal())?
            .blocked()
        {
            return Err(full());
        }
        Ok(())
    }

    pub(crate) fn storage_status(&self) -> Result<serde_json::Value> {
        let reading = *self.capacity.lock().map_err(|_| Error::internal())?;
        let mut status = serde_json::json!(reading);
        status["blocked"] = serde_json::json!(reading.blocked());
        Ok(status)
    }
}

fn reclaim(c: &Connection) -> Result<()> {
    if !c.is_postgres() && scalar(c, "PRAGMA auto_vacuum", [])? == 2 {
        // SQLite emits one row per reclaimed page. execute_batch only steps once.
        let mut statement = c.local()?.prepare("PRAGMA incremental_vacuum(256)")?;
        let mut pages = statement.query([])?;
        while pages.next()?.is_some() {}
    }
    Ok(())
}

pub(crate) async fn watch(app: App) {
    let mut tick = tokio::time::interval(Duration::from_secs(10));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_cleanup = None;
    loop {
        tick.tick().await;
        let worker = app.clone();
        let clean = last_cleanup
            .is_none_or(|t: std::time::Instant| t.elapsed() >= Duration::from_secs(600));
        if clean {
            last_cleanup = Some(std::time::Instant::now());
        }
        if let Err(e) = app
            .db
            .run(move |c| {
                if clean {
                    let result = cleanup::expired(c, now())
                        .and_then(|_| reclaim(c))
                        .and_then(|_| worker.vault.run(reclaim));
                    if let Err(e) = result {
                        eprintln!("Temporary record maintenance failed: {e}");
                    }
                }
                let next = Capacity::read(c, &worker.vault)?;
                let mut current = worker.capacity.lock().map_err(|_| Error::internal())?;
                if next.blocked() != current.blocked() {
                    eprintln!("Storage admission limit reached: {}", next.blocked());
                }
                *current = next;
                Ok(())
            })
            .await
        {
            eprintln!("Storage capacity check failed: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admission_keeps_space_for_pending_writes_and_never_wraps() {
        assert!(fits(30, 20, 10));
        assert!(!fits(30, 20, 11));
        assert!(!fits(19, 20, 0));
        assert!(!fits(u64::MAX, 1, u64::MAX));
        let mut reading = Capacity {
            checked_at: 1,
            postgres: false,
            database_bytes: 9,
            database_max_bytes: 10,
            wal_bytes: None,
            wal_max_bytes: None,
            available_bytes: Some(21),
            reserve_bytes: 20,
        };
        assert!(!reading.blocked());
        reading.database_bytes = 10;
        assert!(reading.blocked());
        reading.database_bytes = 9;
        reading.available_bytes = Some(20);
        assert!(reading.blocked());
        reading.available_bytes = Some(25);
        assert!(!reading.blocked());
        reading.postgres = true;
        reading.wal_max_bytes = Some(20);
        assert!(!reading.blocked());
        reading.wal_bytes = Some(20);
        assert!(reading.blocked());
        reading.wal_bytes = Some(19);
        assert!(!reading.blocked());
    }

    #[test]
    fn reclaimed_pages_restore_sqlite_capacity() -> Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(
            "CREATE TABLE scratch(payload BLOB);
            INSERT INTO scratch VALUES(zeroblob(262144));",
        )?;
        let before = sqlite_used(&c)?;
        c.execute("DELETE FROM scratch", [])?;
        assert!(before - sqlite_used(&c)? > 200_000);
        let free = scalar(&c, "PRAGMA freelist_count", [])?;
        assert!(free > 1);
        reclaim(&c)?;
        assert_eq!(
            scalar(&c, "PRAGMA freelist_count", [])?,
            (free - 256).max(0)
        );
        Ok(())
    }

    #[tokio::test]
    #[ignore = "disposable PostgreSQL only"]
    async fn postgres_wal_skips_restricted_roles_and_measures_cluster_files() -> Result<()> {
        let url = std::env::var("BITAPI_PG_TEST_URL").unwrap();
        let db = crate::test_postgres::test_database(&url).await;
        let c = Connection::postgres(db.as_str())?;
        let (used, limit) = postgres_wal(&c)?;
        assert!(used.is_some_and(|bytes| bytes > 0));
        assert!(limit >= 4 * GIB);
        c.execute_batch("SET ROLE pg_read_all_data")?;
        assert_eq!(postgres_wal(&c)?, (None, limit));
        c.execute_batch("RESET ROLE")?;
        assert!(postgres_wal(&c)?.0.is_some());
        Ok(())
    }
}
