//! Database connections are accessed off the async executor. Only the owner of a write transaction commits.
use crate::storage::{Connection, Params};
use crate::{Error, Result, int, now};
use bytes::Bytes;
use rusqlite::{params, types::ValueRef};
use serde_json::{Map, Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak},
    time::Duration,
};
use tokio::sync::{OnceCell, OwnedSemaphorePermit, Semaphore};

#[cfg(feature = "indexed-usage")]
pub(crate) const INDEXED_USAGE:&str="ALTER TABLE usage_logs ADD COLUMN request_id TEXT;
                    DROP INDEX idx_usage_request_user;
                    CREATE INDEX idx_usage_request_user ON usage_logs((coalesce(nullif(request_id,''),CASE WHEN json_valid(pricing_snapshot) THEN json_extract(pricing_snapshot,'$.request_id') END)), user_id);
                    CREATE UNIQUE INDEX ix_usage_idempotency ON usage_logs(user_id,request_id) WHERE request_id IS NOT NULL;";

type PendingReports = HashMap<String, Weak<OnceCell<Result<Bytes>>>>;
const DB_SLOTS: usize = 8;
const REPORT_SLOTS: usize = 3;
const REPORT_CAPACITY: usize = 128;
const BOOKING_CAPACITY: usize = 128;
const KEY_GROUP_CUTOVER: &str = "api_key_group_cutover_v1";

