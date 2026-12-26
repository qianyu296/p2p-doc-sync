use crate::config::PcConfig;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde::Serialize;
use shared_core::{QuotaStatus, SharedSandbox};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use tokio::sync::{mpsc, RwLock};
use tracing::{info, warn};

const DEBOUNCE_WINDOW: Duration = Duration::from_millis(800);

#[derive(Debug, Clone, Serialize)]
pub struct SyncStatusEvent {
    pub state: String,
    pub message: String,
    pub quota: Option<QuotaStatus>,
}

pub struct SyncManager {
    watcher: RwLock<Option<RecommendedWatcher>>,
    paused: Arc<RwLock<bool>>,
    tx: mpsc::UnboundedSender<PathBuf>,
}

impl SyncManager {
    pub fn start(
        app: AppHandle,
        config: Arc<RwLock<PcConfig>>,
        sandbox: Arc<RwLock<Option<SharedSandbox>>>,
        iroh_node_id: String,
    ) -> Arc<Self> {
        let (tx, mut rx) = mpsc::unbounded_channel::<PathBuf>();
        let paused = Arc::new(RwLock::new(false));
        let paused_worker = paused.clone();
        let config_worker = config.clone();
        let sandbox_worker = sandbox.clone();
        let app_worker = app.clone();

        // Background debounced streaming upload worker
        tauri::async_runtime::spawn(async move {
            let client = reqwest::Client::new();
            let mut pending: HashMap<PathBuf, Instant> = HashMap::new();
            let mut flush_tick = tokio::time::interval(Duration::from_millis(250));

            loop {
                tokio::select! {
                    maybe_path = rx.recv() => {
                        match maybe_path {
                            Some(path) => {
                                if !should_ignore_file(&path) {
                                    pending.insert(path, Instant::now() + DEBOUNCE_WINDOW);
                                }
                            }
                            None => break,
                        }
                    }
                    _ = flush_tick.tick() => {
                        if pending.is_empty() || *paused_worker.read().await {
                            continue;
                        }
                        let now = Instant::now();
                        let ready: Vec<PathBuf> = pending
                            .iter()
                            .filter(|(_, due)| **due <= now)
                            .map(|(p, _)| p.clone())
                            .collect();

                        for abs_path in ready {
                            pending.remove(&abs_path);
                            let rel_path = {
                                let guard = sandbox_worker.read().await;
                                let Some(sb) = guard.as_ref() else {
                                    continue;
                                };
                                let Ok(canon) = std::fs::canonicalize(&abs_path) else {
                                    continue;
                                };
                                if !canon.starts_with(sb.root()) || !canon.is_file() {
                                    continue;
                                };
                                let Ok(rel) = canon.strip_prefix(sb.root()) else {
                                    continue;
                                };
                                rel.to_string_lossy().replace('\\', "/")
                            };
                            let cfg = config_worker.read().await.clone();
                            upload_single_file(&app_worker, &client, &cfg, &abs_path, &rel_path).await;
                        }
                    }
                }
            }
        });

        // Background heartbeat loop so the server knows PC is online for WAN P2P
        let config_hb = config;
        tauri::async_runtime::spawn(async move {
            let client = reqwest::Client::new();
            let mut ticker = tokio::time::interval(Duration::from_secs(20));
            loop {
                ticker.tick().await;
                let cfg = config_hb.read().await.clone();
                let url = format!("{}/api/peers/heartbeat", cfg.server_url.trim_end_matches('/'));
                let body = serde_json::json!({
                    "device_id": cfg.device_id,
                    "iroh_node_id": iroh_node_id,
                });
                let _ = client
                    .post(&url)
                    .bearer_auth(&cfg.auth_token)
                    .json(&body)
                    .send()
                    .await;
            }
        });

        Arc::new(Self {
            watcher: RwLock::new(None),
            paused,
            tx,
        })
    }

    pub async fn watch_directory(&self, root: &Path) -> anyhow::Result<()> {
        let tx = self.tx.clone();
        let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            if let Ok(event) = res {
                if matches!(event.kind, EventKind::Create(_) | EventKind::Modify(_)) {
                    for path in event.paths {
                        let _ = tx.send(path);
                    }
                }
            }
        })?;
        watcher.watch(root, RecursiveMode::Recursive)?;
        *self.watcher.write().await = Some(watcher);
        self.enqueue_existing_files(root);
        Ok(())
    }

    pub fn enqueue_existing_files(&self, root: &Path) {
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.is_file() {
                    let _ = self.tx.send(path);
                }
            }
        }
    }

    pub async fn toggle_pause(&self) -> bool {
        let mut p = self.paused.write().await;
        *p = !*p;
        *p
    }
}

fn should_ignore_file(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return true;
    };
    // Ignore Office lock/temp files, hidden dotfiles, and in-progress upload files.
    name.starts_with("~$")
        || name.ends_with(".tmp")
        || name.ends_with(".uploading")
        || name.starts_with('.')
}

async fn upload_single_file(
    app: &AppHandle,
    client: &reqwest::Client,
    cfg: &PcConfig,
    abs_path: &Path,
    rel_path: &str,
) {
    let Ok(file) = tokio::fs::File::open(abs_path).await else {
        return;
    };
    let content_len = file.metadata().await.ok().map(|m| m.len());

    let url = format!("{}/api/files/upload", cfg.server_url.trim_end_matches('/'));
    let mut req = client
        .post(&url)
        .bearer_auth(&cfg.auth_token)
        .query(&[("path", rel_path)])
        .body(reqwest::Body::from(file));
    if let Some(len) = content_len {
        req = req.header("Content-Length", len);
    }

    let resp = req.send().await;

    match resp {
        Ok(r) if r.status().is_success() => {
            if let Ok(quota) = r.json::<QuotaStatus>().await {
                let (state, message) = if quota.is_full {
                    ("full", "服务器 10GB 空间已满，请先清理部分文件".to_string())
                } else if quota.warning_reached {
                    (
                        "warning",
                        format!("已同步 {rel_path}（警告：服务器空间使用率已超 90%）"),
                    )
                } else {
                    ("synced", format!("已静默同步: {rel_path}"))
                };
                info!("{message}");
                let _ = app.emit(
                    "sync-status",
                    SyncStatusEvent {
                        state: state.to_string(),
                        message,
                        quota: Some(quota),
                    },
                );
            }
        }
        Ok(r) if r.status().as_u16() == 507 => {
            let msg = format!("上传被拒 ({rel_path})：服务器 10GB 空间已满，请先删除旧文件");
            warn!("{msg}");
            let _ = app.emit(
                "sync-status",
                SyncStatusEvent {
                    state: "full".to_string(),
                    message: msg,
                    quota: None,
                },
            );
        }
        Ok(r) => {
            let msg = format!("同步失败 ({rel_path}): HTTP {}", r.status());
            warn!("{msg}");
            let _ = app.emit(
                "sync-status",
                SyncStatusEvent {
                    state: "error".to_string(),
                    message: msg,
                    quota: None,
                },
            );
        }
        Err(err) => {
            let msg = format!("连接服务器失败 ({rel_path}): {err}");
            warn!("{msg}");
            let _ = app.emit(
                "sync-status",
                SyncStatusEvent {
                    state: "offline".to_string(),
                    message: msg,
                    quota: None,
                },
            );
        }
    }
}
