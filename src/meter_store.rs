//! Standalone, opaque receipt storage. This process never opens the gateway
//! database or receives the key used to encrypt a meter.
use anyhow::{Context, ensure};
use axum::{
    Json, Router,
    body::{Bytes, to_bytes},
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::sync::{Mutex, Semaphore};

const LIMIT: usize = 2 * 1024 * 1024;
const STORE_ID: i64 = 0x424d5354; // BMST
// A reserved, non-Fernet body exercises the same PUT route as a real receipt.
pub(crate) const PROBE_BODY: &[u8] = &[0; 4096];

pub(crate) fn valid_token(s: &str) -> bool {
    (32..=256).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._~-".contains(&b))
}

fn valid_id(s: &str) -> bool {
    s.len() == 32
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn address(value: &str) -> anyhow::Result<SocketAddr> {
    let addr: SocketAddr = value.parse().context("BITAPI_METER_STORE_BIND 无效")?;
    ensure!(addr.ip().is_loopback(), "计量仓仅允许监听本机回环地址");
    Ok(addr)
}

fn configured_path() -> anyhow::Result<PathBuf> {
    Ok(PathBuf::from(
        std::env::var_os("BITAPI_METER_STORE_DB").context("必须配置 BITAPI_METER_STORE_DB")?,
    ))
}

fn check_path(path: &Path) -> anyhow::Result<()> {
    ensure!(path.is_absolute(), "BITAPI_METER_STORE_DB 必须是绝对路径");
    let main = std::path::absolute(crate::opt("DB", "data/bitapi-rust.db"))?;
    ensure!(path != main, "计量仓不能使用主库路径");
    Ok(())
}

fn connect(path: &Path) -> anyhow::Result<Connection> {
    // Never give SQLite CREATE permission, even after checking the file.
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    db.busy_timeout(Duration::from_secs(2))?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA synchronous=FULL;")?;
    Ok(db)
}

fn enable_wal(db: &Connection) -> anyhow::Result<()> {
    let mode: String = db.query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))?;
    ensure!(mode == "wal", "计量仓无法启用 WAL");
    Ok(())
}

pub(crate) fn initialize() -> anyhow::Result<()> {
    create(&configured_path()?)
}

fn create(path: &Path) -> anyhow::Result<()> {
    check_path(path)?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(path)
        .context("计量仓初始化需要全新的文件路径")?;
    let mut db = connect(path)?;
    enable_wal(&db)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch(
        "CREATE TABLE meter_objects(
            journal TEXT NOT NULL,nonce TEXT NOT NULL,payload BLOB NOT NULL,
            PRIMARY KEY(journal,nonce)
         ) WITHOUT ROWID;
         CREATE TABLE meter_absent(
            journal TEXT NOT NULL,nonce TEXT NOT NULL,PRIMARY KEY(journal,nonce)
         ) WITHOUT ROWID;",
    )?;
    tx.pragma_update(None, "application_id", STORE_ID)?;
    tx.commit()?;
    Ok(())
}

fn open(path: &Path) -> anyhow::Result<Connection> {
    check_path(path)?;
    let file = path
        .symlink_metadata()
        .context("计量仓文件不可用，请核对数据卷挂载")?;
    ensure!(
        file.is_file() && file.len() > 0,
        "计量仓必须是已初始化的普通文件"
    );
    let mut db = connect(path)?;
    // An empty replacement or a missing table cannot prove a receipt absent.
    // Validate the existing store before any persistent configuration changes.
    let tx = db.transaction()?;
    let id: i64 = tx.query_row("PRAGMA application_id", [], |r| r.get(0))?;
    let (objects, ours, markers): (i64, i64, i64) = tx.query_row(
        "SELECT count(*),count(*) FILTER(WHERE type='table' AND name='meter_objects'),
                count(*) FILTER(WHERE type='table' AND name='meter_absent')
         FROM sqlite_schema WHERE name NOT GLOB 'sqlite_*'",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    ensure!(
        id == STORE_ID && (objects, ours, markers) == (2, 1, 1),
        "计量仓标识或表结构不完整，请核对原数据卷"
    );
    tx.prepare("SELECT journal,nonce,payload FROM meter_objects LIMIT 0")?;
    tx.prepare("SELECT journal,nonce FROM meter_absent LIMIT 0")?;
    tx.commit()?;
    enable_wal(&db)?;
    Ok(db)
}

// SQLite cannot see an upload while its body is still arriving. Register
// each PUT before polling the body and each confirmation after checking its
// empty body. Only opposite operations on this exact key exclude each other.
#[derive(Clone, Copy, PartialEq)]
enum Intent {
    Upload,
    Confirm,
}

