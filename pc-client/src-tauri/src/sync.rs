use crate::config::PcConfig;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde::Serialize;
use shared_core::{trusted_p2p::TrustedP2pNode, QuotaStatus, SharedSandbox};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use tokio::sync::{mpsc, RwLock};
use tracing::{info, warn};

const DEBOUNCE_WINDOW: Duration = Duration::from_millis(800);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(120);

#[derive(Debug)]
struct PendingUpload {
    due: Instant,
    failures: u32,
}

impl PendingUpload {
    fn new(now: Instant) -> Self {
        Self {
            due: now + DEBOUNCE_WINDOW,
            failures: 0,
        }
    }

    fn retry(&mut self, now: Instant, minimum_delay: Duration) -> Duration {
        self.failures = self.failures.saturating_add(1);
        let exponential = Duration::from_secs(5 * (1_u64 << (self.failures - 1).min(5)));
        let delay = exponential.max(minimum_delay).min(MAX_RETRY_DELAY);
        self.due = now + delay;
        delay
    }
}

struct UploadFailure {
    state: &'static str,
    message: String,
    minimum_delay: Duration,
}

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
        node: Option<Arc<TrustedP2pNode>>,
    ) -> Arc<Self> {
        let (tx, mut rx) = mpsc::unbounded_channel::<PathBuf>();
        let paused = Arc::new(RwLock::new(false));
        let paused_worker = paused.clone();
        let config_worker = config.clone();
        let sandbox_worker = sandbox.clone();
        let app_worker = app.clone();

        // Background debounced streaming upload worker
        tauri::async_runtime::spawn(async move {
            let client = match crate::config::archive_client() {
                Ok(client) => client,
                Err(_) => {
                    warn!("archive client initialization failed");
                    return;
                }
            };
            let mut pending: HashMap<PathBuf, PendingUpload> = HashMap::new();
            let mut flush_tick = tokio::time::interval(Duration::from_millis(250));

            loop {
                tokio::select! {
                    maybe_path = rx.recv() => {
                        match maybe_path {
                            Some(path) => {
                                if !should_ignore_file(&path) {
                                    pending.insert(path, PendingUpload::new(Instant::now()));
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
                            .filter(|(_, item)| item.due <= now)
                            .map(|(p, _)| p.clone())
                            .collect();

                        for abs_path in ready {
                            // Honor a pause requested while the previous file was uploading.
                            if *paused_worker.read().await {
                                break;
                            }
                            let Some(item) = pending.remove(&abs_path) else {
                                continue;
                            };
                            let (opened, rel_path) = {
                                let guard = sandbox_worker.read().await;
                                let Some(sb) = guard.as_ref() else { continue };
                                let Some(relative) = relative_watch_path(sb.root(), &abs_path) else { continue };
                                match sb.open_read(&relative) {
                                    Ok(file) => (file, relative),
                                    Err(shared_core::SandboxError::PathEscape(_) | shared_core::SandboxError::InvalidRoot(_)) => continue,
                                    Err(shared_core::SandboxError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => continue,
                                    Err(e) => {
                                        let failure = UploadFailure {
                                            state: "error",
                                            message: format!("暂时无法读取 {}: {e}", abs_path.display()),
                                            minimum_delay: Duration::ZERO,
                                        };
                                        queue_retry(&app_worker, &mut pending, abs_path, item, failure);
                                        continue;
                                    }
                                }
                            };
                            let cfg = config_worker.read().await.clone();
                            if let Err(failure) =
                                upload_single_file(&app_worker, &client, &cfg, opened, &rel_path).await
                            {
                                queue_retry(&app_worker, &mut pending, abs_path, item, failure);
                            }
                        }
                    }
                }
            }
        });

        // Background heartbeat loop so the server knows PC is online for WAN P2P
        let config_hb = config;
        tauri::async_runtime::spawn(async move {
            let Some(node) = node else { return };
            let client = match crate::config::archive_client() {
                Ok(client) => client,
                Err(_) => {
                    warn!("archive heartbeat client initialization failed");
                    return;
                }
            };
            let mut ticker = tokio::time::interval(Duration::from_secs(20));
            loop {
                ticker.tick().await;
                let cfg = config_hb.read().await.clone();
                if crate::config::validate_archive_settings(&cfg.server_url, &cfg.auth_token)
                    .is_err()
                {
                    continue;
                }
                let url = format!(
                    "{}/api/peers/heartbeat",
                    cfg.server_url.trim_end_matches('/')
                );
                let body = serde_json::json!({
                    "device_id": cfg.device_id,
                    "iroh_node_id": node.node_id().to_string(),
                    "reachability": node.reachability(),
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
        if let Ok(sb) = SharedSandbox::new(root) {
            if let Ok(files) = sb.walk_files(10_000) {
                for path in files {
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

/// Keep the original component names, not the canonicalized target of a link.
/// On Windows notify can report a non-verbatim spelling of the verbatim root.
fn relative_watch_path(root: &Path, path: &Path) -> Option<String> {
    if let Ok(relative) = path.strip_prefix(root) {
        return Some(relative.to_str()?.replace('\\', "/"));
    }
    #[cfg(windows)]
    {
        let root = root.to_str()?;
        let plain = root.strip_prefix(r"\\?\")?;
        let normalized = if let Some(unc) = plain.strip_prefix(r"UNC\") {
            format!(r"\\{unc}")
        } else {
            plain.to_owned()
        };
        return Some(
            path.strip_prefix(&normalized)
                .ok()?
                .to_str()?
                .replace('\\', "/"),
        );
    }
    #[cfg(not(windows))]
    None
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

fn queue_retry(
    app: &AppHandle,
    pending: &mut HashMap<PathBuf, PendingUpload>,
    path: PathBuf,
    mut item: PendingUpload,
    failure: UploadFailure,
) {
    let delay = item.retry(Instant::now(), failure.minimum_delay);
    let attempt = item.failures;
    pending.insert(path, item);
    let message = format!(
        "{}；已保留到待同步队列（{} 个文件），{} 秒后重试（第 {} 次失败）",
        failure.message,
        pending.len(),
        delay.as_secs(),
        attempt
    );
    warn!("{message}");
    let _ = app.emit(
        "sync-status",
        SyncStatusEvent {
            state: failure.state.to_string(),
            message,
            quota: None,
        },
    );
}

async fn upload_single_file(
    app: &AppHandle,
    client: &reqwest::Client,
    cfg: &PcConfig,
    opened: std::fs::File,
    rel_path: &str,
) -> Result<(), UploadFailure> {
    crate::config::validate_archive_settings(&cfg.server_url, &cfg.auth_token).map_err(
        |message| UploadFailure {
            state: "error",
            message,
            minimum_delay: MAX_RETRY_DELAY,
        },
    )?;
    let mut file = tokio::fs::File::from_std(opened);
    let (content_len, digest) = shared_core::integrity::hash_open_file_and_rewind(&mut file)
        .await
        .map_err(|_| UploadFailure {
            state: "error",
            message: format!("源文件正在变化，稍后重新计算完整性 ({rel_path})"),
            minimum_delay: Duration::from_secs(5),
        })?;

    let url = format!("{}/api/files/upload", cfg.server_url.trim_end_matches('/'));
    let req = client
        .post(&url)
        .bearer_auth(&cfg.auth_token)
        .query(&[("path", rel_path)])
        .header("Content-Length", content_len)
        .header("X-P2P-SHA256", digest)
        .body(reqwest::Body::from(file));

    match req.send().await {
        Ok(r) if r.status().is_success() => {
            // A successful upload must not be repeated merely because quota
            // metadata could not be decoded.
            let quota = r.json::<QuotaStatus>().await.ok();
            let (state, message) = match quota.as_ref() {
                Some(q) if q.is_full => ("full", format!("已同步 {rel_path}，服务器空间已满")),
                Some(q) if q.warning_reached => (
                    "warning",
                    format!("已同步 {rel_path}（警告：服务器空间使用率已超 90%）"),
                ),
                _ => ("synced", format!("已静默同步: {rel_path}")),
            };
            info!("{message}");
            let _ = app.emit(
                "sync-status",
                SyncStatusEvent {
                    state: state.to_string(),
                    message,
                    quota,
                },
            );
            Ok(())
        }
        Ok(r) if r.status().as_u16() == 507 => Err(UploadFailure {
            state: "full",
            message: format!("上传被拒 ({rel_path})：服务器空间已满，请先清理旧文件"),
            minimum_delay: MAX_RETRY_DELAY,
        }),
        Ok(r) => {
            let status = r.status();
            // Rejected requests may need configuration changes; avoid a tight
            // retry loop while still retaining the file for eventual recovery.
            let slow_retry =
                status.is_client_error() && status.as_u16() != 408 && status.as_u16() != 429;
            Err(UploadFailure {
                state: "error",
                message: format!("同步失败 ({rel_path}): HTTP {status}"),
                minimum_delay: if slow_retry {
                    Duration::from_secs(60)
                } else {
                    Duration::ZERO
                },
            })
        }
        Err(err) => Err(UploadFailure {
            state: "offline",
            message: format!("连接服务器失败 ({rel_path}): {err}"),
            minimum_delay: Duration::ZERO,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_backoff_increases_and_is_bounded() {
        let now = Instant::now();
        let mut item = PendingUpload::new(now);
        assert_eq!(item.due, now + DEBOUNCE_WINDOW);
        for seconds in [5, 10, 20, 40, 80, 120, 120, 120] {
            let delay = item.retry(now, Duration::ZERO);
            assert_eq!(delay, Duration::from_secs(seconds));
            assert_eq!(item.due, now + delay);
        }
    }

    #[test]
    fn quota_full_uses_slow_retry_and_new_edit_resets_backoff() {
        let now = Instant::now();
        let mut item = PendingUpload::new(now);
        assert_eq!(item.retry(now, MAX_RETRY_DELAY), MAX_RETRY_DELAY);
        assert_eq!(item.failures, 1);

        let edited = now + Duration::from_secs(1);
        let mut pending = HashMap::new();
        let path = PathBuf::from("document.txt");
        pending.insert(path.clone(), item);
        pending.insert(path.clone(), PendingUpload::new(edited));
        let fresh = pending.get(&path).unwrap();
        assert_eq!(fresh.failures, 0);
        assert_eq!(fresh.due, edited + DEBOUNCE_WINDOW);
    }
}
