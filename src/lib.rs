#![recursion_limit = "256"]
// Older installations keep a separate indexed ID. Do not rewrite settled snapshots.
macro_rules! usage_id_sql {
    ($before:literal, $after:literal) => {
        if cfg!(feature="indexed-usage") {
            concat!($before, "coalesce(nullif(request_id,''),CASE WHEN json_valid(pricing_snapshot) THEN json_extract(pricing_snapshot,'$.request_id') END)", $after)
        } else {
            concat!($before, "CASE WHEN json_valid(pricing_snapshot) THEN json_extract(pricing_snapshot,'$.request_id') END", $after)
        }
    }
}
mod admin;
mod alerts;
mod anthropic;
mod audio;
mod audit;
mod auth;
mod backup;
pub mod balance_notice;
mod cases;
mod catalog;
mod channels;
mod checkout;
mod close_account;
pub mod edition;
mod server;
pub use server::serve;
pub mod db;
pub mod disk;
mod funds;
mod gateway;
mod gemini;
mod guard;
mod image_edit;
mod keys;
mod mail;
mod market;
mod mcp;
mod meter_store;
mod monitor;
mod notices;
mod payment;
mod pool;
mod portal;
mod pricing;
mod principal;
mod privacy;
pub mod storage;
#[cfg(test)]
#[path = "../tests/support/postgres.rs"]
mod test_postgres;

mod protocol;
mod proxies;
mod referrals;
mod registration;
mod reports;
mod resources;
mod rewards;
mod settings;
mod sharing;
mod sms;
mod staff;
mod statements;
mod subscriptions;
mod teams;
mod verification;
mod wallet;

