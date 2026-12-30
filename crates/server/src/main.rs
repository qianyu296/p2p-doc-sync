mod auth;
mod config;
mod quota;
mod routes;

use config::ServerConfig;
use quota::cleanup_expired_files;
use routes::{build_router, AppState};
use shared_core::SharedSandbox;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;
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
    };

    // Background task: periodically clean up files with mtime > 3 days when enabled.
    tokio::spawn(async move {
        let mut ticker = interval(Duration::from_secs(3600));
        loop {
            ticker.tick().await;
            let cfg = shared_config.read().await.clone();
            if cfg.auto_cleanup_enabled {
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
    axum::serve(listener, app).await?;
    Ok(())
}
