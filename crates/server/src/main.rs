mod auth;
mod config;
mod quota;
mod routes;

use config::ServerConfig;
use quota::cleanup_expired_files;
use routes::{build_router, AppState};
use shared_core::failure_budget::FailureBudget;
use shared_core::SharedSandbox;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::sync::RwLock;
use tokio::sync::{Mutex, Semaphore};
use tokio::time::{interval, Duration};
use tracing::{info, warn};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt().with_env_filter("info").init();

    let config = ServerConfig::from_env()?;
    std::fs::create_dir_all(&config.storage_dir)?;

    let sandbox = Arc::new(SharedSandbox::new(&config.storage_dir)?);
    let state_dir = std::env::var_os("ARCHIVE_STATE_DIR").map(std::path::PathBuf::from);
    let archive_auth = Arc::new(RwLock::new(auth::ArchiveAuthStore::open(
        sandbox.root(),
        state_dir,
    )?));
    let shared_config = Arc::new(RwLock::new(config.clone()));
    let state = AppState {
        config: shared_config.clone(),
        sandbox: sandbox.clone(),
        peers: Arc::new(RwLock::new(HashMap::new())),
        archive_auth,
        auth_failures: Arc::new(Mutex::new(FailureBudget::new(
            1024,
            8,
            128,
            Duration::from_secs(60),
        ))),
        auth_backoff_slots: Arc::new(Semaphore::new(16)),
        request_slots: Arc::new(Semaphore::new(32)),
        download_slots: Arc::new(Semaphore::new(16)),
        write_guard: Arc::new(Mutex::new(())),
    };

    let write_guard = state.write_guard.clone();
    // Background task: periodically clean up files with mtime > 3 days when enabled.
    tokio::spawn(async move {
        let mut ticker = interval(Duration::from_secs(3600));
        loop {
            ticker.tick().await;
            let cfg = shared_config.read().await.clone();
            if cfg.auto_cleanup_enabled {
                let Ok(_guard) = write_guard.try_lock() else {
                    continue;
                };
                match cleanup_expired_files(sandbox.root(), cfg.retention_days) {
                    Ok(count) if count > 0 => info!("auto-cleanup removed {count} expired files"),
                    Err(err) => warn!("auto-cleanup failed: {err}"),
                    _ => {}
                }
            }
        }
    });

    let app = build_router(state);
    let listener = tokio::net::TcpListener::bind(config.listen_addr).await?;
    info!("archive-server listening on {}", config.listen_addr);
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await?;
    Ok(())
}
