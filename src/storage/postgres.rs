use super::*;
use bytes::BytesMut;
use futures_executor::block_on;
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    sync::LazyLock,
};
use tokio_postgres::{
    Client, Config, NoTls, Statement,
    config::Host,
    types::{self, Format, IsNull, Type},
};

// Independent inventory updates and wallet bookings must both enter this
// shared lock before taking any rows also touched by administrative writes.
pub(crate) const SHARED_BUSINESS_LOCK: &str = "pg_advisory_xact_lock_shared(186699102,1)";

// Drive sockets independently of the caller's runtime, including synchronous
// startup and current-thread runtimes. Only the existing blocking jobs wait.
static IO: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("bitapi-pg")
        .enable_all()
        .build()
        .expect("postgres runtime")
});

pub struct Pg {
    pub(super) client: Client,
    pub(super) privacy: bool,
    pub(super) changes: Cell<u64>,
    pub(super) last_id: Cell<i64>,
    pub(super) in_transaction: Cell<bool>,
    cache: RefCell<HashMap<String, Statement>>,
}

impl From<tokio_postgres::Error> for Error {
    fn from(e: tokio_postgres::Error) -> Self {
        if let Some(code) = e.code() {
            if code.code().starts_with("23") {
                return Self::conflict("记录冲突或不符合约束");
            }
            if matches!(code.code(), "40001" | "40P01" | "55P03") {
                return Self::conflict("并发更新冲突，请重试");
            }
            eprintln!("PostgreSQL SQLSTATE {}", code.code());
            #[cfg(debug_assertions)]
            if code.code().starts_with("42")
                && let Some(db) = e.as_db_error()
            {
                eprintln!("PostgreSQL {} {:?}", db.message(), db.position());
            }
        } else {
            eprintln!("PostgreSQL connection or protocol error");
        }
        Self::internal()
    }
}

