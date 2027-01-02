use super::*;
use regex::Regex;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::LazyLock,
};

const BASE: &str = include_str!("../schema.sql");
const BOOKS: &str = include_str!("../books/schema.sql");
pub(crate) const PRIVACY: &str = include_str!("../privacy.sql");

#[cfg(feature = "indexed-usage")]
const INDEXED_USAGE: &str = "ALTER TABLE usage_logs ADD COLUMN request_id TEXT;
                    DROP INDEX idx_usage_request_user;
                    CREATE INDEX idx_usage_request_user ON usage_logs((coalesce(nullif(request_id,''),CASE WHEN json_valid(pricing_snapshot) THEN json_extract(pricing_snapshot,'$.request_id') END)), user_id);
                    CREATE UNIQUE INDEX ix_usage_idempotency ON usage_logs(user_id,request_id) WHERE request_id IS NOT NULL;";

// SQLite applies the edition after this step. PostgreSQL and offline import
// pass the combined core and edition DDL as the starting point instead.
fn apply_sqlite_ddl(c: &rusqlite::Connection, ddl: &str) -> Result<()> {
    c.execute_batch(ddl)?;
    #[cfg(feature = "indexed-usage")]
    c.execute_batch(INDEXED_USAGE)?;
    Ok(())
}

pub(crate) fn create_sqlite_core(c: &Connection) -> Result<()> {
    apply_sqlite_ddl(c.local()?, BASE)?;
    install_books(c)
}

pub(crate) fn install_books(c: &Connection) -> Result<()> {
    if c.is_postgres() {
        c.execute_batch(&pg_types(BOOKS))
    } else {
        c.execute_batch(BOOKS)
    }
}

pub(crate) const KEY_GROUP_CUTOVER: &str = "api_key_group_cutover_v1";

// These additions may be missing on both an existing database and the
// source of an offline import. The indexed request ID is import-only.
type Columns = &'static [(&'static str, &'static str)];
pub(crate) fn legacy_columns(postgres: bool) -> impl Iterator<Item = (&'static str, Columns)> {
    let route: Columns = if postgres {
        &[("route_group_id", "BIGINT REFERENCES groups(id)")]
    } else {
        &[("route_group_id", "INTEGER REFERENCES groups(id)")]
    };
    [
        ("channels", &[("param_override", "TEXT")][..]),
        (
            "model_status",
            &[("input_tokens", "BIGINT"), ("cache_read_tokens", "BIGINT")][..],
        ),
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
        ("api_keys", route),
        (
            "personal_sessions",
            &[("login_method", "TEXT"), ("last_active_at", "BIGINT")][..],
        ),
    ]
    .into_iter()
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
    } else if tx.query_row(
        "SELECT count(*) FROM pragma_table_info('groups') WHERE name='key_access' AND dflt_value=?",
        ["'assigned'"],
        |row| row.get::<i64>(0),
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
        [format!(
            "revoked:{}",
            crate::identifiers::random_hex::<16>()
        )],
    )?;
    Ok(())
}
pub(crate) fn install_reports(c: &Connection) -> Result<()> {
    c.execute_batch(&super::indexes::definitions(c.is_postgres()))?;
    install_projections(c)
}
pub(crate) fn install_projections(c: &Connection) -> Result<()> {
    super::inventory::install(c)?;
    super::daily::install(c)?;
    super::quota::install(c)?;
    super::ledger::install(c)
}

fn source() -> String {
    format!("{BASE}\n{BOOKS}\n{}", crate::edition::current().schema)
}
static IDENTITIES: LazyLock<BTreeSet<String>> = LazyLock::new(|| {
    Regex::new(r"(?i)CREATE TABLE (?:IF NOT EXISTS )?(\w+)\s*\(\s*id\s+INTEGER PRIMARY KEY")
        .unwrap()
        .captures_iter(&format!("{}\n{PRIVACY}", source()))
        .map(|m| m[1].to_string())
        .collect()
});
pub(super) fn has_identity(name: &str) -> bool {
    IDENTITIES.contains(name)
}