type Key = (String, String);
type Active = Arc<std::sync::Mutex<HashMap<Key, (Intent, usize)>>>;

struct Claim {
    active: Active,
    key: Key,
}

impl Claim {
    fn start(active: &Active, journal: &str, nonce: &str, intent: Intent) -> Option<Self> {
        let key = (journal.to_owned(), nonce.to_owned());
        let mut map = active.lock().unwrap_or_else(|e| e.into_inner());
        let (current, count) = map.entry(key.clone()).or_insert((intent, 0));
        if *current != intent {
            return None;
        }
        *count += 1;
        Some(Self {
            active: active.clone(),
            key,
        })
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        let mut map = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, count)) = map.get_mut(&self.key) {
            *count -= 1;
            if *count == 0 {
                map.remove(&self.key);
            }
        }
    }
}

#[derive(Clone)]
struct Store {
    db: Arc<Mutex<Connection>>,
    token: [u8; 32],
    slots: Arc<Semaphore>,
    active: Active,
}

fn router(db: Connection, token: &str) -> Router {
    Router::new().fallback(handle).with_state(Store {
        db: Arc::new(Mutex::new(db)),
        token: Sha256::digest(token.as_bytes()).into(),
        slots: Arc::new(Semaphore::new(16)),
        active: Active::default(),
    })
}

pub(crate) async fn serve() -> anyhow::Result<()> {
    let token = std::env::var("BITAPI_METER_REMOTE_TOKEN").unwrap_or_default();
    ensure!(valid_token(&token), "BITAPI_METER_REMOTE_TOKEN 配置无效");
    let bind =
        std::env::var_os("BITAPI_METER_STORE_BIND").unwrap_or_else(|| "127.0.0.1:8421".into());
    let addr = address(bind.to_str().context("BITAPI_METER_STORE_BIND 无效")?)?;
    let path = configured_path()?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let db = tokio::task::spawn_blocking(move || open(&path)).await??;
    let app = router(db, &token);
    println!(
        "[bitapi] Meter store listening on {}",
        listener.local_addr()?
    );
    axum::serve(listener, app).await?;
    Ok(())
}

