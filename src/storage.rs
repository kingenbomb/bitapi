//! One synchronous session per blocking job. SQL parameters are always bound by
//! the driver. Privacy data uses a separate connection on the same driver.
use crate::{Error, Result, calendar};
use futures_util::TryStreamExt;
use rusqlite::{
    ToSql,
    types::{FromSql, ToSqlOutput, Value, ValueRef},
};
use std::{ops::Deref, path::Path, time::Duration};
pub(crate) mod account_ids;
pub(crate) mod daily;
pub(crate) mod dialect;
pub(crate) mod import;
pub(crate) mod indexes;
pub(crate) mod inventory;
pub(crate) mod ledger;
mod postgres;
pub(crate) mod quota;
pub(crate) mod schema;
use postgres::Pg;
pub(crate) use postgres::SHARED_BUSINESS_LOCK;

// Signed day number rather than a midnight timestamp. Splitting off the
// remainder avoids overflowing either end of the BIGINT range. NULL dates are
// undated history, never part of a bounded window.
fn day_number(at: &str, pg: bool) -> String {
    // SQLite INTEGER affinity still accepts fractional Unix times. Floor
    // before dividing so 23:59:59.9 belongs to the preceding local day.
    let at = if pg {
        at.to_owned()
    } else {
        format!("(CAST({at} AS BIGINT)-({at}<CAST({at} AS BIGINT)))")
    };
    let day = calendar::DAY;
    let zone = calendar::OFFSET;
    let next = day - zone;
    format!(
        "({at}/{day} + CASE WHEN {at}%{day}>={next} THEN 1 WHEN {at}%{day}<-{zone} THEN -1 ELSE 0 END)"
    )
}

pub trait Params {
    fn values(self) -> Result<Vec<Value>>;
}

fn value(p: impl ToSql) -> Result<Value> {
    match p.to_sql()? {
        ToSqlOutput::Borrowed(v) => Ok(v.into()),
        ToSqlOutput::Owned(v) => Ok(v),
        _ => Err(Error::internal()),
    }
}

impl Params for &[&dyn ToSql] {
    fn values(self) -> Result<Vec<Value>> {
        self.iter().map(value).collect()
    }
}
impl Params for [(); 0] {
    fn values(self) -> Result<Vec<Value>> {
        Ok(Vec::new())
    }
}
macro_rules! arrays {
    ($($n:literal),*) => {$(
        impl<T:ToSql> Params for [T;$n] {
            fn values(self) -> Result<Vec<Value>> { self.into_iter().map(value).collect() }
        }
    )*};
}
arrays!(1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16);
pub fn params_from_iter<T: ToSql>(items: impl IntoIterator<Item = T>) -> impl Params {
    struct Values(Result<Vec<Value>>);
    impl Params for Values {
        fn values(self) -> Result<Vec<Value>> {
            self.0
        }
    }
    Values(items.into_iter().map(value).collect())
}

enum Driver {
    Local(rusqlite::Connection),
    Postgres(Box<Pg>),
}
enum TransactionMode {
    Snapshot,
    ExclusiveWrite,
    SharedBusiness,
    ChannelCategories,
}
pub struct Connection {
    driver: Driver,
    journal: Option<std::sync::Arc<crate::wallet::Journal>>,
    pub(crate) history: std::cell::Cell<Option<ledger::History>>,
}