#[derive(Clone)]
pub struct Db {
    pub(crate) meters: Option<Arc<crate::wallet::Journal>>,
    target: Arc<Target>,
    pool: Arc<Mutex<Vec<Connection>>>,
    slots: Arc<Semaphore>,
    portal: Arc<Semaphore>,
    reports: Arc<Semaphore>,
    report_queue: Arc<Semaphore>,
    pending: Arc<Mutex<PendingReports>>,
    bookings: Arc<Semaphore>,
    booking_queue: Arc<Semaphore>,
}
enum Target {
    Local(PathBuf),
    Postgres(String),
}
fn connect(target: &Target) -> Result<Connection> {
    let path = match target {
        Target::Local(path) => path,
        Target::Postgres(url) => return Connection::postgres(url),
    };
    let conn = Connection::open(path)?;
    conn.busy_timeout(Duration::from_secs(10))?;
    // A committed primary receipt permits deletion from the local journal.
    // Do not acknowledge a less durable write than the journal itself.
    conn.execute_batch("PRAGMA foreign_keys=ON; PRAGMA synchronous=FULL;")?;
    Ok(conn)
}
impl Db {
    pub fn open(path: &Path, group: &str) -> Result<Self> {
        Self::open_target(Target::Local(path.into()), group, false)
    }
    pub(crate) fn postgres(url: &str, group: &str, require_existing: bool) -> Result<Self> {
        Self::open_target(Target::Postgres(url.into()), group, require_existing)
    }
    fn open_target(target: Target, group: &str, require_existing: bool) -> Result<Self> {
        let c = connect(&target)?;
        let empty = if c.is_postgres() {
            !crate::storage::schema::exists(&c)?
        } else {
            let objects: i64 = c.query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
            [],
            |r| r.get(0),
        )?;
            objects == 0
        };
        if empty {
            if require_existing {
                return Err(Error::bad("未找到既有 bitapi 数据库，请先执行离线导入"));
            }
            if !c.is_postgres() {
                c.execute_batch("PRAGMA journal_mode=WAL;")?;
            }
            write(&c, |tx| {
                if c.is_postgres() {
                    crate::storage::schema::create(tx)?;
                } else {
                    tx.execute_batch(include_str!("schema.sql"))?;
                    #[cfg(feature = "indexed-usage")]
                    tx.execute_batch(INDEXED_USAGE)?;
                    tx.execute_batch(crate::edition::current().schema)?;
                }
                tx.execute("INSERT INTO groups(name,supported_models,key_access,billing_policy,concurrency_limit,is_default,created_at) VALUES(?,'[\"*\"]','public','free',20,1,?)",params![group,now()])?;
                put_setting(tx, KEY_GROUP_CUTOVER, &json!(true))?;
                put_setting(tx, "pool_usage_tracking_since", &json!(now()))?;
                Self::install_reports(tx)
            })?;
        } else {
            // Do not try to upgrade unknown or incomplete legacy schemas.
            #[cfg(feature = "indexed-usage")]
            c.prepare("SELECT request_id FROM usage_logs")?;
            for sql in crate::edition::current().schema_checks {
                c.prepare(sql)?;
            }
            for sql in [
                "SELECT password_hash,password_changed_at FROM users",
                "SELECT key,allowed_models FROM api_keys",
                "SELECT id,pricing_snapshot,upstream_account_id FROM usage_logs",
                "SELECT state,request_id FROM wallet_holds",
                "SELECT id,model_map,video_specs FROM channels",
                "SELECT secret,identity,proxy_id FROM accounts",
            ] {
                c.prepare(sql)?;
            }
            write(&c, |tx| {
                for (table, columns) in [
                    ("channels", &[("param_override", "TEXT")][..]),
                    (
                        "user_preferences",
                        &[
                            ("balance_enabled", "INTEGER NOT NULL DEFAULT 0"),
                            ("balance_threshold", "DOUBLE PRECISION"),
                            ("balance_email", "TEXT"),
                            ("balance_verification", "TEXT"),
                            ("balance_sent", "INTEGER NOT NULL DEFAULT 0"),
                            ("balance_retry_at", "BIGINT NOT NULL DEFAULT 0"),
                        ][..],
                    ),
                    (
                        "groups",
                        &[
                            ("key_access", "TEXT NOT NULL DEFAULT 'exclusive'"),
                            ("key_user_ids", "TEXT NOT NULL DEFAULT '[]'"),
                        ][..],
                    ),
                    (
                        "api_keys",
                        &[(
                            "route_group_id",
                            if tx.is_postgres() {
                                "BIGINT REFERENCES groups(id)"
                            } else {
                                "INTEGER REFERENCES groups(id)"
                            },
                        )][..],
                    ),
                    (
                        "personal_sessions",
                        &[("login_method", "TEXT"), ("last_active_at", "BIGINT")][..],
                    ),
                ] {
                    let sql = if tx.is_postgres() {
                        format!(
                            "SELECT column_name AS name FROM information_schema.columns WHERE table_schema='bitapi' AND table_name='{table}'"
                        )
                    } else {
                        format!("PRAGMA table_info({table})")
                    };
                    let cols = rows(tx, &sql, [])?;
                    for &(column, ty) in columns {
                        if !cols.iter().any(|r| r["name"] == column) {
                            tx.execute(
                                &format!("ALTER TABLE {table} ADD COLUMN {column} {ty}"),
                                [],
                            )?;
                        }
                    }
                }
                if tx.is_postgres() {
                    // Even CREATE INDEX IF NOT EXISTS takes a table lock. Only
                    // correctness-critical objects belong under the writer lock.
                    Self::install_projections(tx)
                } else {
                    Self::install_reports(tx)
                }
            })?;
        }
        let writers = if c.is_postgres() {
            DB_SLOTS - REPORT_SLOTS - 1
        } else {
            1
        };
        Ok(Self {
            meters: None,
            target: Arc::new(target),
            pool: Arc::new(Mutex::new(vec![c])),
            slots: Arc::new(Semaphore::new(DB_SLOTS)),
            portal: Arc::new(Semaphore::new(256)),
            reports: Arc::new(Semaphore::new(REPORT_SLOTS)),
            report_queue: Arc::new(Semaphore::new(REPORT_CAPACITY)),
            pending: Default::default(),
            bookings: Arc::new(Semaphore::new(writers)),
            booking_queue: Arc::new(Semaphore::new(BOOKING_CAPACITY)),
        })
    }
    // The marker travels with settings during a database import. Claim it and
    // retire the old credentials in the same transaction, before serving traffic.
    pub(crate) fn upgrade_key_groups(tx: &Connection) -> Result<()> {
        if tx.execute(
            "INSERT INTO settings(key,value) VALUES(?,'true') ON CONFLICT(key) DO NOTHING",
            [KEY_GROUP_CUTOVER],
        )? == 0
        {
            return Ok(());
        }
        if tx.is_postgres() {
            tx.execute_batch("ALTER TABLE groups ALTER COLUMN key_access SET DEFAULT 'exclusive'")?;
        } else if scalar(
            tx,
            "SELECT count(*) FROM pragma_table_info('groups') WHERE name='key_access' AND dflt_value=?",
            ["'assigned'"],
        )? != 0
        {
            // SQLite cannot change a column default in place. Keep the table,
            // including all group IDs referenced by historical rows.
            tx.execute_batch(
                "ALTER TABLE groups RENAME COLUMN key_access TO legacy_key_access;
                 ALTER TABLE groups ADD COLUMN key_access TEXT NOT NULL DEFAULT 'exclusive';
                 UPDATE groups SET key_access=legacy_key_access;
                 ALTER TABLE groups DROP COLUMN legacy_key_access;",
            )?;
        }
        // Old assignment-only groups had no individual grants. Never turn a
        // stale list from an inactive access mode into a new entitlement.
        tx.execute(
            "UPDATE groups SET key_access='exclusive',key_user_ids='[]' WHERE key_access='assigned'",
            [],
        )?;
        tx.execute(
            "UPDATE groups SET listed=0 WHERE listed<>0 OR listed IS NULL",
            [],
        )?;
        // Keep IDs, bindings and quota history. Only a display suffix survives.
        tx.execute(
            "UPDATE api_keys SET status='revoked', key=? || ':' || CAST(id AS TEXT) || ':' ||
             CASE WHEN length(key)>14 THEN substr(key,length(key)-3,4) ELSE '****' END",
            [format!("revoked:{}", crate::auth::random_hex::<16>())],
        )?;
        Ok(())
    }
    pub(crate) fn install_reports(c: &Connection) -> Result<()> {
        c.execute_batch(&crate::storage::indexes::definitions(c.is_postgres()))?;
        Self::install_projections(c)
    }
    fn install_projections(c: &Connection) -> Result<()> {
        crate::monitor::install_inventory(c)?;
        crate::reports::daily::install(c)
    }
    pub(crate) fn startup<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let pool = self.pool.lock().map_err(|_| Error::internal())?;
        f(pool.first().ok_or_else(Error::internal)?)
    }
    pub(crate) fn admit_portal(&self) -> Result<tokio::sync::SemaphorePermit<'_>> {
        self.portal.try_acquire().map_err(|_| Error::limited())
    }
    // Acquire before taking a connection. The guard must outlive HTTP cancellation
    // if the blocking task is already running.
    async fn limited<T: Send + 'static>(
        &self,
        lane: &Arc<Semaphore>,
        f: impl FnOnce(&Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (guard, slot) = tokio::time::timeout(Duration::from_secs(1), async {
            let guard = lane.clone().acquire_owned().await?;
            let slot = self.slots.clone().acquire_owned().await?;
            Ok::<_, tokio::sync::AcquireError>((guard, slot))
        })
        .await
        .map_err(|_| Error::limited())?
        .map_err(|_| Error::internal())?;
        self.execute(slot, move |c| {
            let _guard = guard;
            f(c)
        })
        .await
    }
    pub(crate) async fn report<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let _seat = self
            .report_queue
            .try_acquire()
            .map_err(|_| Error::limited())?;
        self.limited(&self.reports, f).await
    }
    // Share only concurrent, independently authorized reads. Encode once
    // on the database worker, including for a single large report.
    pub(crate) async fn shared_report(
        &self,
        key: String,
        f: impl FnOnce(&Connection) -> Result<Value> + Send + 'static,
    ) -> Result<Bytes> {
        let _seat = self
            .report_queue
            .try_acquire()
            .map_err(|_| Error::limited())?;
        let cell = {
            let mut map = self.pending.lock().map_err(|_| Error::internal())?;
            map.retain(|_, w| w.strong_count() > 0);
            let entry = map.entry(key).or_default();
            if let Some(cell) = entry.upgrade().filter(|c| c.get().is_none()) {
                cell
            } else {
                let cell = Arc::new(OnceCell::new());
                *entry = Arc::downgrade(&cell);
                cell
            }
        };
        cell.get_or_init(|| {
            self.limited(&self.reports, move |c| {
                serde_json::to_vec(&f(c)?)
                    .map(Bytes::from)
                    .map_err(|_| Error::internal())
            })
        })
        .await
        .clone()
    }
    pub(crate) async fn reserve<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let _seat = self
            .booking_queue
            .try_acquire()
            .map_err(|_| Error::limited())?;
        self.limited(&self.bookings, f).await
    }
    // An upstream response has already consumed resources. Never reject its
    // settlement because the admission queue for new requests is full.
    pub(crate) async fn settle<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let guard = self
            .bookings
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| Error::internal())?;
        self.run(move |c| {
            let _guard = guard;
            f(c)
        })
        .await
    }
    pub async fn run<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let permit = self
            .slots
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| Error::internal())?;
        self.execute(permit, f).await
    }
    async fn execute<T: Send + 'static>(
        &self,
        permit: OwnedSemaphorePermit,
        f: impl FnOnce(&Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let db = self.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            // A PostgreSQL connection can be closed by its server while idle.
            // Discard it before handing off the job; never replay a started write.
            let conn = {
                let mut pool = db.pool.lock().map_err(|_| Error::internal())?;
                std::iter::from_fn(|| pool.pop()).find(Connection::is_autocommit)
            };
            let mut c = match conn {
                Some(c) => c,
                None => connect(&db.target)?,
            };
            c.bind_meters(db.meters.clone());
            let before = c.total_changes();
            let result = f(&c);
            // After an acknowledged write a new reader must not join an
            // older snapshot, even while earlier readers are still running.
            if c.total_changes() != before {
                db.pending.lock().map_err(|_| Error::internal())?.clear();
            }
            if c.is_autocommit() {
                db.pool.lock().map_err(|_| Error::internal())?.push(c);
            }
            result
        })
        .await
        .map_err(|_| Error::internal())?
    }
}
pub fn write<T>(c: &Connection, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    commit_transaction(c.write_transaction()?, f)
}
// Channel inventory and account selections change together. A reader inside
// a write transaction must see the caller's changes and leave it open.
pub(crate) fn read_snapshot<T>(
    c: &Connection,
    f: impl FnOnce(&Connection) -> Result<T>,
) -> Result<T> {
    if !c.is_autocommit() {
        return f(c);
    }
    commit_transaction(c.unchecked_transaction()?, f)
}
pub(crate) fn wallet_write<T>(
    c: &Connection,
    uid: i64,
    f: impl FnOnce(&Connection) -> Result<T>,
) -> Result<T> {
    commit_transaction(c.wallet_transaction(uid)?, f)
}
fn commit_transaction<T>(
    tx: crate::storage::Transaction<'_>,
    f: impl FnOnce(&Connection) -> Result<T>,
) -> Result<T> {
    let out = f(&tx)?;
    tx.commit()?;
    Ok(out)
}
pub(crate) fn row(r: &crate::storage::Row<'_>) -> Result<Value> {
    let mut out = Map::new();
    for (i, col) in r.columns().enumerate() {
        let v = match r.get_ref(i)? {
            ValueRef::Null => Value::Null,
            ValueRef::Integer(v) => json!(v),
            ValueRef::Real(v) => json!(v),
            ValueRef::Text(b) => Value::String(String::from_utf8_lossy(b).into_owned()),
            ValueRef::Blob(_) => {
                return Err(rusqlite::Error::InvalidColumnType(
                    i,
                    col.to_string(),
                    rusqlite::types::Type::Blob,
                )
                .into());
            }
        };
        out.insert(col.to_string(), v);
    }
    Ok(Value::Object(out))
}
pub fn rows(c: &Connection, sql: &str, args: impl Params) -> Result<Vec<Value>> {
    let mut stmt = c.prepare_cached(sql)?;
    let mut data = stmt.query(args)?;
    let mut values = Vec::new();
    while let Some(r) = data.next_row()? {
        values.push(row(&r)?);
    }
    Ok(values)
}
pub fn one(c: &Connection, sql: &str, args: impl Params) -> Result<Value> {
    Ok(c.query_optional(sql, args, row)?.unwrap_or(Value::Null))
}
pub fn scalar(c: &Connection, sql: &str, args: impl Params) -> Result<i64> {
    c.prepare_cached(sql)?.query_row(args, |r| r.get(0))
}
pub fn decode(v: &Value, default: Value) -> Value {
    match v {
        Value::String(s) => serde_json::from_str(s).unwrap_or(default),
        Value::Null => default,
        _ => v.clone(),
    }
}
pub fn setting(c: &Connection, key: &str, default: Value) -> Result<Value> {
    let row = one(c, "SELECT value FROM settings WHERE key=?", [key])?;
    if row.is_null() {
        return Ok(default);
    }
    serde_json::from_str(row["value"].as_str().ok_or_else(Error::internal)?)
        .map_err(|_| Error::internal())
}
pub fn put_setting(c: &Connection, key: &str, value: &Value) -> Result<()> {
    let saved = c.execute(
        "INSERT INTO settings(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![key, value.to_string()],
    )?;
    if saved != 1 {
        return Err(Error::internal());
    }
    Ok(())
}
pub fn event(c: &Connection, uid: i64, action: &str, item: &str) -> Result<()> {
    c.execute(
        "INSERT INTO personal_events(user_id,actor_id,action,item,at) VALUES(?,?,?,?,?)",
        params![uid, uid, action, item, now()],
    )?;
    Ok(())
}
pub(crate) fn user_rates(c: &Connection, gid: i64) -> Result<Value> {
    setting(c, &format!("group_user_rates:{gid}"), json!({}))
}
pub(crate) fn plaza_notice(c: &Connection, gid: i64) -> Result<Value> {
    setting(c, &format!("group_plaza_notice:{gid}"), json!(""))
}