use axum::{
    Json, Router,
    body::to_bytes,
    extract::{ConnectInfo, Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tower_http::{
    compression::CompressionLayer,
    services::{ServeDir, ServeFile},
    set_header::SetResponseHeaderLayer,
};

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
pub fn int(v: &Value) -> i64 {
    v.as_i64().unwrap_or(0)
}
pub fn num(v: &Value) -> f64 {
    v.as_f64().unwrap_or(0.)
}
pub fn text(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}
pub fn required<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    let value = text(&v[key]).trim();
    if value.is_empty() {
        Err(Error::bad(format!("缺少 {key}")))
    } else {
        Ok(value)
    }
}
pub fn opt(name: &str, default: &str) -> String {
    std::env::var(format!("BITAPI_{name}"))
        .or_else(|_| std::env::var(format!("POOLGATE_{name}")))
        .unwrap_or_else(|_| default.to_owned())
}
#[derive(Debug, Clone, Default)]
struct ErrorInfo {
    details: Option<Value>,
    code: Option<&'static str>,
    request_id: Option<String>,
    log_reason: Option<String>,
    upstream_http: Option<StatusCode>,
    // Internal meter for an unsuccessful collected Responses stream.
    // Never included in the public error response.
    upstream_usage: Option<Value>,
    // In-band errors have an HTTP 200 envelope. Only explicit server
    // failures should increment the channel's circuit breaker.
    in_band_channel_fault: Option<bool>,
    duplicate_request: bool,
    retry_until: Option<i64>,
}
#[derive(Debug, Clone)]
pub struct Error(pub StatusCode, pub String, Option<Box<ErrorInfo>>);
pub type Result<T> = std::result::Result<T, Error>;
impl Error {
    pub fn new(status: StatusCode, message: String) -> Self {
        Self(status, message, None)
    }
    fn payment(code: &str, message: String, mut details: Value) -> Self {
        details["code"] = json!(code);
        details["message"] = json!(message);
        Self(
            StatusCode::PAYMENT_REQUIRED,
            message,
            Some(Box::new(ErrorInfo {
                details: Some(details),
                ..Default::default()
            })),
        )
    }
    fn with_code(mut self, code: &'static str) -> Self {
        self.2.get_or_insert_with(Default::default).code = Some(code);
        self
    }
    fn with_request_id(mut self, id: String) -> Self {
        self.2.get_or_insert_with(Default::default).request_id = Some(id);
        self
    }
    /// Marks an HTTP error received from the dispatched model request.
    pub fn with_upstream_http(self) -> Self {
        let status = self.0;
        self.with_upstream_http_status(status)
    }
    /// Retain the model response status when an adapter maps the public error.
    pub fn with_upstream_http_status(mut self, status: StatusCode) -> Self {
        self.2.get_or_insert_with(Default::default).upstream_http = Some(status);
        self
    }
    fn upstream_http_status(&self) -> Option<StatusCode> {
        self.2.as_ref().and_then(|info| info.upstream_http)
    }
    // Extension messages can contain request or provider data. Keep their public
    // response unchanged, but only persist a gateway-authored explanation.
    pub fn with_log_reason(mut self, reason: impl Into<String>) -> Self {
        self.2.get_or_insert_with(Default::default).log_reason = Some(reason.into());
        self
    }
    fn log_reason(&self) -> String {
        let reason = self
            .2
            .as_ref()
            .and_then(|info| info.log_reason.as_deref())
            .unwrap_or(&self.1);
        match reason {
            "internal error" => "网关内部错误".into(),
            "not found" => "请求的资源不存在".into(),
            "invalid or expired token" => "身份验证失败".into(),
            s => audit::agent(s),
        }
    }
    pub fn bad(s: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, s.into())
    }
    pub fn forbidden(s: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, s.into())
    }
    pub fn unauthorized() -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "invalid or expired token".into())
    }
    pub fn conflict(s: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, s.into())
    }
    fn duplicate_request() -> Self {
        let mut error = Self::conflict("该请求已处理");
        error
            .2
            .get_or_insert_with(Default::default)
            .duplicate_request = true;
        error
    }
    fn is_duplicate_request(&self) -> bool {
        self.2.as_ref().is_some_and(|info| info.duplicate_request)
    }
    pub fn missing() -> Self {
        Self::new(StatusCode::NOT_FOUND, "not found".into())
    }
    pub fn internal() -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal error".into())
    }
    pub fn upstream(s: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_GATEWAY, s.into())
    }
    pub fn limited() -> Self {
        Self::new(
            StatusCode::TOO_MANY_REQUESTS,
            "请求过于频繁，请稍后重试".into(),
        )
    }
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.1)
    }
}
impl std::error::Error for Error {}
impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        if let Some(code) = e.sqlite_error_code() {
            if code == rusqlite::ErrorCode::ConstraintViolation {
                return Self::conflict("记录冲突或不符合约束");
            }
            eprintln!("SQLite error: {code:?}");
        } else {
            eprintln!("SQLite operation failed: {:?}", std::mem::discriminant(&e));
        }
        Self::internal()
    }
}
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let info = self.2.map(|v| *v).unwrap_or_default();
        let detail = info.details.unwrap_or(Value::String(self.1));
        let mut body = json!({"detail":detail});
        if let Some(code) = info.code {
            body["code"] = json!(code);
        }
        let mut response = (self.0, Json(body)).into_response();
        if let Some(id) = info.request_id.and_then(|s| s.parse().ok()) {
            response.headers_mut().insert("x-request-id", id);
        }
        response
    }
}
pub struct Config {
    pub bind: String,
    pub path: PathBuf,
    pub assets: PathBuf,
    pub auto_setup: bool,
    pub email: String,
    pub password: String,
    pub group: String,
    pub jwt: String,
    pub admin_key: String,
    pub api_key: String,
    pub secure: bool,
    pub ttl: i64,
}
impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        let option = |k: &str, default: &str| {
            opt(k, &std::env::var(k).unwrap_or_else(|_| default.to_string()))
        };
        let auto_setup = match option("AUTO_SETUP", "false").trim().to_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => true,
            "0" | "false" | "no" | "off" | "" => false,
            _ => anyhow::bail!("AUTO_SETUP 应设置为 true 或 false"),
        };
        Ok(Self {
            bind: format!("{}:{}", opt("HOST", "127.0.0.1"), opt("PORT", "8181")),
            path: opt("DB", "data/bitapi-rust.db").into(),
            assets: opt("ASSETS", ".").into(),
            auto_setup,
            email: option("ADMIN_EMAIL", "admin@example.com"),
            password: option("ADMIN_PASSWORD", ""),
            jwt: opt("JWT_SECRET", ""),
            admin_key: opt("ADMIN_KEY", ""),
            api_key: opt("API_KEY", ""),
            group: opt("DEFAULT_GROUP", "free"),
            secure: {
                let site = opt("SITE_URL", "");
                let insecure_flag = matches!(
                    opt("INSECURE_COOKIES", "")
                        .trim()
                        .to_ascii_lowercase()
                        .as_str(),
                    "1" | "true" | "yes" | "on"
                );
                let local_http = url::Url::parse(&site).is_ok_and(|u| {
                    u.scheme() == "http"
                        && matches!(u.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
                });
                let secure = !(insecure_flag || local_http);
                if secure && !site.trim().to_ascii_lowercase().starts_with("https://") {
                    eprintln!(
                        "bit-api: Cookie Secure is enabled (SITE_URL is not https://). For non-loopback HTTP deployments, set BITAPI_INSECURE_COOKIES=true."
                    );
                }
                secure
            },
            ttl: opt("JWT_TTL", "604800").parse::<i64>()?.max(1),
        })
    }
}
#[derive(Clone)]
pub struct App {
    pub db: db::Db,
    cfg: Arc<Config>,
    trust_proxy_headers: bool,
    max_request_bytes: usize,
    max_ticket_bytes: usize,
    setup: Arc<Mutex<Option<String>>>,
    throttle: Arc<Mutex<HashMap<String, Vec<i64>>>>,
    recovery: Arc<Mutex<wallet::PendingRecovery>>,
    meters: Arc<wallet::Journal>,
    meter_recovery: Arc<tokio::sync::Mutex<()>>,
    stored_chat: Arc<gateway::stored_chat::Recovery>,
    order_cursor: Arc<tokio::sync::Mutex<payment::ReconcileRange>>,
    client: reqwest::Client,
    proxy_clients: Arc<Mutex<HashMap<String, reqwest::Client>>>,
    active: Arc<Mutex<HashMap<String, i64>>>,
    scheduler: Arc<gateway::scheduler::Scheduler>,
    gateway_shutdown: tokio::sync::watch::Sender<bool>,
    backup_lock: Arc<Mutex<()>>,
    official_sync: Arc<tokio::sync::Mutex<()>>,
    alerts: Arc<alerts::Alerts>,
    monitor: Arc<monitor::Monitor>,
    resources: Arc<resources::History>,
    capacity: Arc<Mutex<disk::Capacity>>,
    mcp: Arc<Mutex<mcp::Pool>>,
    native: Arc<pool::native::State>,
    market: Arc<market::Market>,
    vault: Arc<privacy::Vault>,
    guard: Arc<guard::Runtime>,
}
impl App {
    pub fn http(&self) -> &reqwest::Client {
        &self.client
    }
    pub fn secure_cookies(&self) -> bool {
        self.cfg.secure
    }
    pub async fn audit_worker(self) {
        guard::serve(self).await
    }
    pub async fn maintain(&self) -> Result<()> {
        if let Err(e) = self.recover_meters().await {
            eprintln!("Meter recovery failed: {e}");
        }
        if let Ok(mut limits) = self.throttle.lock() {
            gateway::prune_throttles(&mut limits, now());
        }
        // Expiry must still run if a later upstream reconciliation fails.
        let worker = self.clone();
        if let Err(e) = self.db.run(move |_| worker.vault.maintain(&worker)).await {
            eprintln!("Privacy maintenance failed: {e}");
        }
        let app = self.clone();
        if !self.pending() {
            market::maintenance(self).await;
            payment::reconcile(self).await?;
            if let Err(e) = gateway::diagnostics::due(self).await {
                eprintln!("Account tests failed: {e}");
            }
            if let Err(e) = monitor::schedule(self, false).await {
                eprintln!("Model monitoring failed: {e}");
            }
        }
        self.db
            .run(move |c| {
                wallet::expire(c, None)?;
                let mut recovery = app.recovery.lock().map_err(|_| Error::internal())?;
                if let Err(e) = recovery.run(c, now()) {
                    eprintln!("Pending wallet settlement recovery failed: {e}");
                }
                drop(recovery);
                subscriptions::due(c)?;
                if !auth::pending(c)? {
                    if let Err(e) = app.alert_pending(c) {
                        eprintln!("Could not check pending alerts: {e}")
                    }
                    backup::run(&app, c, false)?;
                }
                Ok(())
            })
            .await
    }
    async fn recover_meters(&self) -> Result<()> {
        if !self.meters.needs_recovery() {
            return Ok(());
        }
        let _guard = self.meter_recovery.lock().await;
        let local = self.meters.clone();
        let disk = tokio::task::spawn_blocking(move || local.repair())
            .await
            .map_err(|_| Error::internal())?;
        let journal = self.meters.clone();
        // Even if the local volume is still unavailable the primary may
        // have recovered. Do not postpone protecting the outstanding cost.
        self.db.run(move |c| journal.recover(c)).await?;
        disk
    }
    pub async fn release_interrupted(&self) -> Result<()> {
        let _guard = self.meter_recovery.lock().await;
        let journal = self.meters.clone();
        self.db.run(move |c| journal.release_interrupted(c)).await
    }
    pub fn open(cfg: Config) -> anyhow::Result<Self> {
        Self::open_target(cfg, None, None, None, None)
    }
    pub fn open_postgres(cfg: Config, url: &str) -> anyhow::Result<Self> {
        Self::open_target(cfg, Some(url), None, None, None)
    }
    fn open_target(
        mut cfg: Config,
        postgres: Option<&str>,
        meter_dir: Option<PathBuf>,
        rescue_dir: Option<PathBuf>,
        remote: Option<wallet::Remote>,
    ) -> anyhow::Result<Self> {
        let reuse = opt("REQUIRE_EXISTING_DB", "") == "1";
        if reuse && postgres.is_none() {
            anyhow::ensure!(
                cfg.path.is_absolute()
                    && cfg.path.is_file()
                    && std::fs::metadata(&cfg.path)?.len() > 0,
                "缺少指定的既有数据库"
            );
        }
        if let Some(p) = cfg.path.parent() {
            std::fs::create_dir_all(p)?;
        }
        let mut db = match postgres {
            Some(url) => db::Db::postgres(
                url,
                &cfg.group,
                reuse || (cfg.path.try_exists()? && cfg.path.metadata()?.len() > 0),
            )?,
            None => db::Db::open(&cfg.path, &cfg.group)?,
        };
        let fresh = db.startup(auth::pending)?;
        anyhow::ensure!(!reuse || !fresh, "既有站点没有初始化数据，拒绝创建新账号");
        auth::secrets(&mut cfg, fresh)?;
        let code = if fresh && cfg.auto_setup {
            let admin = db.startup(|c| auth::setup(c, &cfg.email, &cfg.password))?;
            println!("[bitapi] admin email: {}", text(&admin["email"]));
            if let Some(p) = admin["generated_password"].as_str() {
                println!("[bitapi] admin password: {p}");
            }
            None
        } else if fresh {
            let code = auth::random(18);
            println!("[bitapi] 打开 /setup 初始化管理员。setup code: {code}");
            Some(code)
        } else {
            None
        };
        cfg.password.clear();
        let market = market::Market::default();
        market.middleware.store(
            db.startup(market::hooks::active)?,
            std::sync::atomic::Ordering::Release,
        );
        let vault = Arc::new(privacy::Vault::open(&cfg.path, postgres, reuse)?);
        let capacity = db.startup(|c| disk::Capacity::read(c, &vault))?;
        let base = |dir: Option<PathBuf>, key: &str| -> anyhow::Result<PathBuf> {
            let Some(dir) = dir else {
                return Ok(cfg.path.clone());
            };
            anyhow::ensure!(
                dir.is_absolute() && dir.is_dir(),
                "{key} 必须是已挂载的绝对目录"
            );
            Ok(dir.join(
                cfg.path
                    .file_name()
                    .ok_or_else(|| anyhow::anyhow!("BITAPI_DB 缺少文件名"))?,
            ))
        };
        let meters = wallet::Journal::open_target(
            &base(meter_dir, "BITAPI_METER_DIR")?,
            &base(rescue_dir, "BITAPI_METER_RESCUE_DIR")?,
            remote,
        )?;
        db.meters = Some(meters.clone());
        let app = Self {
            vault,
            meters,
            meter_recovery: Default::default(),
            stored_chat: Arc::new(gateway::stored_chat::Recovery::new(&opt(
                "STORED_CHAT_CHANNELS",
                "",
            ))),
            capacity: Arc::new(Mutex::new(capacity)),
            guard: Default::default(),
            db,
            cfg: Arc::new(cfg),
            trust_proxy_headers: matches!(
                opt("TRUST_PROXY_HEADERS", "")
                    .trim()
                    .to_ascii_lowercase()
                    .as_str(),
                "true" | "yes" | "on" | "1"
            ),
            max_request_bytes: opt("MAX_REQUEST_BYTES", "12582912")
                .parse::<usize>()?
                .max(1),
            // Five 2 MiB images expand to 13.34 MiB in JSON. Respect an explicit site cap.
            max_ticket_bytes: opt("MAX_REQUEST_BYTES", "14680064")
                .parse::<usize>()?
                .max(1),
            setup: Arc::new(Mutex::new(code)),
            throttle: Default::default(),
            recovery: Default::default(),
            order_cursor: Default::default(),
            active: Default::default(),
            scheduler: Default::default(),
            gateway_shutdown: tokio::sync::watch::Sender::new(false),
            backup_lock: Default::default(),
            official_sync: Default::default(),
            alerts: Arc::new(alerts::Alerts::configured()),
            client: http_client().build()?,
            proxy_clients: Default::default(),
            monitor: Default::default(),
            resources: Default::default(),
            mcp: Default::default(),
            native: Default::default(),
            market: Arc::new(market),
        };
        // Opening the database alone must not retire user credentials. Wait
        // until the instance secrets, vault, meters and configuration are valid.
        app.db.startup(|c| {
            db::write(c, |tx| {
                db::Db::upgrade_key_groups(tx)?;
                channels::upgrade_native_messages(tx)
            })
        })?;
        Ok(app)
    }
    fn pending(&self) -> bool {
        self.setup.lock().expect("setup lock").is_some()
    }
}
fn http_client() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(Duration::from_secs(10))
        .pool_idle_timeout(Duration::from_secs(75))
}
#[derive(Clone)]
pub struct Call {
    pub method: String,
    pub path: String,
    q: HashMap<String, String>,
    headers: HeaderMap,
    pub ip: IpAddr,
    pub body: Value,
    models: Vec<String>,
    session_uid: Option<i64>,
    audio: Option<audio::Upload>,
    image_edit: Option<image_edit::Upload>,
    upstream_ws: Option<gateway::socket::Session>,
}
impl Call {
    fn header(&self, key: &str) -> &str {
        self.headers
            .get(key)
            .and_then(|x| x.to_str().ok())
            .unwrap_or("")
    }
    pub fn query(&self, key: &str) -> &str {
        self.q.get(key).map(String::as_str).unwrap_or("")
    }
    fn n(&self, key: &str, default: i64) -> i64 {
        self.query(key).parse().unwrap_or(default)
    }
    fn page(&self) -> (i64, i64) {
        (
            self.n("limit", 50).clamp(1, 500),
            self.n("offset", 0).max(0),
        )
    }
    fn bearer(&self) -> &str {
        self.header("authorization")
            .strip_prefix("Bearer ")
            .unwrap_or("")
            .trim()
    }
    pub fn cookie(&self, k: &str) -> &str {
        self.header("cookie")
            .split(';')
            .filter_map(|kv| kv.trim().split_once('='))
            .find(|(key, _)| *key == k)
            .map(|(_, v)| v)
            .unwrap_or("")
    }
}
pub fn router(app: App) -> Router {
    use axum::routing::get;
    let base = &app.cfg.assets;
    let page = |file: &str| ServeFile::new(base.join(file));
    let public = Router::new()
        .route_service("/", page("home.html"))
        .route_service("/portal", page("portal.html"))
        .route_service("/portal/", page("portal.html"))
        .route_service("/setup", page("portal.html"))
        .route_service("/portal-app.js", page("portal-app.js"))
        .route_service("/mcp-guide", page("mcp.html"))
        .nest_service("/static", ServeDir::new(base.join("static")))
        .layer(CompressionLayer::new())
        .layer(SetResponseHeaderLayer::overriding(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static("no-cache"),
        ))
        .layer(axum::middleware::from_fn_with_state(
            app.clone(),
            page_guard,
        ));
    public
        .route("/health", get(|| async { Json(json!({"ok":true})) }))
        .fallback(dispatch)
        .layer(axum::extract::DefaultBodyLimit::max(audio::limit()))
        .with_state(app)
}
async fn page_guard(
    State(app): State<App>,
    req: Request,
    next: axum::middleware::Next,
) -> Response {
    match req.uri().path() {
        "/" | "/portal" | "/portal/" if app.pending() => Redirect::to("/setup").into_response(),
        "/setup" if !app.pending() => Redirect::to("/portal#/login").into_response(),
        _ => next.run(req).await,
    }
}
fn client_ip(peer: IpAddr, headers: &HeaderMap, trusted: bool) -> IpAddr {
    if trusted {
        let forwarded = headers
            .get_all("x-forwarded-for")
            .iter()
            .next_back()
            .or_else(|| headers.get("x-real-ip"));
        if let Some(addr) = forwarded
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.rsplit(',').next()?.trim().parse::<IpAddr>().ok())
        {
            return addr.to_canonical();
        }
    }
    peer.to_canonical()
}

