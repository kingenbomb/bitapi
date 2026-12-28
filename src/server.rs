use crate::{App, Config, edition, router};
use std::net::SocketAddr;

pub async fn serve(distribution: edition::Edition) -> anyhow::Result<()> {
    edition::install(distribution)?;
    let postgres = match std::env::var("BITAPI_POSTGRES_URL") {
        Ok(url) => Some(url),
        Err(std::env::VarError::NotPresent) => None,
        Err(e) => return Err(e.into()),
    };
    let mut args = std::env::args_os().skip(1);
    if let Some(command) = args.next() {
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
    let config = Config::from_env()?;
    let listener = tokio::net::TcpListener::bind(&config.bind).await?;
    let app = match (std::env::var_os("BITAPI_DB_DRIVER"), postgres.as_deref()) {
        (driver, Some(url)) if driver.as_deref().is_none_or(|d| d == "postgres") => {
            App::open_postgres(config, url)?
        }
        (driver, None) if driver.as_deref().is_none_or(|d| d == "sqlite") => App::open(config)?,
        _ => anyhow::bail!("BITAPI_DB_DRIVER 必须与 BITAPI_POSTGRES_URL 一致"),
    };
    app.release_interrupted().await?;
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
    axum::serve(
        listener,
        router(app).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown())
    .await?;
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
