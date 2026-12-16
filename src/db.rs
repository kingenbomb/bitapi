//! SQLite is accessed off the async executor. Only the owner of a write transaction commits.
use crate::{Error, Result, now};
use rusqlite::{Connection, Params, params, types::ValueRef};
use serde_json::{Map, Value, json};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Semaphore;

#[derive(Clone)]
pub struct Db {
    path: Arc<PathBuf>,
    pool: Arc<Mutex<Vec<Connection>>>,
    slots: Arc<Semaphore>,
}
fn connect(path: &Path) -> Result<Connection> {
    let conn = Connection::open(path)?;
    conn.busy_timeout(Duration::from_secs(10))?;
    conn.execute_batch("PRAGMA foreign_keys=ON; PRAGMA synchronous=NORMAL;")?;
    conn.set_prepared_statement_cache_capacity(72);
    Ok(conn)
}
impl Db {
    pub fn open(path: &Path, group: &str) -> Result<Self> {
        let c = connect(path)?;
        let objects: i64 = c.query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
            [],
            |r| r.get(0),
        )?;
        if objects == 0 {
            c.execute_batch("PRAGMA journal_mode=WAL;")?;
            write(&c, |tx| {
                tx.execute_batch(include_str!("schema.sql"))?;
                #[cfg(feature="indexed-usage")]
                tx.execute_batch("ALTER TABLE usage_logs ADD COLUMN request_id TEXT;
                    DROP INDEX idx_usage_request_user;
                    CREATE INDEX idx_usage_request_user ON usage_logs((coalesce(nullif(request_id,''),CASE WHEN json_valid(pricing_snapshot) THEN json_extract(pricing_snapshot,'$.request_id') END)), user_id);
                    CREATE UNIQUE INDEX ix_usage_idempotency ON usage_logs(user_id,request_id) WHERE request_id IS NOT NULL;")?;
                tx.execute_batch(crate::edition::current().schema)?;
                tx.execute("INSERT INTO groups(name,supported_models,billing_policy,concurrency_limit,is_default,created_at) VALUES(?,'[\"*\"]','free',20,1,?)",params![group,now()])?;
                put_setting(tx, "pool_usage_tracking_since", &json!(now()))?;
                Ok(())
            })?;
        } else {
            // Compatible additive migration: channels.param_override (nullable JSON).
            let cols = rows(&c, "PRAGMA table_info(channels)", [])?;
            if !cols.is_empty() && !cols.iter().any(|r| r["name"] == "param_override") {
                c.execute("ALTER TABLE channels ADD COLUMN param_override TEXT", [])?;
            }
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
        }
        Ok(Self {
            path: Arc::new(path.into()),
            pool: Arc::new(Mutex::new(vec![c])),
            slots: Arc::new(Semaphore::new(8)),
        })
    }
    pub(crate) fn startup<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let pool = self.pool.lock().map_err(|_| Error::internal())?;
        f(pool.first().ok_or_else(Error::internal)?)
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
        let db = self.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let conn = db.pool.lock().map_err(|_| Error::internal())?.pop();
            let c = match conn {
                Some(c) => c,
                None => connect(&db.path)?,
            };
            let result = f(&c);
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
    let tx = rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)?;
    let out = f(&tx)?;
    tx.commit()?;
    Ok(out)
}
pub(crate) fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    let mut out = Map::new();
    for (i, col) in r.as_ref().column_names().iter().enumerate() {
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
                ));
            }
        };
        out.insert(col.to_string(), v);
    }
    Ok(Value::Object(out))
}
pub fn rows(c: &Connection, sql: &str, args: impl Params) -> Result<Vec<Value>> {
    let mut stmt = c.prepare_cached(sql)?;
    let values = stmt
        .query_map(args, row)?
        .collect::<rusqlite::Result<Vec<Value>>>()?;
    Ok(values)
}
pub fn one(c: &Connection, sql: &str, args: impl Params) -> Result<Value> {
    use rusqlite::OptionalExtension;
    Ok(c.prepare_cached(sql)?
        .query_row(args, row)
        .optional()?
        .unwrap_or(Value::Null))
}
pub fn scalar(c: &Connection, sql: &str, args: impl Params) -> Result<i64> {
    Ok(c.prepare_cached(sql)?.query_row(args, |r| r.get(0))?)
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
    c.execute("INSERT INTO settings(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",params![key,value.to_string()])?;
    Ok(())
}
pub fn event(c: &Connection, uid: i64, action: &str, item: &str) -> Result<()> {
    c.execute(
        "INSERT INTO personal_events(user_id,actor_id,action,item,at) VALUES(?,?,?,?,?)",
        params![uid, uid, action, item, now()],
    )?;
    Ok(())
}
pub fn group(c: &Connection, u: &Value) -> Result<Value> {
    let expiry = u["plan_expires_at"].as_i64().unwrap_or(0);
    let gid = if (expiry == 0 || expiry > now()) && u["plan_group_id"].is_i64() {
        &u["plan_group_id"]
    } else {
        &u["group_id"]
    };
    let mut g = one(c, "SELECT * FROM groups WHERE id=?", [gid.as_i64()])?;
    if g.is_null() {
        return Err(Error::forbidden("用户分组不存在"));
    }
    g["supported_models"] = decode(&g["supported_models"], json!([]));
    Ok(g)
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
    fn existing_db_gains_param_override_column() {
        let path =
            std::env::temp_dir().join(format!("bitapi-migration-test-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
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
        drop(db);
        let _ = std::fs::remove_file(&path);
    }
}