async fn dispatch(State(app): State<App>, req: Request) -> Result<Response> {
    if matches!(req.method().as_str(), "GET" | "HEAD")
        && req.uri().path().starts_with("/media/gen/")
    {
        return privacy::media::serve(&app, req).await;
    }
    let ip = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|i| i.0.ip())
        .unwrap_or(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
    let ip = client_ip(ip, req.headers(), app.trust_proxy_headers);
    let (parts, body) = req.into_parts();
    let path = parts.uri.path().to_owned();
    let mut models = Vec::new();
    let q = url::form_urlencoded::parse(parts.uri.query().unwrap_or("").as_bytes())
        .into_owned()
        .inspect(|(k, v)| {
            if k == "models" && !models.contains(v) {
                models.push(v.clone());
            }
        })
        .collect();
    let mut parts = parts;
    let mut call = Call {
        method: parts.method.to_string(),
        path,
        q,
        headers: std::mem::take(&mut parts.headers),
        ip,
        body: json!({}),
        models,
        session_uid: None,
        audio: None,
        image_edit: None,
        upstream_ws: None,
    };
    if call.method == "GET"
        && matches!(
            call.path.as_str(),
            "/v1/responses" | "/backend-api/codex/responses"
        )
    {
        parts.headers = call.headers.clone();
        return gateway::responses::upgrade(&app, call, parts).await;
    }
    if call.method == "POST"
        && matches!(
            call.path.as_str(),
            "/v1/audio/transcriptions" | "/v1/images/edits"
        )
    {
        parts.headers = call.headers.clone();
        let upload = Request::from_parts(parts, body);
        let input = if call.path == "/v1/audio/transcriptions" {
            audio::parse(&app, &mut call, upload).await
        } else {
            image_edit::parse(&app, &mut call, upload).await
        };
        return match input {
            Ok(()) => gateway::handle(&app, call).await,
            Err(e) => gateway::reject_input(&app, call, e).await,
        };
    }
    let ticket = call.method == "POST"
        && (call.path == "/api/service/cases"
            || call
                .path
                .strip_prefix("/api/service/cases/")
                .and_then(|p| p.strip_suffix("/actions"))
                .is_some_and(|id| id.parse::<i64>().is_ok()));
    let limit = if ticket {
        app.max_ticket_bytes
    } else {
        app.max_request_bytes
    };
    let mut raw = match to_bytes(body, limit).await {
        Ok(bytes) => Some(bytes),
        Err(_) => {
            let e = Error::new(StatusCode::PAYLOAD_TOO_LARGE, "请求体过大".into());
            return gateway::reject_input(&app, call, e).await;
        }
    };
    if let Some(login) = edition::current().login
        && call.method == "GET"
        && call.path == login.callback_path()
        && !app.pending()
    {
        return login.callback(&app, &call).await;
    }
    if call.path == "/mcp" || call.path.starts_with("/mcp/") || call.path == "/admin/mcp/keys" {
        return mcp::handle(&app, call, raw.take().unwrap_or_default()).await;
    }
    if call.path.starts_with("/pay/notify/") {
        let query = parts.uri.query().unwrap_or("");
        let body_bytes = raw.take().unwrap_or_default();
        if !query.is_empty() && !body_bytes.is_empty() {
            return Err(Error::bad("请勿混用两种通知参数"));
        }
        return payment::callback(
            &app,
            &call,
            if body_bytes.is_empty() {
                query.as_bytes()
            } else {
                &body_bytes
            },
        )
        .await;
    }
    if call.path.starts_with("/pay/return/") && call.method == "GET" {
        return Ok(Redirect::to("/portal#/orders?tab=all").into_response());
    }
    if call.path != "/api/admin/plugins/magpie/upload"
        && !call
            .path
            .starts_with("/api/admin/plugins/magpie/fingerprint/api/")
        && let Some(body_bytes) = raw.take()
        && !body_bytes.is_empty()
    {
        call.body = match serde_json::from_slice(&body_bytes) {
            Ok(body) => body,
            Err(_) => return gateway::reject_input(&app, call, Error::bad("无效的 JSON")).await,
        };
    }
    if call.path == "/invite" && call.method == "GET" {
        let code = call.query("ref").trim().to_uppercase();
        let query = if code.is_empty() || code.chars().count() > 64 {
            "invalid_ref=1".to_owned()
        } else {
            url::form_urlencoded::Serializer::new(String::new())
                .append_pair("ref", &code)
                .finish()
        };
        return Ok(Redirect::to(&format!("/portal#/register?{query}")).into_response());
    }
    if call.path.starts_with("/v1/") || call.path.starts_with("/backend-api/codex/") {
        return gateway::handle(&app, call).await;
    }
    if call.path != "/pricing-seed.json"
        && !call.path.starts_with("/api/")
        && !call.path.starts_with("/admin/")
    {
        return Err(Error::missing());
    }
    if app.pending() && !matches!(call.path.as_str(), "/api/setup" | "/api/setup/status") {
        return Err(Error::conflict("请先完成初始化"));
    }
    // Bound portal admission before auth queues a database task. Provider
    // callbacks, the gateway and already admitted settlements are independent.
    let _portal = app.db.admit_portal()?;
    let cx = Arc::new(call);
    let (work, app2) = (cx.clone(), app.clone());
    let user = app
        .db
        .run(move |c| auth::authorize(&app2, c, &work))
        .await?;
    if cx.method == "GET"
        && let Some(id) = cx.path.strip_prefix("/api/data/files/")
    {
        let (handle, token) = (app.clone(), id.to_owned());
        return app
            .db
            .run(move |_| privacy::package::download(&handle, &user, &token))
            .await;
    }
    if cx.path == "/pricing-seed.json" && cx.method == "GET" {
        if user["role"] != "admin" {
            let guest = user.is_null();
            let access = app
                .db
                .run(move |c| Ok(catalog::price_access(&portal::site(c)?["features"], guest)))
                .await?;
            if access != "visible" {
                return Err(Error::forbidden("当前无法查看价格"));
            }
        }
        return Ok((
            [
                (header::CONTENT_TYPE, "application/json"),
                (header::CACHE_CONTROL, "private, no-store"),
            ],
            pricing::seed_json(),
        )
            .into_response());
    }
    if cx.method == "GET"
        && let Some(path) = cx.path.strip_prefix("/api/service/cases/")
        && let Some((cid, eid)) = path.split_once("/files/")
    {
        let cid = cid.parse().map_err(|_| Error::missing())?;
        let eid = eid.parse().map_err(|_| Error::missing())?;
        return app
            .db
            .run(move |c| cases::download(c, &cx, int(&user["id"]), cid, eid))
            .await;
    }
    if cx.method == "GET"
        && let Some(id) = cx
            .path
            .strip_prefix("/api/service/cases/")
            .and_then(|p| p.strip_suffix("/invoice"))
            .and_then(|s| s.parse().ok())
    {
        return app
            .db
            .run(move |c| cases::invoice::download(c, &cx, int(&user["id"]), id))
            .await;
    }
    if let Some(login) = edition::current().login
        && matches!(
            cx.path.as_str(),
            "/api/register" | "/api/register/code" | "/api/register/sms-code"
        )
    {
        login.check_registration()?;
    }
    if let Some(answer) = verification::check(&app, &cx).await? {
        return Ok(answer);
    }
    if cx.method == "POST"
        && let Some(login) = edition::current().login
        && edition::login_path(&cx.path)
    {
        return login.handle(&app, cx, user).await;
    }
    if cx.method == "GET"
        && matches!(
            cx.path.as_str(),
            "/api/usage/export.csv" | "/api/admin/usage/export.csv"
        )
    {
        let uid = (cx.path == "/api/usage/export.csv").then(|| int(&user["id"]));
        return app.db.report(move |c| reports::export(c, &cx, uid)).await;
    }
    if cx.method == "POST"
        && matches!(
            cx.path.as_str(),
            "/api/playground/chat" | "/api/playground/media"
        )
    {
        let mut call = Arc::try_unwrap(cx).map_err(|_| Error::internal())?;
        call.session_uid = Some(int(&user["id"]));
        return gateway::playground(&app, call, user).await;
    }
    let admin_write = cx.method != "GET"
        && (cx.path.starts_with("/api/ops/")
            || cx.path.starts_with("/api/admin/")
            || cx.path.starts_with("/admin/"));
    let start = std::time::Instant::now();
    let audit_id = if admin_write {
        let (call, u) = (cx.clone(), user.clone());
        app.db
            .run(move |c| {
                if u["role"] != "admin"
                    && staff::permissions(c, &u)?
                        .as_array()
                        .is_none_or(Vec::is_empty)
                {
                    return Ok(None);
                }
                audit::start(c, &call, &u).map(Some)
            })
            .await?
    } else {
        None
    };
    let result = match (cx.method.as_str(), cx.path.as_str()) {
        ("GET", "/api/admin/resources") => {
            let window = cx.q.get("window").map(String::as_str).unwrap_or("5m");
            let mut snapshot = app.resources.snapshot(window)?;
            snapshot["storage"] = app.storage_status()?;
            Ok(snapshot)
        }
        ("POST", "/api/admin/pricing/official/sync") => {
            pricing::official::sync::run(&app, Some(int(&user["id"]))).await
        }
        ("POST", "/api/admin/plugins/magpie/upload") => {
            market::upload::preview(&app, int(&user["id"]), raw.take().unwrap_or_default()).await
        }
        (_, p)
            if p.starts_with("/api/admin/plugins/magpie/fingerprint/api/")
                || (cx.method == "POST"
                    && p.starts_with("/api/admin/pool/accounts/")
                    && p.ends_with("/test-image")) =>
        {
            let result = if let Some(account) = p.strip_prefix("/api/admin/pool/accounts/") {
                match account
                    .strip_suffix("/test-image")
                    .and_then(|s| s.parse().ok())
                {
                    Some(id) => gateway::diagnostics::image(&app, id, &cx.body).await,
                    None => Err(Error::missing()),
                }
            } else {
                market::pages::proxy(
                    &app,
                    &cx,
                    p.trim_start_matches("/api/admin/plugins/magpie/fingerprint/api/"),
                    raw.take().unwrap_or_default(),
                )
                .await
            };
            if let Some(id) = audit_id {
                let status = result
                    .as_ref()
                    .map(|v| v.status().as_u16())
                    .unwrap_or_else(|e| e.0.as_u16());
                let path = p.to_owned();
                app.db
                    .run(move |c| {
                        audit::complete(c, id, &path, status, start.elapsed().as_millis() as i64)
                    })
                    .await?;
            }
            return result;
        }
        (_, p)
            if p.starts_with("/api/admin/plugins/magpie")
                || p.starts_with("/api/admin/plugins/providers/") =>
        {
            market::handle(&app, &cx, int(&user["id"])).await
        }
        ("POST", p)
            if p == "/api/orders"
                || p.starts_with("/api/checkout/quotes/") && p.ends_with("/confirm")
                || p.starts_with("/api/checkout/orders/") && !p.ends_with("/cancel")
                || p.starts_with("/api/admin/orders/") && p.ends_with("/requery") =>
        {
            payment::order(&app, &cx, int(&user["id"])).await
        }
        ("POST", "/api/data/export") => privacy::package::submit(&app, &user, &cx.body).await,
        ("POST", path)
            if path.starts_with("/api/admin/proxy-pool/") && path.ends_with("/check") =>
        {
            proxies::check(&app, path).await
        }
        ("POST", "/api/register/sms-code") => sms::challenge(&app, cx.clone()).await,
        ("POST", "/api/share/keys" | "/api/share/keys/models" | "/api/share/keys/test") => {
            sharing::handle(&app, int(&user["id"]), &cx).await
        }
        ("POST", "/api/admin/model-status/run") => monitor::schedule(&app, true).await,
        ("POST", path) if path.starts_with("/api/ops/funds/lookup/") => {
            gateway::stored_chat::manual(&app, &user, &cx).await
        }
        ("POST", "/api/ops/probe") => monitor::incidents::trigger(&app, &user, &cx.path).await,
        ("POST", p) if p.starts_with("/api/ops/alerts/") && p.ends_with("/retry") => {
            monitor::incidents::trigger(&app, &user, p).await
        }
        ("POST", "/api/admin/pool/pat/gpt") => pool::native::pat(&app, &cx.body).await,
        ("POST", "/api/admin/pool/oauth/gpt/finish") => {
            pool::native::finish(&app, &cx, int(&user["id"])).await
        }
        ("POST", "/api/admin/pool/bulk") => pool::batch::bulk(&app, cx.clone()).await,
        (_, p)
            if p.starts_with("/api/admin/pool/accounts/")
                && (p.contains("/gpt-actions") || p.ends_with("/referrals")) =>
        {
            pool::native::actions::handle(&app, &cx, int(&user["id"])).await
        }
        ("POST", path)
            if path.starts_with("/api/admin/pool/proxies/") && path.ends_with("/test") =>
        {
            let id = path
                .trim_start_matches("/api/admin/pool/proxies/")
                .trim_end_matches("/test")
                .parse::<i64>()
                .map_err(|_| Error::missing())?;
            proxies::check(&app, &format!("/api/admin/proxy-pool/{id}/check")).await
        }
        ("POST", "/admin/scan") => pool::legacy::scan(&app, cx.query("channel")).await,
        ("POST", path)
            if path.starts_with("/api/admin/pool/accounts/")
                && (path.ends_with("/models/detect")
                    || path.ends_with("/sync")
                    || path.ends_with("/action/usage")
                    || path.ends_with("/action/privacy")
                    || path.ends_with("/action/balance")
                    || path.ends_with("/action/refresh")) =>
        {
            let (id, action) = path
                .trim_start_matches("/api/admin/pool/accounts/")
                .split_once('/')
                .ok_or_else(Error::missing)?;
            pool::legacy::probe(&app, id.parse().map_err(|_| Error::missing())?, action, &cx).await
        }
        ("POST", "/api/admin/channels/discover") => channels::discover(&app, &cx).await,
        ("POST", "/api/admin/channels/health-check-all") => {
            gateway::diagnostics::health_check_all(&app).await
        }
        ("POST", path) if path.starts_with("/api/admin/channels/") && path.ends_with("/test") => {
            let name = path
                .trim_start_matches("/api/admin/channels/")
                .trim_end_matches("/test");
            gateway::diagnostics::manual(&app, Some(name.into()), None, &cx.body).await
        }
        ("POST", path)
            if path.starts_with("/api/admin/pool/accounts/") && path.ends_with("/test") =>
        {
            match path
                .trim_start_matches("/api/admin/pool/accounts/")
                .trim_end_matches("/test")
                .parse::<i64>()
            {
                Ok(id) => gateway::diagnostics::manual(&app, None, Some(id), &cx.body).await,
                Err(_) => Err(Error::missing()),
            }
        }
        _ => {
            let (call, app2, u) = (cx.clone(), app.clone(), user.clone());
            let handle = move |c: &crate::storage::Connection| portal::handle(&app2, c, &call, &u);
            match (cx.method.as_str(), cx.path.as_str()) {
                ("POST", "/api/admin/pool/preview") if cx.body["ids_only"] == true => {
                    // Each body has its own filters. Keep the full selection and
                    // its JSON encoding on a bounded report worker, without sharing.
                    let report = app
                        .db
                        .report(move |c| handle(c).map(|ids| auth::no_store(Json(ids))))
                        .await;
                    return finish_admin_call(&app, &cx, audit_id, start, report).await;
                }
                ("GET", "/api/admin/channels") if cx.query("view") == "routing" => {
                    app.db.run(handle).await
                }
                (
                    "GET",
                    "/api/overview"
                    | "/api/usage"
                    | "/api/admin/usage"
                    | "/api/admin/stats"
                    | "/api/admin/channels"
                    | "/api/admin/pool"
                    | "/api/admin/pool/summary"
                    | "/api/admin/usage/metrics"
                    | "/api/usage/cache"
                    | "/api/usage/cache/trend"
                    | "/api/admin/usage/cache"
                    | "/api/admin/usage/cache/trend"
                    | "/api/admin/usage/cache/upstreams"
                    | "/api/leaderboard"
                    | "/api/site/ranking",
                ) => {
                    let mut query = cx.q.iter().collect::<Vec<_>>();
                    query.sort_unstable();
                    let key = json!([user["id"], cx.path, query, cx.models]).to_string();
                    let report = app.db.shared_report(key, handle).await?;
                    return Ok(auth::no_store((
                        [(header::CONTENT_TYPE, "application/json")],
                        report,
                    )));
                }
                (
                    "GET",
                    "/api/wallet"
                    | "/api/model-status"
                    | "/api/admin/ledger/records"
                    | "/api/admin/audit"
                    | "/api/ops/audit"
                    | "/api/admin/users"
                    | "/api/ops/commerce"
                    | "/api/ops/finance",
                ) => app.db.report(handle).await,
                ("GET", p)
                    if p.starts_with("/api/ops/funds/")
                        || p.starts_with("/api/admin/pool/accounts") =>
                {
                    app.db.report(handle).await
                }
                _ => app.db.run(handle).await,
            }
        }
    };
    let out = finish_admin_call(&app, &cx, audit_id, start, result).await?;
    auth::response(&app, &cx, out)
}