impl Connection {
    fn new(driver: Driver) -> Self {
        Self {
            driver,
            journal: None,
            history: Default::default(),
        }
    }
    pub(crate) fn bind_meters(&mut self, meters: Option<std::sync::Arc<crate::wallet::Journal>>) {
        self.journal = meters;
    }
    pub(crate) fn meters(&self) -> Option<&crate::wallet::Journal> {
        self.journal.as_deref()
    }
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let c = rusqlite::Connection::open(path)?;
        c.set_prepared_statement_cache_capacity(72);
        // Bound reusable journal space after checkpoints. Changing auto_vacuum
        // on an existing schema would require a full rewrite, so skip it there.
        c.execute_batch("PRAGMA journal_size_limit=16777216; PRAGMA wal_autocheckpoint=1000;")?;
        if c.query_row("PRAGMA page_count", [], |r| r.get::<_, i64>(0))? == 0 {
            c.execute_batch("PRAGMA auto_vacuum=INCREMENTAL;")?;
        }
        Ok(Self::new(Driver::Local(c)))
    }
    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self> {
        Self::open(":memory:")
    }
    pub(crate) fn postgres(url: &str) -> Result<Self> {
        Ok(Self::new(Driver::Postgres(Box::new(Pg::connect(url)?))))
    }
    pub fn postgres_privacy(url: &str) -> Result<Self> {
        let mut pg = Pg::connect(url)?;
        pg.batch("SET search_path TO bitapi_privacy, bitapi")?;
        pg.privacy = true;
        Ok(Self::new(Driver::Postgres(Box::new(pg))))
    }
    pub fn is_postgres(&self) -> bool {
        matches!(self.driver, Driver::Postgres(_))
    }
    pub(crate) fn local(&self) -> Result<&rusqlite::Connection> {
        match &self.driver {
            Driver::Local(c) => Ok(c),
            _ => Err(Error::bad("此操作仅支持 SQLite")),
        }
    }
    pub fn busy_timeout(&self, d: Duration) -> Result<()> {
        Ok(self.local()?.busy_timeout(d)?)
    }
    pub fn is_autocommit(&self) -> bool {
        match &self.driver {
            Driver::Local(c) => c.is_autocommit(),
            Driver::Postgres(p) => p.reusable(),
        }
    }
    pub fn total_changes(&self) -> u64 {
        match &self.driver {
            Driver::Local(c) => c.total_changes(),
            Driver::Postgres(p) => p.changes.get(),
        }
    }
    pub fn last_insert_rowid(&self) -> i64 {
        match &self.driver {
            Driver::Local(c) => c.last_insert_rowid(),
            Driver::Postgres(p) => p.last_id.get(),
        }
    }
    #[track_caller]
    pub fn execute_batch(&self, sql: &str) -> Result<()> {
        match &self.driver {
            Driver::Local(c) => Ok(c.execute_batch(sql)?),
            Driver::Postgres(p) => p.batch(sql),
        }
    }
    #[track_caller]
    pub fn execute(&self, sql: &str, args: impl Params) -> Result<usize> {
        self.prepare_cached(sql)?.execute(args)
    }
    #[track_caller]
    pub fn prepare_cached(&self, sql: &str) -> Result<Statement<'_>> {
        match &self.driver {
            Driver::Local(c) => Ok(Statement::Local(c.prepare_cached(sql)?)),
            Driver::Postgres(p) => Ok(Statement::Postgres(p, p.prepare(sql)?)),
        }
    }
    #[track_caller]
    pub fn prepare(&self, sql: &str) -> Result<Statement<'_>> {
        self.prepare_cached(sql)
    }
    #[track_caller]
    pub fn query_row<T>(
        &self,
        sql: &str,
        args: impl Params,
        f: impl FnOnce(&Row) -> Result<T>,
    ) -> Result<T> {
        self.prepare_cached(sql)?.query_row(args, f)
    }
    #[track_caller]
    pub fn query_optional<T>(
        &self,
        sql: &str,
        args: impl Params,
        f: impl FnOnce(&Row) -> Result<T>,
    ) -> Result<Option<T>> {
        let mut statement = self.prepare_cached(sql)?;
        let mut rows = statement.query(args)?;
        rows.next_row()?.as_ref().map(f).transpose()
    }
    pub fn unchecked_transaction(&self) -> Result<Transaction<'_>> {
        self.begin(TransactionMode::Snapshot, None)
    }
    pub fn write_transaction(&self) -> Result<Transaction<'_>> {
        self.begin(TransactionMode::ExclusiveWrite, None)
    }
    pub(crate) fn channel_categories_transaction(&self) -> Result<Transaction<'_>> {
        self.begin(TransactionMode::ChannelCategories, None)
    }
    pub(crate) fn routing_transaction(&self) -> Result<Transaction<'_>> {
        self.begin(TransactionMode::SharedBusiness, None)
    }
    pub(crate) fn wallet_transaction(&self, uid: i64) -> Result<Transaction<'_>> {
        match &self.driver {
            Driver::Postgres(p) if uid > 0 => {
                p.begin_wallet(uid)?;
                Ok(Transaction {
                    connection: self,
                    active: true,
                })
            }
            _ => self.write_transaction(),
        }
    }
    pub(crate) fn with_write_lock_timeout<T>(
        &self,
        timeout: Duration,
        f: impl FnOnce(Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        self.with_timed_write(TransactionMode::ExclusiveWrite, timeout, f)
    }
    // Only for a single conditional UPDATE of accounts. PostgreSQL takes
    // the shared business lock before handing the transaction to the caller.
    pub(crate) fn with_account_update_timeout<T>(
        &self,
        timeout: Duration,
        f: impl FnOnce(Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        self.with_timed_write(TransactionMode::SharedBusiness, timeout, f)
    }
    // Bound the initial lock wait. SQLite's busy handler is session-wide,
    // so restore it on both success and error before returning to the pool.
    fn with_timed_write<T>(
        &self,
        mode: TransactionMode,
        timeout: Duration,
        f: impl FnOnce(Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        match &self.driver {
            Driver::Postgres(_) => f(self.begin(mode, Some(timeout))?),
            Driver::Local(c) => {
                let ms = c.query_row("PRAGMA busy_timeout", [], |r| r.get(0))?;
                let saved = Duration::from_millis(ms);
                c.busy_timeout(saved.min(timeout))?;
                let result = self.begin(mode, None).and_then(|tx| {
                    // A reader must not hold COMMIT past the deadline.
                    c.busy_timeout(Duration::ZERO)?;
                    f(tx)
                });
                c.busy_timeout(saved)?;
                result
            }
        }
    }
    fn begin(&self, mode: TransactionMode, timeout: Option<Duration>) -> Result<Transaction<'_>> {
        match &self.driver {
            Driver::Local(c) => c.execute_batch(match mode {
                TransactionMode::Snapshot => "BEGIN",
                TransactionMode::ExclusiveWrite
                | TransactionMode::SharedBusiness
                | TransactionMode::ChannelCategories => "BEGIN IMMEDIATE",
            })?,
            Driver::Postgres(p) => p.begin(mode, timeout)?,
        }
        Ok(Transaction {
            connection: self,
            active: true,
        })
    }
}

pub struct Transaction<'a> {
    connection: &'a Connection,
    active: bool,
}
impl Deref for Transaction<'_> {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        self.connection
    }
}
impl Transaction<'_> {
    pub(crate) fn lock_payer(&self, uid: i64) -> Result<()> {
        if let Driver::Postgres(p) = &self.connection.driver {
            p.lock_payer(uid)?;
        }
        Ok(())
    }
    fn finish(&mut self, commit: bool) -> Result<()> {
        let sql = if commit { "COMMIT" } else { "ROLLBACK" };
        match &self.connection.driver {
            Driver::Local(c) => c.execute_batch(sql)?,
            Driver::Postgres(p) => p.finish(commit)?,
        }
        self.active = false;
        Ok(())
    }
    pub fn commit(mut self) -> Result<()> {
        self.finish(true)
    }
    pub fn rollback(mut self) -> Result<()> {
        self.finish(false)
    }
}
impl Drop for Transaction<'_> {
    fn drop(&mut self) {
        if self.active {
            let _ = self.finish(false);
        }
    }
}

