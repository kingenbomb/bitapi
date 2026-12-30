use crate::{App, Config, edition, router};
use std::net::SocketAddr;

pub async fn serve(distribution: edition::Edition) -> anyhow::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let command = args.next();
    if command.as_deref() == Some(std::ffi::OsStr::new("--init-meter-store")) {
        anyhow::ensure!(args.next().is_none(), "初始化计量仓不接受额外参数");
        return crate::meter_store::initialize();
    }
    if command.as_deref() == Some(std::ffi::OsStr::new("--meter-store")) {
        anyhow::ensure!(args.next().is_none(), "远程计量服务不接受额外参数");
        return crate::meter_store::serve().await;
    }
    edition::install(distribution)?;
    let postgres = match std::env::var("BITAPI_POSTGRES_URL") {
        Ok(url) => Some(url),
        Err(std::env::VarError::NotPresent) => None,
        Err(e) => return Err(e.into()),
    };
    if let Some(command) = command {
        if command == "--prepare-postgres-indexes" {
            anyhow::ensure!(args.next().is_none(), "准备索引不接受额外参数");
            anyhow::ensure!(
                std::env::var_os("BITAPI_DB_DRIVER").is_none_or(|v| v == "postgres"),
                "BITAPI_DB_DRIVER 必须为 postgres"
            );
            let url = postgres
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("需要 BITAPI_POSTGRES_URL"))?;
            return crate::storage::indexes::prepare(url).await;
        }
        let privacy = command == "--import-privacy-sqlite";
        anyhow::ensure!(privacy || command == "--import-sqlite", "未知参数");
        let source = args.next().map(std::path::PathBuf::from);
        anyhow::ensure!(args.next().is_none(), "仅接受一个 SQLite 文件路径");
        return crate::storage::import::run(
            &source.ok_or_else(|| anyhow::anyhow!("需要 SQLite 绝对路径"))?,
            postgres
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("需要 BITAPI_POSTGRES_URL"))?,
            privacy,
        );
    }
    let remote = crate::wallet::Remote::from_env()?;
    let config = Config::from_env()?;
    let meter_dir = std::env::var_os("BITAPI_METER_DIR").map(std::path::PathBuf::from);
    let rescue_dir = std::env::var_os("BITAPI_METER_RESCUE_DIR").map(std::path::PathBuf::from);
    let listener = tokio::net::TcpListener::bind(&config.bind).await?;
    let app = match (std::env::var_os("BITAPI_DB_DRIVER"), postgres.as_deref()) {
        (driver, Some(url)) if driver.as_deref().is_none_or(|d| d == "postgres") => {
            App::open_target(config, Some(url), meter_dir, rescue_dir, remote)?
        }
        (driver, None) if driver.as_deref().is_none_or(|d| d == "sqlite") => {
            App::open_target(config, None, meter_dir, rescue_dir, remote)?
        }
        _ => anyhow::bail!("BITAPI_DB_DRIVER 必须与 BITAPI_POSTGRES_URL 一致"),
    };
    app.release_interrupted().await?;
    if app.meters.remote_enabled() {
        tokio::spawn(
            app.meters
                .clone()
                .remote_worker(app.db.clone(), app.gateway_shutdown.subscribe()),
        );
    }
    // An unattended upgrade may not have run the online preparation command.
    // Missing query indexes affect speed, never correctness or HTTP readiness.
    if let Some(url) = postgres {
        tokio::spawn(async move {
            if let Err(e) = crate::storage::indexes::prepare(&url).await {
                eprintln!("PostgreSQL 查询索引未就绪，请重试 --prepare-postgres-indexes: {e:#}");
            }
        });
    }
    tokio::spawn(app.clone().audit_worker());
    tokio::spawn(app.resources.clone().collect(app.cfg.path.clone()));
    tokio::spawn(crate::disk::watch(app.clone()));
    tokio::spawn(app.clone().plugin_maintenance());
    tokio::spawn(app.clone().pricing_worker());
    tokio::spawn(crate::pricing::official::sync::worker(app.clone()));
    tokio::spawn(app.clone().account_worker());
    tokio::spawn(crate::balance_notice::worker(app.clone()));
    if app.stored_chat.enabled() {
        tokio::spawn(crate::gateway::stored_chat::worker(app.clone()));
    }
    // Recover disconnected primary writes independently of slow external
    // payment and account maintenance.
    let metering = app.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            if let Err(e) = metering.recover_meters().await {
                eprintln!("Meter recovery failed: {e}");
            }
        }
    });
    let jobs = app.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            if let Err(e) = jobs.maintain().await {
                eprintln!("Wallet maintenance failed: {e:?}");
            }
        }
    });
    println!("[bitapi] Rust listening on {}", listener.local_addr()?);
    serve_until(listener, app, shutdown()).await?;
    Ok(())
}

pub(crate) async fn serve_until(
    listener: tokio::net::TcpListener,
    app: App,
    stopping: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    let tasks = app.gateway_shutdown.clone();
    let gate = tasks.clone();
    axum::serve(
        listener,
        router(app.clone()).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        stopping.await;
        gate.send_replace(true);
    })
    .await?;
    // Axum no longer owns upgraded sockets or workers whose clients left.
    // Keep each request's existing upstream deadline and let it finish the
    // durable meter handoff. A second, shorter timer could lose that meter.
    tasks.closed().await;
    if let Err(e) = app.recover_meters().await {
        eprintln!("bit-api: meter recovery on shutdown failed: {e}");
    }
    Ok(())
}

async fn shutdown() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate()).expect("SIGTERM");
        tokio::select! { _=term.recv()=>(), _=tokio::signal::ctrl_c()=>() }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
}