fn single(headers: &HeaderMap, key: header::HeaderName) -> Option<&str> {
    let values = headers.get_all(key);
    let mut values = values.iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

fn authorized(headers: &HeaderMap, expected: &[u8; 32]) -> bool {
    let Some((scheme, token)) =
        single(headers, header::AUTHORIZATION).and_then(|value| value.split_once(' '))
    else {
        return false;
    };
    let digest: [u8; 32] = Sha256::digest(token.as_bytes()).into();
    scheme.eq_ignore_ascii_case("Bearer") && bool::from(digest[..].ct_eq(expected))
}

enum Command {
    List(String),
    Get(String),
    Put { nonce: String, probe: bool },
    Confirm(String),
    Delete(String, Option<String>),
}

// Match the original URI, so percent-encoded aliases, duplicate query
// parameters, and extra path segments cannot name an existing object.
fn parse(request: &Request) -> Result<(String, Command), StatusCode> {
    let uri = request.uri();
    let key = uri
        .path()
        .strip_prefix("/v1/meters/")
        .ok_or(StatusCode::NOT_FOUND)?;
    let (journal, command) = if let Some((journal, nonce)) = key.split_once('/') {
        if !valid_id(nonce) {
            return Err(StatusCode::BAD_REQUEST);
        }
        let probe = match uri.query() {
            None => false,
            Some("probe=1") if request.method() == Method::PUT => true,
            _ => return Err(StatusCode::BAD_REQUEST),
        };
        let nonce = nonce.to_owned();
        let command = match *request.method() {
            Method::GET => Command::Get(nonce),
            Method::PUT => Command::Put { nonce, probe },
            Method::POST => Command::Confirm(nonce),
            Method::DELETE => Command::Delete(
                nonce,
                single(request.headers(), header::IF_MATCH).map(str::to_owned),
            ),
            _ => return Err(StatusCode::METHOD_NOT_ALLOWED),
        };
        (journal, command)
    } else {
        if request.method() != Method::GET {
            return Err(StatusCode::METHOD_NOT_ALLOWED);
        }
        let after = match uri.query() {
            None | Some("") => "",
            Some(query) => query
                .strip_prefix("after=")
                .ok_or(StatusCode::BAD_REQUEST)?,
        };
        if !after.is_empty() && !valid_id(after) {
            return Err(StatusCode::BAD_REQUEST);
        }
        (key, Command::List(after.to_owned()))
    };
    if !valid_id(journal) {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok((journal.to_owned(), command))
}

async fn handle(State(store): State<Store>, request: Request) -> Response {
    if !authorized(request.headers(), &store.token) {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
        )
            .into_response();
    }
    let (journal, command) = match parse(&request) {
        Ok(parsed) => parsed,
        Err(status) => return status.into_response(),
    };
    let Ok(slot) = store.slots.try_acquire_owned() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let mut claim = None;
    if let Command::Put { nonce, .. } = &command {
        let Some(upload) = Claim::start(&store.active, &journal, nonce, Intent::Upload) else {
            return StatusCode::CONFLICT.into_response();
        };
        claim = Some(upload);
    }
    let put = matches!(command, Command::Put { .. });
    let bytes = to_bytes(request.into_body(), if put { LIMIT } else { 0 });
    let payload = match tokio::time::timeout(Duration::from_secs(10), bytes).await {
        Err(_) => return StatusCode::REQUEST_TIMEOUT.into_response(),
        Ok(Err(_)) if put => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
        Ok(Ok(bytes)) if bytes.is_empty() != put => bytes,
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    // Older stores reject queries. If a proxy drops the query here, never
    // persist the reserved body or treat a real payload as a probe.
    if let Command::Put { probe, .. } = &command
        && *probe != (&payload[..] == PROBE_BODY)
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    if let Command::Confirm(nonce) = &command {
        let Some(confirm) = Claim::start(&store.active, &journal, nonce, Intent::Confirm) else {
            return StatusCode::CONFLICT.into_response();
        };
        claim = Some(confirm);
    }
    // Queue asynchronously. Once a write starts, retain its permit and
    // connection through commit even if the HTTP client disconnects.
    let mut db = store.db.lock_owned().await;
    let result = tokio::task::spawn_blocking(move || {
        let _slot = slot;
        let _claim = claim;
        execute(&mut db, &journal, command, payload)
    })
    .await;
    let response = match result {
        Ok(Ok(response)) => response,
        _ => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    };
    ([(header::CACHE_CONTROL, "no-store")], response).into_response()
}

fn etag(payload: &[u8]) -> String {
    format!("\"{}\"", hex::encode(Sha256::digest(payload)))
}

fn confirmed_absent(db: &Connection, journal: &str, nonce: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM meter_absent WHERE journal=? AND nonce=?)",
        params![journal, nonce],
        |row| row.get(0),
    )
}

fn has_receipt(db: &Connection, journal: &str, nonce: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM meter_objects WHERE journal=? AND nonce=?)",
        params![journal, nonce],
        |row| row.get(0),
    )
}