// Never expose the per-user override map. An override does not
// grant a user access to a group, and never compounds the base multiplier.
pub(crate) fn apply_user_rate(c: &Connection, g: &mut Value, uid: i64) -> Result<()> {
    if let Some(rate) = user_rates(c, int(&g["id"]))?.get(uid.to_string()) {
        g["rate_multiplier"] = rate.clone();
    }
    Ok(())
}

// JSON strings in dynamic filters are SQL text, not quoted JSON documents.
pub fn bind(v: &Value) -> rusqlite::types::Value {
    use rusqlite::types::Value as Sql;
    match v {
        Value::Null => Sql::Null,
        Value::Bool(b) => Sql::Integer(i64::from(*b)),
        Value::String(s) => Sql::Text(s.clone()),
        Value::Number(n) => n
            .as_i64()
            .map(Sql::Integer)
            .unwrap_or_else(|| Sql::Real(n.as_f64().unwrap())),
        _ => Sql::Text(v.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_cutover_revokes_legacy_keys_once_and_preserves_history() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("groups.db");
        let db = Db::open(&path, "seed")?;
        db.startup(|c| {
            assert_eq!(setting(c, KEY_GROUP_CUTOVER, Value::Null)?, true);
            assert_eq!(one(c, "SELECT key_access FROM groups", [])?["key_access"], "public");
            c.execute("INSERT INTO groups(name) VALUES('new')", [])?;
            assert_eq!(one(c, "SELECT key_access FROM groups WHERE id=2", [])?["key_access"], "exclusive");
            // Recreate the previous column default and an unmarked database.
            c.execute("DELETE FROM settings WHERE key=?", [KEY_GROUP_CUTOVER])?;
            c.execute_batch(
                "ALTER TABLE groups DROP COLUMN key_access;
                 ALTER TABLE groups ADD COLUMN key_access TEXT NOT NULL DEFAULT 'assigned';
                 UPDATE groups SET key_user_ids='[1]',listed=1,price=9,duration_hours=24 WHERE id=1;
                 UPDATE groups SET key_access='exclusive',key_user_ids='[1]',rate_multiplier=0.25 WHERE id=2;
                 INSERT INTO groups(name,key_access,listed) VALUES('open','public',1);
                 INSERT INTO users(id,email,password_hash,aff_code,group_id) VALUES(1,'test@example.invalid','mock','abc',1);
                 INSERT INTO api_keys(id,user_id,key,status,route_group_id,used_quota) VALUES
                   (1,1,'sk-legacy-personal-1234','active',2,0.5),
                   (2,1,'short','disabled',NULL,0),
                   (3,1,'sk-legacy-team-1234','active',NULL,0);
                 INSERT INTO teams(id,name,owner_id,created) VALUES(1,'team',1,1);
                 INSERT INTO team_members(id,team_id,user_id,joined) VALUES(1,1,1,1);
                 INSERT INTO team_keys(key_id,member_id) VALUES(3,1);
                 INSERT INTO subscription_keys(key_id,user_id,subscription_id) VALUES(1,1,7);
                 INSERT INTO usage_logs(user_id,api_key_id,actual_cost,created_at) VALUES(1,1,0.5,1);
                 CREATE TRIGGER interrupt_cutover BEFORE UPDATE OF key ON api_keys
                 BEGIN SELECT RAISE(ABORT,'simulated failure'); END;",
            )?;
            put_setting(c, "group_user_rates:2", &json!({"1":0.125}))
        })?;
        drop(db);

        // Opening the DB for startup checks must not perform the cutover.
        let db = Db::open(&path, "seed")?;
        db.startup(|c| {
            assert_eq!(setting(c, KEY_GROUP_CUTOVER, Value::Null)?, Value::Null);
            assert_eq!(
                scalar(c, "SELECT count(*) FROM api_keys WHERE status='active'", [])?,
                2
            );
            Ok(())
        })?;
        assert!(db.startup(|c| write(c, Db::upgrade_key_groups)).is_err());
        drop(db);
        let c = Connection::open(&path)?;
        assert_eq!(setting(&c, KEY_GROUP_CUTOVER, Value::Null)?, Value::Null);
        assert_eq!(
            scalar(&c, "SELECT count(*) FROM groups WHERE listed=1", [])?,
            2
        );
        assert_eq!(
            scalar(
                &c,
                "SELECT count(*) FROM groups WHERE key_access='assigned'",
                []
            )?,
            1
        );
        c.execute_batch("DROP TRIGGER interrupt_cutover")?;
        drop(c);

        let db = Db::open(&path, "seed")?;
        let retired = db.startup(|c| {
            write(c, Db::upgrade_key_groups)?;
            let keys = rows(c, "SELECT id,key,status FROM api_keys ORDER BY id", [])?;
            assert_eq!(keys.len(), 3);
            for (k, suffix) in keys.iter().zip(["1234", "****", "1234"]) {
                assert_eq!(k["status"], "revoked");
                let key = k["key"].as_str().unwrap();
                assert!(key.starts_with("revoked:") && key.ends_with(suffix));
                assert!(!key.contains("legacy") && !key.contains("short"));
            }
            assert_eq!(scalar(c, "SELECT count(*) FROM api_keys k
                JOIN usage_logs u ON u.api_key_id=k.id
                JOIN subscription_keys s ON s.key_id=k.id
                WHERE k.id=1 AND k.route_group_id=2 AND k.used_quota=0.5 AND u.actual_cost=0.5 AND s.subscription_id=7", [])?, 1);
            assert_eq!(scalar(c, "SELECT member_id FROM team_keys WHERE key_id=3", [])?, 1);
            assert_eq!(scalar(c, "SELECT count(*) FROM groups WHERE listed<>0", [])?, 0);
            assert_eq!(scalar(c, "SELECT count(*) FROM groups WHERE id=1 AND key_access='exclusive' AND key_user_ids='[]' AND price=9 AND duration_hours=24", [])?, 1);
            assert_eq!(scalar(c, "SELECT count(*) FROM groups WHERE id=2 AND key_access='exclusive' AND key_user_ids='[1]' AND rate_multiplier=0.25", [])?, 1);
            assert_eq!(user_rates(c, 2)?, json!({"1":0.125}));
            assert_eq!(one(c, "SELECT key_access FROM groups WHERE id=3", [])?["key_access"], "public");
            c.execute("INSERT INTO groups(name) VALUES('after')", [])?;
            assert_eq!(one(c, "SELECT key_access FROM groups WHERE id=4", [])?["key_access"], "exclusive");
            c.execute("INSERT INTO api_keys(user_id,key,route_group_id) VALUES(1,'sk-new',3)", [])?;
            Ok(keys)
        })?;
        drop(db);
        Db::open(&path, "seed")?.startup(|c| {
            write(c, Db::upgrade_key_groups)?;
            assert_eq!(rows(c, "SELECT id,key,status FROM api_keys WHERE id<=3 ORDER BY id", [])?, retired);
            assert_eq!(scalar(c, "SELECT count(*) FROM api_keys WHERE key='sk-new' AND status='active' AND route_group_id=3", [])?, 1);
            Ok(())
        })
    }

    #[tokio::test]
    async fn reports_share_only_in_flight_work_and_cannot_starve_settlement() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("load.db"), "free")?;
        let reports = db.reports.try_acquire_many(REPORT_SLOTS as u32).unwrap();
        let executions = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let task = |db: Db| {
            let count = executions.clone();
            tokio::spawn(async move {
                db.shared_report("same".into(), move |_| {
                    Ok(json!(
                        count.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
                    ))
                })
                .await
            })
        };
        let a = task(db.clone());
        let b = task(db.clone());
        tokio::time::timeout(Duration::from_secs(3), async {
            while db.report_queue.available_permits() > REPORT_CAPACITY - 2 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(db.slots.available_permits(), DB_SLOTS);
        let full = db
            .report_queue
            .try_acquire_many((REPORT_CAPACITY - 2) as u32)
            .unwrap();
        assert_eq!(
            db.report(|_| Ok(())).await.unwrap_err().0,
            axum::http::StatusCode::TOO_MANY_REQUESTS
        );
        let admissions = db
            .booking_queue
            .try_acquire_many(BOOKING_CAPACITY as u32)
            .unwrap();
        assert_eq!(
            db.reserve(|_| Ok(())).await.unwrap_err().0,
            axum::http::StatusCode::TOO_MANY_REQUESTS
        );
        db.settle(|c| {
            c.execute("INSERT INTO wallet_preferences VALUES(1,1)", [])?;
            Ok(())
        })
        .await?;
        drop((full, admissions, reports));
        let first = a.await.unwrap()?;
        let second = b.await.unwrap()?;
        assert_eq!(serde_json::from_slice::<Value>(&first).unwrap(), json!(1));
        assert_eq!(serde_json::from_slice::<Value>(&second).unwrap(), json!(1));
        assert_eq!(first.as_ptr(), second.as_ptr());
        let fresh = db.shared_report("same".into(), |_| Ok(json!(2))).await?;
        assert_eq!(serde_json::from_slice::<Value>(&fresh).unwrap(), json!(2));
        Ok(())
    }

    #[tokio::test]
    async fn acknowledged_write_detaches_pending_dashboard_reader() -> Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("dashboard.db"), "free")?;
        let (entered, ready) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let reader = db.clone();
        let pending = tokio::spawn(async move {
            reader
                .shared_report("dashboard".into(), move |c| {
                    let count = scalar(c, "SELECT count(*) FROM wallet_preferences", [])?;
                    let _ = entered.send(());
                    wait.recv_timeout(Duration::from_secs(5))
                        .map_err(|_| Error::internal())?;
                    Ok(json!(count))
                })
                .await
        });
        ready.await.unwrap();
        db.run(|c| {
            write(c, |tx| {
                tx.execute("INSERT INTO wallet_preferences VALUES(1,1)", [])?;
                Ok(())
            })
        })
        .await?;
        let after = db
            .shared_report("dashboard".into(), |c| {
                Ok(json!(scalar(
                    c,
                    "SELECT count(*) FROM wallet_preferences",
                    []
                )?))
            })
            .await?;
        release.send(()).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&pending.await.unwrap()?).unwrap(),
            json!(0)
        );
        assert_eq!(serde_json::from_slice::<Value>(&after).unwrap(), json!(1));
        Ok(())
    }

    #[test]
    fn existing_db_gains_param_override_column() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("site.db");
        // Fresh DB from schema.sql already has the column; drop it to
        // simulate a pre-feature database, then reopen to run migration.
        {
            let db = Db::open(&path, "free").unwrap();
            db.startup(|c| {
                c.execute("ALTER TABLE channels DROP COLUMN param_override", [])?;
                Ok(())
            })
            .unwrap();
        }
        let db = Db::open(&path, "free").unwrap();
        let cols = db
            .startup(|c| rows(c, "PRAGMA table_info(channels)", []))
            .unwrap();
        assert!(cols.iter().any(|r| r["name"] == "param_override"));
    }
}