impl Pg {
    pub(super) fn config(url: &str) -> Result<Config> {
        let mut config: Config = url
            .parse()
            .map_err(|_| Error::bad("PostgreSQL 连接配置无效"))?;
        // No plaintext credentials over the network. Use a local socket or
        // an authenticated local TLS proxy for a remote cluster.
        if config.get_dbname().is_none_or(str::is_empty) || config.get_hosts().is_empty()
            || config.get_hosts().iter().any(|h|matches!(h,Host::Tcp(name) if !name.parse::<std::net::IpAddr>().is_ok_and(|ip|ip.is_loopback())))
            || config.get_hostaddrs().iter().any(|ip|!ip.is_loopback()) {
            return Err(Error::bad("需要明确的 PostgreSQL 数据库名与本地回环地址或 Unix 套接字"));
        }
        config
            .connect_timeout(Duration::from_secs(5))
            .application_name("bit-api");
        Ok(config)
    }
    pub(super) fn connect(url: &str) -> Result<Self> {
        let config = Self::config(url)?;
        let client = block_on(IO.spawn(async move {
            let (client, conn) = config.connect(NoTls).await?;
            tokio::spawn(async move {
                let _ = conn.await;
            });
            Ok::<_, tokio_postgres::Error>(client)
        }))
        .map_err(|_| Error::internal())??;
        block_on(client.batch_execute("SET search_path TO bitapi; SET TIME ZONE 'UTC'; SET jit=off;
            SET lock_timeout='5s'; SET statement_timeout='30s'; SET idle_in_transaction_session_timeout='60s'"))?;
        Ok(Self {
            client,
            privacy: false,
            changes: Cell::new(0),
            last_id: Cell::new(0),
            in_transaction: Cell::new(false),
            cache: Default::default(),
        })
    }
    pub(super) fn batch(&self, sql: &str) -> Result<()> {
        block_on(self.client.batch_execute(sql))?;
        Ok(())
    }
    // No Transaction guard exists yet when a statement after BEGIN fails.
    // Roll it back here so later work in the same job can reuse the session.
    fn start(&self, sql: &str) -> Result<()> {
        if self.in_transaction.replace(true) {
            return Err(Error::internal());
        }
        if let Err(error) = self.batch(sql) {
            self.finish(false)?;
            return Err(error);
        }
        Ok(())
    }
    pub(super) fn begin(&self, mode: TransactionMode, timeout: Option<Duration>) -> Result<()> {
        let (begin, lock) = match mode {
            TransactionMode::Snapshot => {
                return self.start("BEGIN ISOLATION LEVEL REPEATABLE READ");
            }
            // Acquire before touching any account row. The statement trigger
            // for direct updates can reacquire this same transaction lock.
            TransactionMode::AccountUpdate => {
                ("BEGIN ISOLATION LEVEL READ COMMITTED", SHARED_BUSINESS_LOCK)
            }
            // Preserve BEGIN IMMEDIATE ordering for multi-statement decisions.
            // A business transaction may consult the vault through another session.
            TransactionMode::ExclusiveWrite if self.privacy => {
                ("BEGIN", "pg_advisory_xact_lock(186699102,2)")
            }
            TransactionMode::ExclusiveWrite => ("BEGIN", "pg_advisory_xact_lock(186699102,1)"),
        };
        if let Some(timeout) = timeout {
            // The advisory lock itself must fit in the remaining budget.
            let ms = timeout.as_millis().max(1);
            self.start(&format!(
                "{begin}; SET LOCAL statement_timeout={ms}; SELECT {lock}"
            ))
        } else {
            self.start(&format!("{begin}; SELECT {lock}"))
        }
    }
    // Lock the payer and all potential reward recipients in a stable order
    // before inspecting holds or balances. Other payers may book in parallel.
    // The shared advisory lock excludes cross-account administrative writes.
    pub(super) fn begin_wallet(&self, uid: i64) -> Result<()> {
        self.start(&format!(
            "BEGIN; SELECT {SHARED_BUSINESS_LOCK};
            SELECT id FROM users WHERE id={uid}
                OR id=(SELECT inviter_id FROM users WHERE id={uid})
                OR id=(SELECT owner FROM referral_tasks WHERE invitee={uid} AND result='waiting')
            ORDER BY id FOR NO KEY UPDATE"
        ))
    }
    pub(super) fn finish(&self, commit: bool) -> Result<()> {
        // PostgreSQL silently treats COMMIT in an aborted transaction as
        // ROLLBACK. Force such a transaction to return an error to its owner.
        self.batch(if commit {
            "SET CONSTRAINTS ALL IMMEDIATE; COMMIT"
        } else {
            "ROLLBACK"
        })?;
        self.in_transaction.set(false);
        Ok(())
    }
    pub(super) fn prepare(&self, sql: &str) -> Result<Statement> {
        if let Some(s) = self.cache.borrow().get(sql) {
            return Ok(s.clone());
        }
        let translated = dialect::statement(sql);
        let stmt = block_on(self.client.prepare(&translated))?;
        let mut cache = self.cache.borrow_mut();
        if cache.len() >= 96 {
            cache.clear()
        }
        cache.insert(sql.to_owned(), stmt.clone());
        Ok(stmt)
    }
    pub(super) fn stream(
        &self,
        s: &Statement,
        values: &[Value],
    ) -> Result<tokio_postgres::RowStream> {
        Ok(block_on(
            self.client.query_raw(s, values.iter().map(Param)),
        )?)
    }
    pub(super) fn execute(&self, s: &Statement, values: &[Value]) -> Result<usize> {
        let n = if s.columns().is_empty() {
            block_on(self.client.execute_raw(s, values.iter().map(Param)))? as usize
        } else {
            let mut rows = Box::pin(self.stream(s, values)?);
            let mut n = 0;
            while let Some(r) = block_on(rows.try_next())? {
                self.last_id.set(r.try_get(0)?);
                n += 1;
            }
            n
        };
        self.changes.set(self.changes.get() + n as u64);
        Ok(n)
    }
}

#[cfg(test)]
#[tokio::test]
#[ignore = "disposable PostgreSQL only"]
async fn failed_lock_acquisition_leaves_the_session_reusable() -> Result<()> {
    let url = std::env::var("BITAPI_PG_TEST_URL").unwrap();
    let target = crate::test_postgres::test_database(&url).await;
    let owner = Connection::postgres(target.as_str())?;
    crate::storage::schema::create(&owner)?;
    let waiter = Connection::postgres(target.as_str())?;
    waiter.execute_batch("SET lock_timeout='20ms'")?;
    let held = owner.write_transaction()?;
    assert_eq!(
        waiter.write_transaction().err().unwrap().0,
        axum::http::StatusCode::CONFLICT
    );
    assert!(waiter.is_autocommit());
    assert_eq!(
        waiter.wallet_transaction(1).err().unwrap().0,
        axum::http::StatusCode::CONFLICT
    );
    assert!(waiter.is_autocommit());
    held.rollback()?;
    waiter.wallet_transaction(1)?.commit()?;
    waiter.write_transaction()?.commit()
}

// PostgreSQL infers the target type of each placeholder. Supply text protocol
// values (binary for bytea) without injecting any value into SQL.
#[derive(Debug)]
struct Param<'a>(&'a Value);
impl types::ToSql for Param<'_> {
    fn to_sql(
        &self,
        ty: &Type,
        out: &mut BytesMut,
    ) -> std::result::Result<IsNull, Box<dyn std::error::Error + Sync + Send>> {
        match self.0 {
            Value::Null => return Ok(IsNull::Yes),
            Value::Integer(v) => out.extend_from_slice(v.to_string().as_bytes()),
            Value::Real(v) => out.extend_from_slice(v.to_string().as_bytes()),
            Value::Text(s) => out.extend_from_slice(s.as_bytes()),
            Value::Blob(v) if *ty == Type::BYTEA => out.extend_from_slice(v),
            Value::Blob(_) => return Err("unexpected binary parameter".into()),
        }
        Ok(IsNull::No)
    }
    fn accepts(_: &Type) -> bool {
        true
    }
    fn encode_format(&self, _: &Type) -> Format {
        if matches!(self.0, Value::Blob(_)) {
            Format::Binary
        } else {
            Format::Text
        }
    }
    types::to_sql_checked!();
}