// Resolve table order from the canonical DDL. The in-memory database here
// contains definitions only. No application data is staged or mirrored in it.
pub(crate) fn definitions() -> Result<rusqlite::Connection> {
    let base = rusqlite::Connection::open_in_memory()?;
    apply_sqlite_ddl(&base, &source())?;
    Ok(base)
}
pub(crate) fn exists(c: &Connection) -> Result<bool> {
    let version: i64 = c.query_row(
        "SELECT current_setting('server_version_num')::bigint",
        [],
        |r| r.get(0),
    )?;
    if version < 160000 {
        return Err(Error::bad("需要 PostgreSQL 16 或更高版本"));
    }
    c.query_row(
        "SELECT count(*) FROM pg_namespace WHERE nspname='bitapi'",
        [],
        |r| Ok(r.get::<i64>(0)? != 0),
    )
}
fn pg_types(ddl: &str) -> std::borrow::Cow<'_, str> {
    static TYPES: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)\bid\s+INTEGER PRIMARY KEY(?: AUTOINCREMENT)?|\bINTEGER\b|\bREAL\b|\bBLOB\b",
        )
        .unwrap()
    });
    TYPES.replace_all(ddl, |m: &regex::Captures| {
        match m[0].to_ascii_uppercase().as_str() {
            "INTEGER" => "bigint",
            "REAL" => "double precision",
            "BLOB" => "bytea",
            _ => "id bigint GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY",
        }
    })
}

pub(crate) fn privacy_exists(c: &Connection) -> Result<bool> {
    c.query_row(
        "SELECT count(*) FROM pg_namespace WHERE nspname='bitapi_privacy'",
        [],
        |r| Ok(r.get::<i64>(0)? != 0),
    )
}

pub(crate) fn create_privacy(c: &Connection) -> Result<()> {
    // Never fall through to the business schema if the new one is missing.
    c.execute_batch("CREATE SCHEMA bitapi_privacy; SET LOCAL search_path TO bitapi_privacy")?;
    c.execute_batch(&pg_types(PRIVACY.split_once("PRAGMA").unwrap().0))?;
    c.execute_batch(
        "ALTER TABLE jobs ADD COLUMN insertion_order bigint GENERATED ALWAYS AS IDENTITY",
    )?;
    Ok(())
}

pub(crate) fn create(c: &Connection) -> Result<()> {
    let base = definitions()?;
    let mut tables = base
        .prepare(
            "SELECT name,sql FROM sqlite_schema WHERE type='table' AND name NOT LIKE 'sqlite_%'",
        )?
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<BTreeMap<_, _>>>()?;
    let mut sql = String::from("CREATE SCHEMA bitapi;\n");
    let references = Regex::new(r"(?i)REFERENCES\s+(\w+)").unwrap();
    let foreign = Regex::new(r"(?i)REFERENCES\s+\w+\(\w+\)").unwrap();

    while !tables.is_empty() {
        let name = tables
            .iter()
            .find(|(name, ddl)| {
                references
                    .captures_iter(ddl)
                    .all(|m| &m[1] == name.as_str() || !tables.contains_key(&m[1]))
            })
            .map(|(name, _)| name.clone())
            .ok_or_else(Error::internal)?;
        let ddl = tables.remove(&name).unwrap();
        let ddl = pg_types(&ddl);
        sql.push_str(&foreign.replace_all(&ddl, "$0 DEFERRABLE"));
        sql.push_str(";\n");
    }
    // SQLite rowid is the tie breaker for same-second actions and logins.
    sql.push_str("ALTER TABLE gpt_actions ADD COLUMN insertion_order bigint GENERATED ALWAYS AS IDENTITY;
        ALTER TABLE personal_sessions ADD COLUMN insertion_order bigint GENERATED ALWAYS AS IDENTITY;");
    sql.push_str(include_str!("functions.sql"));
    for index in base
        .prepare("SELECT sql FROM sqlite_schema WHERE type='index' AND sql IS NOT NULL")?
        .query_map([], |r| r.get::<_, String>(0))?
    {
        sql.push_str(&index?.replace("IFNULL(group_id, -1)", "(coalesce(group_id, -1))"));
        sql.push_str(";\n");
    }
    c.execute_batch(&sql)?;
    Ok(())
}
