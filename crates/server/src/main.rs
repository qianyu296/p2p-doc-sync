mod auth;
mod config;
mod history;
mod history_routes;
mod quota;
mod routes;
mod upload_resume;
mod writes;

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

    let mut config = ServerConfig::from_env()?;
    std::fs::create_dir_all(&config.storage_dir)?;

    let sandbox = Arc::new(SharedSandbox::new(&config.storage_dir)?);
    let state_dir = std::env::var_os("ARCHIVE_STATE_DIR").map(std::path::PathBuf::from);
    let _instance_lock = sandbox.acquire_archive_instance()?;
    let auth_store = auth::ArchiveAuthStore::open(sandbox.root(), state_dir)?;
    let cleanup_config_path = auth_store.state_directory().join("cleanup-policy.json");
    let resume_store = Arc::new(upload_resume::ResumeStore::open(
        auth_store.state_directory().join("upload-resume"),
        config.quota_bytes,
    )?);
    let admin_scope = upload_resume::admin_owner(&config.auth_token);
    // The exclusive archive instance lock is held and no requests are running.
    // Reclaim stale grants after a crash between revocation and stage cleanup.
    let owners = upload_resume::authorized_owners(&auth_store, &admin_scope);
    resume_store.prune(|_| Some(()), owners.as_ref())?;
    let history_limit = match std::env::var("ARCHIVE_HISTORY_BYTES") {
        Ok(v) => v.parse::<u64>()?,
        Err(std::env::VarError::NotPresent) => config.quota_bytes,
        Err(e) => return Err(e.into()),
    };
    let history_store = Arc::new(history::HistoryStore::open(
        auth_store.state_directory().join("archive-history"),
        sandbox.root(),
        history_limit,
    )?);
    if let Some(policy) = config::load_cleanup_settings(&cleanup_config_path)? {
        config.auto_cleanup_enabled = policy.auto_cleanup_enabled;
        config.retention_days = policy.retention_days;
    }
    let recovered = sandbox.reap_archive_stages(&_instance_lock)?;
    if recovered > 0 {
        info!("recovered {recovered} abandoned archive stages");
    }
    let archive_auth = Arc::new(RwLock::new(auth_store));
    let shared_config = Arc::new(RwLock::new(config.clone()));
    let state = AppState {
        config: shared_config.clone(),
        cleanup_config_path,
        resume_store,
        history_store,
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
        writes: Arc::new(writes::ArchiveWrites::default()),
        upload_slots: Arc::new(Semaphore::new(8)),
    };

    let writes = state.writes.clone();
    let resume_store = state.resume_store.clone();
    let history_store = state.history_store.clone();
    let auth_store = state.archive_auth.clone();
    // Background task: periodically clean up files with mtime > 3 days when enabled.
    tokio::spawn(async move {
        let mut ticker = interval(Duration::from_secs(3600));
        loop {
            ticker.tick().await;
            let manager = writes.clone();
            let store = resume_store.clone();
            let auth = auth_store.clone().read_owned().await;
            let owners = upload_resume::authorized_owners(&auth, &admin_scope);
            match tokio::task::spawn_blocking(move || {
                // Hold the registry snapshot through the bounded sweep: a
                // newly issued device cannot appear after the snapshot.
                let _auth = auth;
                store.prune(|path| manager.acquire(path).ok(), owners.as_ref())
            })
            .await
            {
                Ok(Ok(())) => {}
                Ok(Err(error)) => warn!("upload resume cleanup failed: {error}"),
                Err(error) => warn!("upload resume cleanup task failed: {error}"),
            }
            let cfg = shared_config.read().await;
            if cfg.auto_cleanup_enabled {
                let sb = sandbox.clone();
                let retention = cfg.retention_days;
                let manager = writes.clone();
                let history = history_store.clone();
                match tokio::task::spawn_blocking(move || {
                    cleanup_expired_files(&sb, &history, retention, &manager)
                })
                .await
                {
                    Ok(Ok(count)) if count > 0 => {
                        info!("auto-cleanup removed {count} expired files")
                    }
                    Ok(Err(err)) => warn!("auto-cleanup failed: {err}"),
                    Err(err) => warn!("auto-cleanup task failed: {err}"),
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