async fn finish_admin_call<T>(
    app: &App,
    cx: &Call,
    audit_id: Option<i64>,
    start: std::time::Instant,
    result: Result<T>,
) -> Result<T> {
    if let Some(id) = audit_id {
        let status = result
            .as_ref()
            .map(|_| 200)
            .unwrap_or_else(|e| e.0.as_u16());
        let path = cx.path.clone();
        let ms = start.elapsed().as_millis() as i64;
        if let Err(e) = app
            .db
            .run(move |c| audit::complete(c, id, &path, status, ms))
            .await
        {
            eprintln!("Cannot finalize audit {id}: {e}");
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forwarded_identity_requires_trusted_proxy_and_valid_last_hop() {
        let peer = "127.0.0.1".parse().unwrap();
        let mut h = HeaderMap::new();
        h.insert("x-real-ip", "192.0.2.1".parse().unwrap());
        assert_eq!(client_ip(peer, &h, true).to_string(), "192.0.2.1");
        h.insert(
            "x-forwarded-for",
            "192.0.2.5, ::ffff:192.0.2.2".parse().unwrap(),
        );
        assert_eq!(client_ip(peer, &h, false), peer);
        assert_eq!(client_ip(peer, &h, true).to_string(), "192.0.2.2");
        h.append("x-forwarded-for", "invalid".parse().unwrap());
        assert_eq!(client_ip(peer, &h, true), peer);
    }
}