pub(super) fn row(r: tokio_postgres::Row) -> Result<Row<'static>> {
    let mut values = Vec::with_capacity(r.len());
    for (i, col) in r.columns().iter().enumerate() {
        let v = match *col.type_() {
            Type::BOOL => r
                .try_get::<_, Option<bool>>(i)?
                .map(|v| Value::Integer(v.into())),
            Type::INT2 => r
                .try_get::<_, Option<i16>>(i)?
                .map(|v| Value::Integer(v.into())),
            Type::INT4 => r
                .try_get::<_, Option<i32>>(i)?
                .map(|v| Value::Integer(v.into())),
            Type::INT8 => r.try_get::<_, Option<i64>>(i)?.map(Value::Integer),
            Type::FLOAT4 => r
                .try_get::<_, Option<f32>>(i)?
                .map(|v| Value::Real(v.into())),
            Type::FLOAT8 => r.try_get::<_, Option<f64>>(i)?.map(Value::Real),
            Type::NUMERIC => r
                .try_get::<_, Option<rust_decimal::Decimal>>(i)?
                .map(|v| {
                    use rust_decimal::prelude::ToPrimitive;
                    if v.fract().is_zero() {
                        v.to_i64().map(Value::Integer)
                    } else {
                        v.to_f64().map(Value::Real)
                    }
                    .ok_or_else(Error::internal)
                })
                .transpose()?,
            Type::BYTEA => r.try_get::<_, Option<Vec<u8>>>(i)?.map(Value::Blob),
            _ => r.try_get::<_, Option<String>>(i)?.map(Value::Text),
        };
        values.push(v.unwrap_or(Value::Null));
    }
    Ok(Row::Postgres(r, values))
}