pub enum Statement<'a> {
    Local(rusqlite::CachedStatement<'a>),
    Postgres(&'a Pg, tokio_postgres::Statement),
}
impl Statement<'_> {
    #[track_caller]
    pub fn execute(&mut self, args: impl Params) -> Result<usize> {
        let values = args.values()?;
        match self {
            Self::Local(s) => Ok(s.execute(rusqlite::params_from_iter(values))?),
            Self::Postgres(p, s) => p.execute(s, &values),
        }
    }
    #[track_caller]
    pub fn query(&mut self, args: impl Params) -> Result<Rows<'_>> {
        let values = args.values()?;
        match self {
            Self::Local(s) => Ok(Rows::Local(s.query(rusqlite::params_from_iter(values))?)),
            Self::Postgres(p, s) => {
                let mut time = p.timer("query");
                let rows = Box::pin(p.stream(&mut time, s, &values)?);
                Ok(Rows::Postgres(p, rows, time))
            }
        }
    }
    #[track_caller]
    pub fn query_row<T>(
        &mut self,
        args: impl Params,
        f: impl FnOnce(&Row) -> Result<T>,
    ) -> Result<T> {
        let mut rows = self.query(args)?;
        let r = rows.next_row()?.ok_or_else(Error::internal)?;
        f(&r)
    }
}

pub enum Rows<'a> {
    Local(rusqlite::Rows<'a>),
    Postgres(
        &'a Pg,
        std::pin::Pin<Box<tokio_postgres::RowStream>>,
        postgres::QueryTime,
    ),
}
impl Rows<'_> {
    pub fn next_row(&mut self) -> Result<Option<Row<'_>>> {
        match self {
            Self::Local(r) => Ok(r.next()?.map(Row::Local)),
            Self::Postgres(p, r, time) => {
                p.wait(time, r.try_next())?.map(postgres::row).transpose()
            }
        }
    }
}
pub enum Row<'a> {
    Local(&'a rusqlite::Row<'a>),
    Postgres(tokio_postgres::Row, Vec<Value>),
}
impl Row<'_> {
    pub fn column_names(&self) -> Vec<&str> {
        self.columns().collect()
    }
    // Borrow names directly on the JSON path instead of allocating a Vec per row.
    pub(crate) fn columns(&self) -> impl Iterator<Item = &str> {
        let len = match self {
            Self::Local(r) => r.as_ref().column_count(),
            Self::Postgres(r, _) => r.len(),
        };
        (0..len).map(move |i| match self {
            Self::Local(r) => r.as_ref().column_name(i).expect("valid column index"),
            Self::Postgres(r, _) => r.columns()[i].name(),
        })
    }
    pub fn get_ref(&self, i: usize) -> Result<ValueRef<'_>> {
        match self {
            Self::Local(r) => Ok(r.get_ref(i)?),
            Self::Postgres(_, values) => Ok(values.get(i).ok_or_else(Error::internal)?.into()),
        }
    }
    pub fn get<T: FromSql>(&self, i: usize) -> Result<T> {
        T::column_result(self.get_ref(i)?).map_err(|_| Error::internal())
    }
}
