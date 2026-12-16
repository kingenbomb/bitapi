use crate::{App, Config, edition, router};
use std::net::SocketAddr;

pub async fn serve(distribution: edition::Edition) -> anyhow::Result<()> {
    edition::install(distribution)?;
    let config = Config::from_env()?;
    let listener = tokio::net::TcpListener::bind(&config.bind).await?;
    let app = App::open(config)?;
    app.release_interrupted().await?;
    tokio::spawn(app.clone().audit_worker());
    tokio::spawn(app.clone().plugin_maintenance());
    tokio::spawn(app.clone().pricing_worker());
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