fn execute(
    db: &mut Connection,
    journal: &str,
    command: Command,
    payload: Bytes,
) -> rusqlite::Result<Response> {
    let (nonce, condition) = match command {
        Command::List(after) => {
            let mut stmt = db.prepare_cached(
                "SELECT nonce FROM meter_objects WHERE journal=? AND nonce>? ORDER BY nonce LIMIT 64",
            )?;
            let keys = stmt
                .query_map(params![journal, after], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            return Ok(Json(keys).into_response());
        }
        Command::Confirm(nonce) => {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if has_receipt(&tx, journal, &nonce)? {
                return Ok(StatusCode::CONFLICT.into_response());
            }
            tx.execute(
                "INSERT INTO meter_absent(journal,nonce) VALUES(?,?)
                 ON CONFLICT(journal,nonce) DO NOTHING",
                params![journal, nonce],
            )?;
            if !confirmed_absent(&tx, journal, &nonce)? {
                return Ok(StatusCode::SERVICE_UNAVAILABLE.into_response());
            }
            tx.commit()?;
            return Ok((StatusCode::NO_CONTENT, [("x-bitapi-meter", "absent")]).into_response());
        }
        Command::Put { nonce, probe } => {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if confirmed_absent(&tx, journal, &nonce)?
                || probe && has_receipt(&tx, journal, &nonce)?
            {
                return Ok(StatusCode::CONFLICT.into_response());
            }
            let added = tx.execute(
                "INSERT INTO meter_objects(journal,nonce,payload) VALUES(?,?,?)
                 ON CONFLICT(journal,nonce) DO NOTHING",
                params![journal, nonce, payload.as_ref()],
            )?;
            // A probe must insert a new row, remove exactly that row and
            // commit both operations. It can never acknowledge a receipt.
            if probe {
                if added != 1
                    || tx.execute(
                        "DELETE FROM meter_objects WHERE journal=? AND nonce=? AND payload=?",
                        params![journal, nonce, PROBE_BODY],
                    )? != 1
                    || has_receipt(&tx, journal, &nonce)?
                {
                    return Ok(StatusCode::SERVICE_UNAVAILABLE.into_response());
                }
                tx.commit()?;
                return Ok(
                    (StatusCode::NO_CONTENT, [("x-bitapi-meter", "writable")]).into_response()
                );
            }
            let status = if added == 1 {
                StatusCode::CREATED
            } else if tx.query_row(
                "SELECT payload=? FROM meter_objects WHERE journal=? AND nonce=?",
                params![payload.as_ref(), journal, nonce],
                |row| row.get::<_, bool>(0),
            )? {
                StatusCode::NO_CONTENT
            } else {
                return Ok(StatusCode::CONFLICT.into_response());
            };
            tx.commit()?;
            return Ok((status, [(header::ETAG, etag(&payload))]).into_response());
        }
        Command::Get(nonce) => (nonce, None),
        Command::Delete(nonce, expected) => (nonce, Some(expected)),
    };
    // Compute the validator from the stored bytes, not a cached digest.
    // DELETE owns the writer lock from the read through the conditional ACK.
    let tx = db.transaction_with_behavior(if condition.is_some() {
        TransactionBehavior::Immediate
    } else {
        TransactionBehavior::Deferred
    })?;
    let Some(bytes) = tx
        .query_row(
            "SELECT payload FROM meter_objects WHERE journal=? AND nonce=?",
            params![journal, nonce],
            |r| r.get::<_, Vec<u8>>(0),
        )
        .optional()?
    else {
        if condition.is_none() {
            return Ok((StatusCode::NOT_FOUND, [("x-bitapi-meter", "missing")]).into_response());
        }
        return Ok(StatusCode::NOT_FOUND.into_response());
    };
    let tag = etag(&bytes);
    if let Some(expected) = condition {
        if expected.as_ref() != Some(&tag) {
            return Ok(StatusCode::PRECONDITION_FAILED.into_response());
        }
        if tx.execute(
            "DELETE FROM meter_objects WHERE journal=? AND nonce=?",
            params![journal, nonce],
        )? != 1
        {
            return Ok(StatusCode::SERVICE_UNAVAILABLE.into_response());
        }
        tx.commit()?;
        Ok(StatusCode::NO_CONTENT.into_response())
    } else {
        tx.commit()?;
        Ok(([(header::ETAG, tag)], bytes).into_response())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::request::Builder};
    use tower::ServiceExt;

    const TOKEN: &str = "abcdefgh0123456789ABCDEFGH._~-abcd";
    const JOURNAL: &str = "0123456789abcdef0123456789abcdef";
    const NONCE: &str = "fedcba9876543210fedcba9876543210";

    fn fresh(path: &Path) -> anyhow::Result<Connection> {
        create(path)?;
        open(path)
    }

    fn req(method: &str, path: &str) -> Builder {
        axum::http::Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
    }

    async fn send(app: &Router, builder: Builder, body: impl Into<Body>) -> Response {
        app.clone()
            .oneshot(builder.body(body.into()).unwrap())
            .await
            .unwrap()
    }

    #[test]
    fn startup_refuses_missing_empty_or_incomplete_volumes_without_repair() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("unmounted.db");
        assert!(open(&path).is_err());
        assert!(!path.exists());
        assert!(create(Path::new("relative.sqlite3")).is_err());
        std::fs::File::create_new(&path)?;
        assert!(open(&path).is_err());
        assert!(create(&path).is_err());
        assert_eq!(path.metadata()?.len(), 0);

        for (name, schema, expected) in [
            ("empty", "", 0),
            (
                "objects",
                "CREATE TABLE meter_objects(journal,nonce,payload)",
                1,
            ),
            ("markers", "CREATE TABLE meter_absent(journal,nonce)", 1),
        ] {
            let path = dir.path().join(name);
            let db = Connection::open(&path)?;
            db.pragma_update(None, "application_id", STORE_ID)?;
            db.execute_batch(schema)?;
            assert!(open(&path).is_err());
            assert!(create(&path).is_err());
            assert_eq!(
                db.query_row("SELECT count(*) FROM sqlite_schema", [], |r| r
                    .get::<_, i64>(0))?,
                expected
            );
        }
        let path = dir.path().join("initialized.db");
        let db = fresh(&path)?;
        assert!(create(&path).is_err());
        db.pragma_update(None, "application_id", 0)?;
        assert!(open(&path).is_err());
        assert_eq!(
            db.query_row("PRAGMA application_id", [], |r| r.get::<_, i64>(0))?,
            0
        );
        Ok(())
    }

    #[test]
    fn accepts_only_loopback_and_a_dedicated_store_file() -> anyhow::Result<()> {
        assert!(address("127.0.0.1:8421").is_ok());
        assert!(address("[::1]:0").is_ok());
        assert!(address("0.0.0.0:8421").is_err());
        assert!(address("[::]:8421").is_err());
        assert!(valid_token(TOKEN));
        assert!(valid_token(&"a".repeat(32)));
        assert!(valid_token(&"a".repeat(256)));
        assert!(!valid_token(&"a".repeat(31)));
        assert!(!valid_token(&"a".repeat(257)));
        assert!(!valid_token(&format!("{TOKEN}/")));
        assert!(!valid_token(&format!("{TOKEN} ")));
        assert!(open(Path::new("relative.sqlite3")).is_err());

        let dir = tempfile::tempdir()?;
        let path = dir.path().join("foreign.db");
        let other = Connection::open(&path)?;
        other.execute_batch("CREATE TABLE wallet_holds(id INTEGER)")?;
        assert!(open(&path).is_err());
        assert_eq!(
            other.query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))?,
            "delete"
        );
        assert_eq!(
            other.query_row("SELECT count(*) FROM sqlite_schema", [], |r| r
                .get::<_, i64>(0))?,
            1
        );
        let path = dir.path().join("meter.db");
        let db = fresh(&path)?;
        assert_eq!(
            db.query_row("PRAGMA synchronous", [], |r| r.get::<_, i64>(0))?,
            2
        );
        assert_eq!(
            db.query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))?,
            "wal"
        );
        db.execute_batch("CREATE TABLE unrelated(id INTEGER)")?;
        assert!(open(&path).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn commit_replay_and_conditional_delete_preserve_exact_bytes() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("meter.db");
        let key = format!("/v1/meters/{JOURNAL}/{NONCE}");
        let app = router(fresh(&path)?, TOKEN);
        let data = vec![0, 255, 1, 128, 99];
        let expected = format!("\"{:x}\"", Sha256::digest(&data));
        let put = send(&app, req("PUT", &key), data.clone()).await;
        assert_eq!(put.status(), StatusCode::CREATED);
        assert_eq!(put.headers()[header::ETAG], expected);
        drop(app);

        let app = router(open(&path)?, TOKEN);
        let retry = send(&app, req("PUT", &key), data.clone()).await;
        assert_eq!(retry.status(), StatusCode::NO_CONTENT);
        assert_eq!(retry.headers()[header::ETAG], expected);
        let conflict = send(&app, req("PUT", &key), "other").await;
        assert_eq!(conflict.status(), StatusCode::CONFLICT);
        for invalid in [
            req("DELETE", &key),
            req("DELETE", &key).header(header::IF_MATCH, "*"),
            req("DELETE", &key).header(header::IF_MATCH, etag(b"other")),
            req("DELETE", &key)
                .header(header::IF_MATCH, &expected)
                .header(header::IF_MATCH, &expected),
        ] {
            assert_eq!(
                send(&app, invalid, Body::empty()).await.status(),
                StatusCode::PRECONDITION_FAILED
            );
        }
        let get = send(&app, req("GET", &key), Body::empty()).await;
        assert_eq!(get.status(), StatusCode::OK);
        assert_eq!(get.headers()[header::ETAG], expected);
        assert_eq!(
            to_bytes(get.into_body(), LIMIT).await?.as_ref(),
            data.as_slice()
        );
        let delete = || req("DELETE", &key).header(header::IF_MATCH, &expected);
        assert_eq!(
            send(&app, delete(), Body::empty()).await.status(),
            StatusCode::NO_CONTENT
        );
        for missing in [delete(), req("GET", &key)] {
            assert_eq!(
                send(&app, missing, Body::empty()).await.status(),
                StatusCode::NOT_FOUND
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn every_operation_requires_one_bearer_and_valid_input() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let app = router(fresh(&dir.path().join("meter.db"))?, TOKEN);
        let list = format!("/v1/meters/{JOURNAL}");
        let key = format!("{list}/{NONCE}");
        let probe = format!("{key}?probe=1");
        for (method, path) in [
            ("GET", &key),
            ("GET", &list),
            ("PUT", &probe),
            ("PUT", &key),
            ("POST", &key),
            ("DELETE", &key),
        ] {
            for request in [
                axum::http::Request::builder().method(method).uri(path),
                axum::http::Request::builder()
                    .method(method)
                    .uri(path)
                    .header(header::AUTHORIZATION, "Bearer incorrect"),
                req(method, path).header(header::AUTHORIZATION, "Bearer incorrect"),
            ] {
                let denied = send(&app, request, Body::empty()).await;
                assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
                assert!(to_bytes(denied.into_body(), 128).await?.is_empty());
            }
        }
        for path in [
            "/other".to_owned(),
            format!("/v1/meters/{}", JOURNAL.to_uppercase()),
            format!("{list}/{}", NONCE.to_uppercase()),
            format!("{key}/extra"),
            format!("{list}/%66{}", &NONCE[1..]),
            format!("{list}?after=short"),
            format!("{list}?after={NONCE}&after="),
            format!("{key}?after="),
        ] {
            assert!(
                send(&app, req("GET", &path), Body::empty())
                    .await
                    .status()
                    .is_client_error()
            );
        }
        assert_eq!(
            send(&app, req("PUT", &key), Body::empty()).await.status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            send(&app, req("POST", &key), "not empty").await.status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            send(&app, req("POST", &list), Body::empty()).await.status(),
            StatusCode::METHOD_NOT_ALLOWED
        );
        for path in [
            key.clone(),
            format!("{key}?probe=0"),
            format!("{probe}&probe=1"),
            format!("{probe}&other=value"),
            format!("{list}/{}?probe=1", NONCE.to_uppercase()),
        ] {
            let invalid = send(&app, req("PUT", &path), PROBE_BODY).await;
            assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
            assert!(!invalid.headers().contains_key("x-bitapi-meter"));
        }
        for method in ["GET", "POST", "DELETE"] {
            let invalid = send(&app, req(method, &probe), Body::empty()).await;
            assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
        }
        let mut other = PROBE_BODY.to_vec();
        other[0] = 1;
        for data in [other, vec![0; 4095], vec![0; 4097]] {
            let invalid = send(&app, req("PUT", &probe), data).await;
            assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
        }
        assert_eq!(
            send(&app, req("PUT", &key), vec![0; LIMIT + 1])
                .await
                .status(),
            StatusCode::PAYLOAD_TOO_LARGE
        );
        assert_eq!(
            send(&app, req("PUT", &key), vec![0; LIMIT]).await.status(),
            StatusCode::CREATED
        );
        Ok(())
    }

    #[tokio::test]
    async fn writable_probe_isolated_from_receipts_markers_and_concurrent_lists()
    -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("meter.db");
        let db = fresh(&path)?;
        db.execute(
            "INSERT INTO meter_objects VALUES(?,?,?)",
            params![JOURNAL, NONCE, NONCE.as_bytes()],
        )?;
        db.execute(
            "INSERT INTO meter_absent VALUES(?,?)",
            params![JOURNAL, JOURNAL],
        )?;
        let app = router(db, TOKEN);
        let list = format!("/v1/meters/{JOURNAL}");
        for occupied in [NONCE, JOURNAL] {
            let key = format!("{list}/{occupied}?probe=1");
            let collision = send(&app, req("PUT", &key), PROBE_BODY).await;
            assert_eq!(collision.status(), StatusCode::CONFLICT);
            assert!(!collision.headers().contains_key("x-bitapi-meter"));
            assert!(!collision.headers().contains_key(header::ETAG));
        }
        let probe = format!("{list}/{}?probe=1", crate::auth::random_hex::<16>());
        let (a, page, b) = tokio::join!(
            send(&app, req("PUT", &probe), PROBE_BODY),
            send(&app, req("GET", &list), Body::empty()),
            send(&app, req("PUT", &probe), PROBE_BODY),
        );
        for response in [a, b] {
            assert_eq!(response.status(), StatusCode::NO_CONTENT);
            assert_eq!(response.headers()["x-bitapi-meter"], "writable");
            assert!(!response.headers().contains_key(header::ETAG));
        }
        let bytes = to_bytes(page.into_body(), 4096).await?;
        assert_eq!(serde_json::from_slice::<Vec<String>>(&bytes)?, [NONCE]);
        drop(app);
        let db = open(&path)?;
        assert!(confirmed_absent(&db, JOURNAL, JOURNAL)?);
        let mut stmt = db.prepare("SELECT nonce,payload FROM meter_objects")?;
        let rows = stmt
            .query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert_eq!(rows, [(NONCE.to_owned(), NONCE.as_bytes().to_vec())]);
        Ok(())
    }

    #[tokio::test]
    async fn writable_probe_fails_closed_if_insert_or_cleanup_is_skipped() -> anyhow::Result<()> {
        let list = format!("/v1/meters/{JOURNAL}");
        let probe = format!("{list}/{NONCE}?probe=1");
        for trigger in [
            "BEFORE INSERT ON main.meter_objects BEGIN SELECT RAISE(ABORT,'full'); END;",
            "BEFORE INSERT ON main.meter_objects BEGIN SELECT RAISE(IGNORE); END;",
            "BEFORE DELETE ON main.meter_objects BEGIN SELECT RAISE(IGNORE); END;",
            "AFTER DELETE ON main.meter_objects BEGIN
                INSERT INTO meter_objects VALUES(OLD.journal,OLD.nonce,OLD.payload); END;",
        ] {
            let dir = tempfile::tempdir()?;
            let db = fresh(&dir.path().join("meter.db"))?;
            db.execute_batch(&format!("CREATE TEMP TRIGGER block_probe {trigger}"))?;
            let app = router(db, TOKEN);
            let failed = send(&app, req("PUT", &probe), PROBE_BODY).await;
            assert_eq!(
                failed.status(),
                StatusCode::SERVICE_UNAVAILABLE,
                "{trigger}"
            );
            assert!(!failed.headers().contains_key("x-bitapi-meter"));
            let page = send(&app, req("GET", &list), Body::empty()).await;
            assert_eq!(to_bytes(page.into_body(), 64).await?.as_ref(), b"[]");
        }
        Ok(())
    }

    #[tokio::test]
    async fn commit_failure_is_not_an_acknowledgement() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let db = fresh(&dir.path().join("meter.db"))?;
        db.execute_batch(
            "PRAGMA foreign_keys=ON;
             CREATE TEMP TABLE parent(id INTEGER PRIMARY KEY);
             CREATE TEMP TABLE child(id INTEGER REFERENCES parent(id) DEFERRABLE INITIALLY DEFERRED);
             CREATE TEMP TRIGGER fail_commit AFTER INSERT ON main.meter_objects
             BEGIN INSERT INTO child VALUES(1); END;
             CREATE TEMP TRIGGER fail_marker_commit AFTER INSERT ON main.meter_absent
             BEGIN INSERT INTO child VALUES(1); END;",
        )?;
        let app = router(db, TOKEN);
        let key = format!("/v1/meters/{JOURNAL}/{NONCE}");
        let failed = send(&app, req("PUT", &key), "opaque").await;
        assert_eq!(failed.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(!failed.headers().contains_key(header::ETAG));
        let get = send(&app, req("GET", &key), Body::empty()).await;
        assert_eq!(get.status(), StatusCode::NOT_FOUND);
        assert_eq!(get.headers()["x-bitapi-meter"], "missing");
        let failed = send(&app, req("POST", &key), Body::empty()).await;
        assert_eq!(failed.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(!failed.headers().contains_key("x-bitapi-meter"));
        let failed = send(&app, req("PUT", &format!("{key}?probe=1")), PROBE_BODY).await;
        assert_eq!(failed.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(!failed.headers().contains_key("x-bitapi-meter"));
        drop(app);
        let app = router(open(&dir.path().join("meter.db"))?, TOKEN);
        assert_eq!(
            send(&app, req("PUT", &key), "opaque").await.status(),
            StatusCode::CREATED
        );
        Ok(())
    }

    #[tokio::test]
    async fn confirmed_absence_survives_restart_without_listing_or_replacing_receipts()
    -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("meter.db");
        // Another journal can legitimately use the same nonce.
        fresh(&path)?.execute(
            "INSERT INTO meter_objects VALUES(?,?,x'ff')",
            params![NONCE, NONCE],
        )?;
        let list = format!("/v1/meters/{JOURNAL}");
        let key = format!("{list}/{NONCE}");
        let other = format!("/v1/meters/{NONCE}/{NONCE}");
        for _ in 0..2 {
            let app = router(open(&path)?, TOKEN);
            let missing = send(&app, req("GET", &key), Body::empty()).await;
            assert_eq!(missing.status(), StatusCode::NOT_FOUND);
            assert_eq!(missing.headers()["x-bitapi-meter"], "missing");
            let confirmed = send(&app, req("POST", &key), Body::empty()).await;
            assert_eq!(confirmed.status(), StatusCode::NO_CONTENT);
            assert_eq!(confirmed.headers()["x-bitapi-meter"], "absent");
            let visible = send(&app, req("GET", &list), Body::empty()).await;
            assert_eq!(to_bytes(visible.into_body(), 64).await?.as_ref(), b"[]");
            let present = send(&app, req("POST", &other), Body::empty()).await;
            assert_eq!(present.status(), StatusCode::CONFLICT);
            let stored = send(&app, req("GET", &other), Body::empty()).await;
            assert_eq!(to_bytes(stored.into_body(), 64).await?.as_ref(), &[255]);
        }
        let app = router(open(&path)?, TOKEN);
        let delete = req("DELETE", &key).header(header::IF_MATCH, etag(b"late"));
        assert_eq!(
            send(&app, delete, Body::empty()).await.status(),
            StatusCode::NOT_FOUND
        );
        let late = send(&app, req("PUT", &key), "late").await;
        assert_eq!(late.status(), StatusCode::CONFLICT);
        assert!(!late.headers().contains_key(header::ETAG));
        Ok(())
    }

    #[tokio::test]
    async fn unfinished_uploads_exclude_confirmation_only_for_the_same_key() -> anyhow::Result<()> {
        async fn partial(
            app: &Router,
            key: &str,
        ) -> (
            tokio::task::JoinHandle<Response>,
            tokio::sync::oneshot::Sender<()>,
        ) {
            let (read, started) = tokio::sync::oneshot::channel();
            let (finish, wait) = tokio::sync::oneshot::channel();
            let body = Body::from_stream(async_stream::stream! {
                yield Ok::<_, std::io::Error>(Bytes::from_static(b"first"));
                let _ = read.send(());
                let _ = wait.await;
                yield Ok::<_, std::io::Error>(Bytes::from_static(b"last"));
            });
            let put = req("PUT", key);
            let app = app.clone();
            let upload = tokio::spawn(async move { send(&app, put, body).await });
            started.await.unwrap();
            (upload, finish)
        }
        let dir = tempfile::tempdir()?;
        let app = router(fresh(&dir.path().join("meter.db"))?, TOKEN);
        let key = format!("/v1/meters/{JOURNAL}/{NONCE}");
        let other = format!("/v1/meters/{JOURNAL}/{JOURNAL}");
        let (first, finish) = partial(&app, &key).await;
        let (second, _cancel) = partial(&app, &key).await;
        second.abort();
        assert!(second.await.is_err());
        let blocked = send(&app, req("POST", &key), Body::empty()).await;
        assert_eq!(blocked.status(), StatusCode::CONFLICT);
        assert!(!blocked.headers().contains_key("x-bitapi-meter"));
        let (cancelled, _cancel_other) = partial(&app, &other).await;
        cancelled.abort();
        assert!(cancelled.await.is_err());
        let unrelated = send(&app, req("POST", &other), Body::empty()).await;
        assert_eq!(unrelated.status(), StatusCode::NO_CONTENT);
        finish.send(()).unwrap();
        assert_eq!(first.await?.status(), StatusCode::CREATED);
        let stored = send(&app, req("GET", &key), Body::empty()).await;
        assert_eq!(
            to_bytes(stored.into_body(), 64).await?.as_ref(),
            b"firstlast"
        );
        Ok(())
    }

    #[tokio::test]
    async fn lists_only_the_requested_journal_in_exclusive_pages() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let mut db = fresh(&dir.path().join("meter.db"))?;
        let keys = (0..66).map(|n| format!("{n:032x}")).collect::<Vec<_>>();
        let tx = db.transaction()?;
        for key in keys.iter().rev() {
            tx.execute(
                "INSERT INTO meter_objects VALUES(?,?,x'01')",
                params![JOURNAL, key],
            )?;
        }
        tx.execute(
            "INSERT INTO meter_objects VALUES(?,?,x'02')",
            params![NONCE, keys[0]],
        )?;
        tx.commit()?;
        let app = router(db, TOKEN);
        for (query, expected) in [
            (String::new(), &keys[..64]),
            ("?after=".to_owned(), &keys[..64]),
            (format!("?after={}", keys[63]), &keys[64..]),
            (format!("?after={}", keys[65]), &keys[66..]),
        ] {
            let path = format!("/v1/meters/{JOURNAL}{query}");
            let page = send(&app, req("GET", &path), Body::empty()).await;
            assert_eq!(page.status(), StatusCode::OK);
            let bytes = to_bytes(page.into_body(), 4096).await?;
            assert_eq!(serde_json::from_slice::<Vec<String>>(&bytes)?, expected);
        }
        Ok(())
    }
}
