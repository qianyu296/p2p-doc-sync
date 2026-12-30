use crate::config::PcConfig;
use crate::sync_admission::{self, Admission, WorkerBusy};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde::{Deserialize, Serialize};
use shared_core::sync_journal::{
    unix_ms, ConflictInfo, FileStamp, JournalScope, QueueSummary, SyncJournal,
};
use shared_core::{trusted_p2p::TrustedP2pNode, QuotaStatus, SharedSandbox};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use tokio::sync::{mpsc, oneshot, Mutex, RwLock};
use tracing::{info, warn};

const MAX_RETRY_DELAY: Duration = Duration::from_secs(120);
const SCAN_INTERVAL: Duration = Duration::from_secs(60);
const MAX_BUFFERED_EVENTS: usize = 2048;

#[derive(Debug, Clone, Serialize, Default)]
pub struct SyncQueueStatus {
    pub pending: usize,
    pub retrying: usize,
    pub completed: usize,
    pub conflicts: usize,
    pub deferred: usize,
    pub conflict_paths: Vec<String>,
    pub conflict_actions: Vec<ConflictInfo>,
    pub paused: bool,
    pub available: bool,
    /// True during actual scan/hash/upload/conflict activity.
    pub worker_busy: bool,
    pub message: String,
}
impl SyncQueueStatus {
    fn from_summary(
        summary: QueueSummary,
        paused: bool,
        available: bool,
        message: impl Into<String>,
    ) -> Self {
        Self {
            pending: summary.pending,
            retrying: summary.retrying,
            completed: summary.completed,
            conflicts: summary.conflicts,
            deferred: summary.deferred,
            conflict_paths: Vec::new(),
            conflict_actions: Vec::new(),
            paused,
            available,
            worker_busy: false,
            message: message.into(),
        }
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

#[derive(Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
enum RemotePreview {
    Absent,
    Present { version: String, sha256: String, size_bytes: u64 },
}
impl RemotePreview {
    fn expects_absence(&self) -> bool {
        matches!(self, Self::Absent)
    }
    fn valid(&self) -> bool {
        match self {
            Self::Absent => true,
            Self::Present { version, sha256, .. } =>
                shared_core::integrity::is_valid_sha256(version) &&
                shared_core::integrity::is_valid_sha256(sha256),
        }
    }
    fn baseline(&self) -> Option<&str> {
        match self { Self::Absent => None, Self::Present { sha256, .. } => Some(sha256) }
    }
    fn version(&self) -> Option<&str> {
        match self { Self::Absent => None, Self::Present { version, .. } => Some(version) }
    }
    fn size(&self) -> Option<u64> {
        match self { Self::Absent => None, Self::Present { size_bytes, .. } => Some(*size_bytes) }
    }
}
#[derive(Serialize)]
pub struct OverwritePreviewView {
    nonce: String,
    local_size_bytes: u64,
    remote_size_bytes: Option<u64>,
}
struct OverwriteIntent {
    nonce: String,
    path: String,
    action_id: String,
    root: String,
    url: String,
    token: String,
    remote: RemotePreview,
    local_sha256: String,
    created: Instant,
}
impl OverwriteIntent {
    fn matches(&self, cfg: &PcConfig) -> bool {
        self.created.elapsed() <= Duration::from_secs(120) &&
        cfg.shared_dir.as_deref() == Some(self.root.as_str()) &&
        cfg.server_url == self.url && cfg.auth_token == self.token
    }
}

struct DeferAction {
    path: String,
    action_id: String,
    copy: bool,
    overwrite: Option<OverwriteIntent>,
    created: Instant,
    admission: Arc<Admission>,
    started: oneshot::Sender<()>,
    reply: oneshot::Sender<Result<Option<String>, String>>,
}

pub struct SyncManager {
    watcher: RwLock<Option<RecommendedWatcher>>,
    config: Arc<RwLock<PcConfig>>,
    tx: mpsc::Sender<PathBuf>,
    defer_tx: mpsc::Sender<DeferAction>,
    scan_requested: Arc<AtomicBool>,
    force_scan: Arc<AtomicBool>,
    retry_requested: Arc<AtomicBool>,
    status: Arc<RwLock<SyncQueueStatus>>,
    worker_busy: Arc<AtomicBool>,
    overwrite_intent: Mutex<Option<OverwriteIntent>>,
}

impl SyncManager {
    pub fn start(
        app: AppHandle,
        config: Arc<RwLock<PcConfig>>,
        sandbox: Arc<RwLock<Option<SharedSandbox>>>,
        lifecycle: Arc<crate::tray_policy::LifecycleGate>,
        node: Option<Arc<TrustedP2pNode>>,
    ) -> Arc<Self> {
        // A burst of watcher events cannot grow unlimited memory. If the
        // channel fills, periodic reconciliation recovers missed changes.
        let (tx, rx) = mpsc::channel::<PathBuf>(1024);
        let (defer_tx, defer_rx) = mpsc::channel::<DeferAction>(8);
        let scan_requested = Arc::new(AtomicBool::new(true));
        let force_scan = Arc::new(AtomicBool::new(false));
        let retry_requested = Arc::new(AtomicBool::new(false));
        let status = Arc::new(RwLock::new(SyncQueueStatus::default()));
        let worker_busy = Arc::new(AtomicBool::new(false));
        tauri::async_runtime::spawn(run_sync_worker(
            app.clone(),
            config.clone(),
            sandbox,
            lifecycle,
            rx,
            defer_rx,
            scan_requested.clone(),
            force_scan.clone(),
            retry_requested.clone(),
            status.clone(),
            worker_busy.clone(),
        ));

        // Background heartbeat loop so the server knows PC is online for WAN P2P
        let config_hb = config.clone();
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
                    .timeout(Duration::from_secs(8))
                    .bearer_auth(&cfg.auth_token)
                    .json(&body)
                    .send()
                    .await;
            }
        });

        Arc::new(Self {
            watcher: RwLock::new(None),
            config,
            tx,
            defer_tx,
            scan_requested,
            force_scan,
            retry_requested,
            status,
            worker_busy,
            overwrite_intent: Mutex::new(None),
        })
    }

    pub async fn watch_directory(&self, root: &Path) -> anyhow::Result<()> {
        let tx = self.tx.clone();
        let rescan = self.scan_requested.clone();
        let mut watcher =
            notify::recommended_watcher(move |res: notify::Result<Event>| match res {
                Ok(event) if matches!(event.kind, EventKind::Create(_) | EventKind::Modify(_)) => {
                    for path in event.paths {
                        if tx.try_send(path).is_err() {
                            rescan.store(true, Ordering::Release);
                        }
                    }
                }
                _ => rescan.store(true, Ordering::Release),
            })?;
        watcher.watch(root, RecursiveMode::Recursive)?;
        *self.watcher.write().await = Some(watcher);
        self.scan_requested.store(true, Ordering::Release);
        Ok(())
    }

    /// Explicit user "sync now": full reconciliation including unchanged
    /// files. Startup/background scans instead preserve completed fingerprints.
    pub fn enqueue_existing_files(&self, _root: &Path) {
        self.force_scan.store(true, Ordering::Release);
        self.scan_requested.store(true, Ordering::Release);
    }
    pub fn retry_pending(&self) {
        self.retry_requested.store(true, Ordering::Release);
    }
    async fn conflict_choice(
        &self,
        path: String,
        action_id: String,
        copy: bool,
        overwrite: Option<OverwriteIntent>,
    ) -> Result<Option<String>, String> {
        if path.len() > 4096 || !shared_core::integrity::is_valid_sha256(&action_id) {
            return Err("无效冲突任务".into());
        }
        if self.worker_busy.load(Ordering::Acquire) {
            return Err(sync_admission::BUSY_MESSAGE.into());
        }
        if !self.status.read().await.available {
            return Err("同步任务暂不可用，请刷新".into());
        }
        let admission = Arc::new(Admission::default());
        let (reply, rx) = oneshot::channel();
        let (started, started_rx) = oneshot::channel();
        self.defer_tx
            .try_send(DeferAction {
                path,
                action_id,
                copy,
                overwrite,
                created: Instant::now(),
                admission: admission.clone(),
                started,
                reply,
            })
            .map_err(|_| sync_admission::BUSY_MESSAGE.to_string())?;
        sync_admission::wait_for_result(
            &admission, started_rx, rx, Duration::from_secs(3),
        ).await
    }
    pub async fn keep_remote(&self, path: String, action_id: String) -> Result<(), String> {
        self.conflict_choice(path, action_id, false, None)
            .await
            .map(|_| ())
    }
    pub async fn copy_conflict(&self, path: String, action_id: String) -> Result<String, String> {
        self.conflict_choice(path, action_id, true, None)
            .await?
            .ok_or_else(|| "未确认副本保存，请刷新状态".to_string())
    }

    async fn still_conflict(&self, path: &str, action_id: &str) -> bool {
        let state = self.status.read().await;
        state.available && state.conflict_actions.iter().any(|item|
            item.relative_path == path && item.action_id == action_id)
    }

    pub async fn preview_overwrite(
        &self, sb: SharedSandbox, path: String, action_id: String,
    ) -> Result<OverwritePreviewView, String> {
        *self.overwrite_intent.lock().await = None;
        if self.worker_busy.load(Ordering::Acquire) {
            return Err(sync_admission::BUSY_MESSAGE.into());
        }
        if !self.still_conflict(&path, &action_id).await {
            return Err("冲突任务已变化，请刷新".into());
        }
        let cfg = self.config.read().await.clone();
        crate::config::validate_archive_settings(&cfg.server_url, &cfg.auth_token)?;
        let root = sb.root().to_str().ok_or_else(|| "共享范围不可用".to_string())?.to_owned();
        if cfg.shared_dir.as_deref() != Some(root.as_str()) {
            return Err("共享范围已变化，请刷新".into());
        }
        let source = sb.open_read(&path).map_err(|_| "源文件不可访问".to_string())?;
        let mut opened = tokio::fs::File::from_std(source);
        let (local_size, local_sha256) = shared_core::integrity::hash_open_file_and_rewind(&mut opened)
            .await.map_err(|_| "本地文件无法校验".to_string())?;
        let mut response = crate::config::archive_upload_client()
            .map_err(|_| "归档连接暂不可用".to_string())?
            .post(format!("{}/api/admin/conflict-preview", cfg.server_url.trim_end_matches('/')))
            .bearer_auth(&cfg.auth_token)
            .json(&serde_json::json!({"path":path}))
            .send().await.map_err(|_| "无法查询远端版本".to_string())?;
        if !response.status().is_success() {
            return Err(match response.status().as_u16() {
                401 | 403 => "仅管理员可明确覆盖远端",
                404 => "服务器不支持明确覆盖预览",
                409 => "远端文件正在变化，请重试预览",
                507 => "远端文件超过预览容量",
                _ => "远端版本暂不可用，请稍后重试",
            }.into());
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| "远端预览读取失败".to_string())? {
            if bytes.len().saturating_add(chunk.len()) > 65536 {
                return Err("远端预览响应过大".into());
            }
            bytes.extend_from_slice(&chunk);
        }
        let remote: RemotePreview = serde_json::from_slice(&bytes)
            .map_err(|_| "远端预览格式不符合预期".to_string())?;
        if !remote.valid() || !self.still_conflict(&path, &action_id).await {
            return Err("冲突任务已变化，请重新预览".into());
        }
        let remote_size_bytes = remote.size();
        let nonce = shared_core::integrity::sha256_hex(&rand::random::<[u8; 32]>());
        let intent = OverwriteIntent {
            nonce: nonce.clone(), path, action_id, root, url: cfg.server_url,
            token: cfg.auth_token, remote, local_sha256, created: Instant::now(),
        };
        let current = self.config.read().await;
        if !intent.matches(&current) {
            return Err("服务器或共享路径已变化，请重新预览".into());
        }
        *self.overwrite_intent.lock().await = Some(intent);
        Ok(OverwritePreviewView { nonce, local_size_bytes: local_size, remote_size_bytes })
    }

    pub async fn confirm_overwrite(&self, nonce: String) -> Result<(), String> {
        let cfg = self.config.read().await.clone();
        let intent = self.overwrite_intent.lock().await.take()
            .ok_or_else(|| "覆盖预览已失效，请重新预览".to_string())?;
        if intent.nonce != nonce || !intent.matches(&cfg) {
            return Err("覆盖预览已失效，请重新预览".into());
        }
        self.conflict_choice(intent.path.clone(), intent.action_id.clone(), false, Some(intent))
            .await.map(|_| ())
    }

    pub async fn cancel_overwrite(&self) {
        *self.overwrite_intent.lock().await = None;
    }

    pub async fn queue_status(&self) -> SyncQueueStatus {
        let mut view = self.status.read().await.clone();
        view.worker_busy = self.worker_busy.load(Ordering::Acquire);
        view
    }

    pub(crate) async fn tray_queue(&self) -> crate::tray_policy::Queue {
        let status = self.status.read().await;
        crate::tray_policy::Queue {
            available: status.available,
            busy: self.worker_busy.load(Ordering::Acquire),
            pending: status.pending,
            retrying: status.retrying,
            conflicts: status.conflicts,
        }
    }

    pub async fn toggle_pause(&self) -> Result<bool, String> {
        let mut cfg = self.config.write().await;
        let mut next = cfg.clone();
        next.sync_paused = !cfg.sync_paused;
        crate::config::save_config(&next).map_err(|_| "暂停状态保存失败".to_string())?;
        let paused = next.sync_paused;
        *cfg = next;
        self.status.write().await.paused = paused;
        Ok(paused)
    }
}

async fn set_queue_status(
    status: &RwLock<SyncQueueStatus>,
    journal: Option<&SyncJournal>,
    paused: bool,
    available: bool,
    message: impl Into<String>,
) {
    let mut view = SyncQueueStatus::from_summary(
        journal.map(SyncJournal::summary).unwrap_or_default(),
        paused,
        available,
        message,
    );
    if let Some(journal) = journal {
        view.conflict_paths = journal.conflict_paths(5);
        view.conflict_actions = journal.conflicts(5);
    }
    *status.write().await = view;
}

fn journal_directory(sb: &SharedSandbox) -> anyhow::Result<PathBuf> {
    let app_dir = crate::identity::identity_directory()?;
    std::fs::create_dir_all(&app_dir)?;
    let app_dir = std::fs::canonicalize(&app_dir)?;
    if app_dir.starts_with(sb.root()) || sb.root().starts_with(&app_dir) {
        anyhow::bail!("共享目录不能包含应用私有凭据和同步状态");
    }
    Ok(app_dir.join("sync-journal"))
}

// Reconcile disk observations instead of assuming watcher notifications are
// delivered. On first opening a scope, verify already completed fingerprints
// by hashing the actual source; offline same-length/same-mtime edits are
// detected too. Live periodic scans are lighter, and watcher edits force jobs.
async fn reconcile_current(
    sb: &SharedSandbox,
    journal: &mut SyncJournal,
    force: bool,
    verify_confirmed: bool,
    now: u64,
) -> anyhow::Result<()> {
    let mut files = Vec::new();
    let mut changed = Vec::new();
    let scan_sb = sb.clone();
    let paths = tokio::task::spawn_blocking(move || scan_sb.walk_desktop_files(10_000)).await??;
    for path in paths {
        let Some(relative) = relative_watch_path(sb.root(), &path) else {
            continue;
        };
        if !shared_core::sandbox::desktop_share_eligible(&relative) {
            continue;
        }
        let file = match sb.open_read(&relative) {
            Ok(file) => file,
            Err(shared_core::SandboxError::PathEscape(_)) => continue,
            Err(shared_core::SandboxError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
                continue
            }
            Err(e) => return Err(e.into()),
        };
        let stamp = FileStamp::from_metadata(&file.metadata()?)?;
        if verify_confirmed && !force {
            if let Some(confirmed) = journal
                .confirmed_digest(&relative, stamp)
                .or_else(|| journal.deferred_digest(&relative, stamp))
            {
                let mut opened = tokio::fs::File::from_std(file);
                match shared_core::integrity::hash_open_file_and_rewind(&mut opened).await {
                    Ok((_, digest)) if digest == confirmed => {}
                    _ => changed.push((relative.clone(), stamp)),
                }
            }
        }
        files.push((relative, stamp));
    }
    journal.reconcile(files, force, now)?;
    if !changed.is_empty() {
        journal.observe_edits(changed, now)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn run_sync_worker(
    app: AppHandle,
    config: Arc<RwLock<PcConfig>>,
    sandbox: Arc<RwLock<Option<SharedSandbox>>>,
    lifecycle: Arc<crate::tray_policy::LifecycleGate>,
    mut rx: mpsc::Receiver<PathBuf>,
    mut defer_rx: mpsc::Receiver<DeferAction>,
    scan_requested: Arc<AtomicBool>,
    force_scan: Arc<AtomicBool>,
    retry_requested: Arc<AtomicBool>,
    status: Arc<RwLock<SyncQueueStatus>>,
    worker_busy: Arc<AtomicBool>,
) {
    let client = match crate::config::archive_upload_client() {
        Ok(client) => client,
        Err(_) => {
            set_queue_status(&status, None, false, false, "同步客户端暂不可用").await;
            return;
        }
    };
    let chunk_client = match crate::config::archive_upload_chunk_client() {
        Ok(client) => client,
        Err(_) => {
            set_queue_status(&status, None, false, false, "同步分块客户端暂不可用").await;
            return;
        }
    };
    let mut journal: Option<SyncJournal> = None;
    let mut pending_edits = HashSet::new();
    let mut last_scope_attempt = Instant::now() - Duration::from_secs(10);
    let mut last_scan = Instant::now() - SCAN_INTERVAL;
    let mut last_wall = unix_ms();
    let mut verify_startup = false;
    let mut tick = tokio::time::interval(Duration::from_millis(500));
    loop {
        tokio::select! {
            event=rx.recv()=>{
                let Some(path)=event else {break;};
                if pending_edits.len()<MAX_BUFFERED_EVENTS {
                    pending_edits.insert(path);
                } else {
                    pending_edits.clear();
                    scan_requested.store(true,Ordering::Release);
                }
                continue;
            }
            _=tick.tick()=>{}
        }
        // Own the read side for an entire processing iteration, including
        // journal saves, reconciliation and upload commit. A confirmed relaunch
        // can only acquire the exclusive side between iterations.
        let Ok(_operation) = crate::tray_policy::operation(&lifecycle) else { continue; };
        let cfg = config.read().await.clone();
        let paused = cfg.sync_paused;
        let Some(sb) = sandbox.read().await.as_ref().cloned() else {
            set_queue_status(&status, None, paused, false, "请选择共享文件夹").await;
            continue;
        };
        if !crate::config::archive_is_configured(&cfg) {
            set_queue_status(&status, None, paused, false, "纯局域网模式，存档同步未启用").await;
            continue;
        }
        let Some(root) = sb.root().to_str() else {
            continue;
        };
        if cfg.shared_dir.as_deref() != Some(root) {
            // A settings switch is in progress: never upload from a stale source.
            continue;
        }

        let scope = match JournalScope::new(root.to_owned(), cfg.server_url.clone()) {
            Ok(scope) => scope,
            Err(_) => {
                set_queue_status(&status, None, paused, false, "无效同步范围").await;
                continue;
            }
        };
        let now = unix_ms();
        let scope_changed = journal
            .as_ref()
            .map(|j| j.scope() != &scope)
            .unwrap_or(true);
        let unavailable = journal.as_ref().is_some_and(|j| !j.is_healthy());
        if scope_changed || unavailable {
            if last_scope_attempt.elapsed() < Duration::from_secs(5) {
                continue;
            }
            last_scope_attempt = Instant::now();
            match journal_directory(&sb).and_then(|dir| SyncJournal::open(&dir, scope, now)) {
                Ok(opened) => {
                    journal = Some(opened);
                    verify_startup = true;
                    scan_requested.store(true, Ordering::Release);
                }
                Err(_) => {
                    journal = None;
                    set_queue_status(
                        &status,
                        None,
                        paused,
                        false,
                        "同步任务存储不可用，已停止上传以保护数据",
                    )
                    .await;
                    continue;
                }
            }
        }
        let Some(j) = journal.as_mut() else { continue };
        if now < last_wall {
            if j.clamp_deadlines(now).is_err() {
                set_queue_status(&status, Some(j), paused, false, "同步任务保存失败").await;
                continue;
            }
        }
        last_wall = now;
        if last_scan.elapsed() >= SCAN_INTERVAL {
            scan_requested.store(true, Ordering::Release);
        }
        let force = force_scan.swap(false, Ordering::AcqRel);
        let should_scan = scan_requested.swap(false, Ordering::AcqRel) || force || verify_startup;
        if should_scan {
            let _busy = WorkerBusy::enter(&worker_busy);
            if let Err(_) = reconcile_current(&sb, j, force, verify_startup, now).await {
                // Keep the durable queue intact until a complete scan succeeds.
                last_scan = Instant::now();
                if force {
                    force_scan.store(true, Ordering::Release);
                }
                scan_requested.store(true, Ordering::Release);
                set_queue_status(
                    &status,
                    Some(j),
                    paused,
                    false,
                    "共享目录暂无法完整扫描，保留已有同步任务",
                )
                .await;
                tokio::time::sleep(Duration::from_secs(3)).await;
                continue;
            } else {
                last_scan = Instant::now();
                verify_startup = false;
            }
        }
        let mut changes = Vec::new();
        for path in pending_edits.drain() {
            let Some(relative) = relative_watch_path(sb.root(), &path) else {
                continue;
            };
            if !shared_core::sandbox::desktop_share_eligible(&relative) {
                continue;
            }
            match sb.open_read(&relative) {
                Ok(file) => {
                    if let Ok(stamp) = file
                        .metadata()
                        .map_err(anyhow::Error::from)
                        .and_then(|m| FileStamp::from_metadata(&m))
                    {
                        changes.push((relative, stamp));
                    }
                }
                Err(_) => {
                    scan_requested.store(true, Ordering::Release);
                }
            }
        }
        if !changes.is_empty() && j.observe_edits(changes, now).is_err() {
            scan_requested.store(true, Ordering::Release);
            set_queue_status(&status, Some(j), paused, false, "同步任务无法安全落盘").await;
            tokio::time::sleep(Duration::from_secs(3)).await;
            continue;
        }
        while let Ok(action) = defer_rx.try_recv() {
            if action.reply.is_closed() {
                continue;
            }
            if action.created.elapsed() > Duration::from_secs(120) {
                let _ = action
                    .reply
                    .send(Err("任务等待过久，请重新确认操作".into()));
                continue;
            }
            if !action.admission.try_start() {
                // UI already reported that this action was not admitted.
                // Never perform a delayed change after that outcome.
                continue;
            }
            let _busy = WorkerBusy::enter(&worker_busy);
            let _ = action.started.send(());
            let result = async {
                let stamp = j
                    .conflict_stamp(&action.path, &action.action_id)
                    .ok_or_else(|| "冲突任务已变化，请刷新列表".to_string())?;
                let file = sb
                    .open_read(&action.path)
                    .map_err(|_| "源文件不可访问".to_string())?;
                let initial = FileStamp::from_metadata(
                    &file.metadata().map_err(|_| "源文件不可访问".to_string())?,
                )
                .map_err(|_| "源文件不可访问".to_string())?;
                if initial != stamp {
                    return Err("源文件已变化，请刷新列表".into());
                }
                let destination = if action.copy {
                    Some(
                        shared_core::sync_journal::conflict_copy_destination(
                            &action.path,
                            &action.action_id,
                        )
                        .ok_or_else(|| "副本路径不可用".to_string())?,
                    )
                } else {
                    None
                };
                let digest = if let Some(intent) = action.overwrite.as_ref() {
                    {
                        let latest = config.read().await;
                        if !intent.matches(&latest) || !intent.matches(&cfg) || action.reply.is_closed() {
                            return Err("覆盖预览过期或同步范围变化，请重新确认".into());
                        }
                    }
                    upload_single_file(&app, &client, &chunk_client, &cfg, file, &action.path,
                        UploadGuard { base_sha256: intent.remote.baseline(),
                            base_version: intent.remote.version(),
                            base_absent: intent.remote.expects_absence(),
                            local_sha256: Some(&intent.local_sha256) })
                        .await.map_err(|failure| failure.message)?
                } else if let Some(target) = destination.as_deref() {
                    {
                        let latest = config.read().await;
                        if latest.shared_dir.as_deref() != Some(root)
                            || latest.server_url != cfg.server_url
                            || latest.auth_token != cfg.auth_token
                            || action.reply.is_closed()
                        {
                            return Err("同步范围或操作已变化，请重新确认".into());
                        }
                    }
                    // Guarded upload without any remote baseline: a different
                    // existing destination is a conflict, never an overwrite.
                    upload_single_file(&app, &client, &chunk_client, &cfg, file, target, UploadGuard::default())
                        .await
                        .map_err(|failure| failure.message)?
                } else {
                    let mut opened = tokio::fs::File::from_std(file);
                    shared_core::integrity::hash_open_file_and_rewind(&mut opened)
                        .await
                        .map_err(|_| "无法计算本地版本摘要".to_string())?
                        .1
                };
                let current = sb
                    .open_read(&action.path)
                    .ok()
                    .and_then(|f| f.metadata().ok())
                    .and_then(|m| FileStamp::from_metadata(&m).ok());
                if action.overwrite.is_none() && (current != Some(stamp) || action.reply.is_closed()) {
                    return Err(if action.copy {
                        "副本可能已保存，但源文件或操作变化；原冲突仍保留，请刷新".into()
                    } else {
                        "源文件或操作已变化，请刷新列表".into()
                    });
                }
                let latest = config.read().await;
                if latest.shared_dir.as_deref() != Some(root)
                    || latest.server_url != cfg.server_url
                    || latest.auth_token != cfg.auth_token
                {
                    return Err("同步范围已变化，请刷新列表".into());
                }
                let saved = if action.overwrite.is_some() {
                    j.complete_conflict_overwrite(&action.path, &action.action_id, digest, current, unix_ms())
                } else if let Some(target) = destination.as_ref() {
                    j.defer_conflict_copy(&action.path, &action.action_id, digest, target.clone())
                } else {
                    j.defer_conflict(&action.path, &action.action_id, digest)
                };
                if !saved.map_err(|_| "冲突处理结果无法安全保存，请刷新".to_string())?
                {
                    return Err("冲突任务已变化，请刷新列表".into());
                }
                Ok(destination)
            }
            .await;
            if result.is_ok() {
                set_queue_status(
                    &status,
                    Some(j),
                    paused,
                    true,
                    if action.overwrite.is_some() {
                        "已明确覆盖并安全确认远端版本"
                    } else if action.copy {
                        "已安全保存副本，本地及原远端文件保持不变"
                    } else {
                        "已保留远端，本地文件原样保留"
                    },
                )
                .await;
            }
            let _ = action.reply.send(result);
        }
        if retry_requested.swap(false, Ordering::AcqRel) && j.retry_pending_now(now).is_err() {
            set_queue_status(&status, Some(j), paused, false, "重试任务保存失败").await;
            continue;
        }
        if !j.is_healthy() {
            set_queue_status(&status, Some(j), paused, false, "同步任务存储不可用").await;
            continue;
        }
        let configured =
            crate::config::validate_archive_settings(&cfg.server_url, &cfg.auth_token).is_ok();
        set_queue_status(
            &status,
            Some(j),
            paused,
            true,
            if paused {
                "已暂停"
            } else if !configured {
                "等待管理员凭据"
            } else if j.summary().conflicts > 0 {
                "有远端冲突等待处理，不会自动覆盖"
            } else {
                "任务已安全保存"
            },
        )
        .await;
        if paused || !configured || verify_startup {
            continue;
        }
        let Some(task) = j.next_due(now) else {
            continue;
        };
        let opened = match sb.open_read(&task.relative_path) {
            Ok(file) => file,
            Err(
                shared_core::SandboxError::PathEscape(_)
                | shared_core::SandboxError::InvalidRoot(_),
            ) => {
                let _ = j.remove_local(&task.relative_path);
                continue;
            }
            Err(shared_core::SandboxError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
                let _ = j.remove_local(&task.relative_path);
                continue;
            }
            Err(_) => {
                let _ = j.retry(&task, now, 5_000);
                continue;
            }
        };
        let Ok(stamp) = opened
            .metadata()
            .map_err(anyhow::Error::from)
            .and_then(|m| FileStamp::from_metadata(&m))
        else {
            let _ = j.retry(&task, now, 5_000);
            continue;
        };
        if stamp != task.stamp {
            let _ = j.observe_edits(vec![(task.relative_path.clone(), stamp)], now);
            continue;
        }
        {
            let latest = config.read().await;
            if latest.sync_paused
                || latest.shared_dir.as_deref() != Some(root)
                || latest.server_url != cfg.server_url
                || latest.auth_token != cfg.auth_token
            {
                continue;
            }
        }
        let baseline = j
            .last_confirmed_digest(&task.relative_path)
            .map(str::to_owned);
        let _busy = WorkerBusy::enter(&worker_busy);
        match upload_single_file(
            &app,
            &client,
            &chunk_client,
            &cfg,
            opened,
            &task.relative_path,
            UploadGuard { base_sha256: baseline.as_deref(), ..UploadGuard::default() },
        )
        .await
        {
            Ok(digest) => {
                let current = sb
                    .open_read(&task.relative_path)
                    .ok()
                    .and_then(|file| file.metadata().ok())
                    .and_then(|m| FileStamp::from_metadata(&m).ok());
                let result = match current {
                    Some(stamp) if stamp == task.stamp => j.complete(&task, digest).map(|_| ()),
                    Some(stamp) => j
                        .observe_after_commit(&task, stamp, digest, unix_ms())
                        .map(|_| ()),
                    None => {
                        scan_requested.store(true, Ordering::Release);
                        Ok(())
                    }
                };
                if result.is_err() {
                    set_queue_status(
                        &status,
                        Some(j),
                        paused,
                        false,
                        "上传已返回但同步记录未能安全保存",
                    )
                    .await;
                }
            }
            Err(failure) => {
                if failure.state == "conflict" {
                    if j.mark_conflict(&task).is_ok() {
                        let _ = app.emit(
                            "sync-status",
                            SyncStatusEvent {
                                state: "conflict".into(),
                                message: failure.message,
                                quota: None,
                            },
                        );
                    }
                    continue;
                }
                match j.retry(
                    &task,
                    unix_ms(),
                    failure.minimum_delay.as_millis().min(u64::MAX as u128) as u64,
                ) {
                    Ok((attempt, delay)) => {
                        let message = format!(
                            "{}；{} 秒后重试（第 {} 次失败）",
                            failure.message,
                            delay / 1000,
                            attempt
                        );
                        warn!(
                            attempt,
                            queued = j.summary().pending,
                            "archive upload scheduled retry"
                        );
                        let _ = app.emit(
                            "sync-status",
                            SyncStatusEvent {
                                state: failure.state.into(),
                                message,
                                quota: None,
                            },
                        );
                    }
                    Err(_) => {
                        set_queue_status(&status, Some(j), paused, false, "重试状态无法安全保存")
                            .await;
                    }
                }
            }
        }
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

#[derive(Default)]
struct UploadGuard<'a> {
    base_sha256: Option<&'a str>,
    base_version: Option<&'a str>,
    base_absent: bool,
    local_sha256: Option<&'a str>,
}

async fn upload_single_file(
    app: &AppHandle,
    client: &reqwest::Client,
    chunk_client: &reqwest::Client,
    cfg: &PcConfig,
    opened: std::fs::File,
    rel_path: &str,
    guard: UploadGuard<'_>,
) -> Result<String, UploadFailure> {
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

    if guard.local_sha256.is_some_and(|expected| expected != digest.as_str()) {
        return Err(UploadFailure {
            state: "conflict",
            message: "本地内容已变化，明确覆盖需要重新预览".into(),
            minimum_delay: MAX_RETRY_DELAY,
        });
    }
    use crate::archive_upload::UploadTransferError;
    let result = crate::archive_upload::upload(
        client,
        chunk_client,
        &cfg.server_url,
        &cfg.auth_token,
        &mut file,
        rel_path,
        content_len,
        &digest,
        guard.base_sha256,
        guard.base_version,
        guard.base_absent,
        |progress| {
            let _ = app.emit(
                "upload-progress",
                serde_json::json!({
                    "relative_path":rel_path,
                    "acknowledged_bytes":progress.acknowledged_bytes,
                    "total_bytes":progress.total_bytes,
                    "resumed_bytes":progress.resumed_bytes,
                    "phase":progress.phase,
                }),
            );
        },
    )
    .await;
    match result {
        Ok(outcome) => {
            let resumed = outcome.resumed_bytes;
            let r = outcome.response;
            // A successful upload must not be repeated merely because quota
            // metadata could not be decoded.
            let quota = match r {
                Some(response) => response.json::<QuotaStatus>().await.ok(),
                None => None,
            };
            let (state, message) = match quota.as_ref() {
                Some(q) if q.is_full => ("full", format!("已同步 {rel_path}，服务器空间已满")),
                Some(q) if q.warning_reached => (
                    "warning",
                    format!("已同步 {rel_path}（警告：服务器空间使用率已超 90%）"),
                ),
                _ => ("synced", format!("已静默同步: {rel_path}")),
            };
            let message = if resumed > 0 {
                format!("{message}（续传 {} 字节）", resumed)
            } else {
                message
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
            Ok(digest)
        }
        Err(UploadTransferError::Http(507)) => Err(UploadFailure {
            state: "full",
            message: format!("上传被拒 ({rel_path})：服务器空间已满，请先清理旧文件"),
            minimum_delay: MAX_RETRY_DELAY,
        }),
        Err(UploadTransferError::Http(status)) => {
            // No automatic rebase after a remote version conflict; retain the
            // pending job and show the user why the safe commit was refused.
            let message = match status {
                409 => format!("同步冲突 ({rel_path})：续传偏移已变更，稍后重新查询"),
                401 | 403 => format!("同步授权失效 ({rel_path})"),
                404 => format!("服务端不支持续传或会话已失效 ({rel_path})，请更新服务端后重试"),
                422 => format!("上传完整性校验失败 ({rel_path})，待重新同步"),
                _ => format!("同步失败 ({rel_path}): HTTP {status}"),
            };
            Err(UploadFailure {
                state: "error",
                message,
                minimum_delay: if (400..500).contains(&status) && status != 408 && status != 429 {
                    Duration::from_secs(60)
                } else {
                    Duration::ZERO
                },
            })
        }
        Err(UploadTransferError::Conflict) => Err(UploadFailure {
            state: "conflict",
            message: format!(
                "同步冲突 ({rel_path})：远端内容已修改/删除或首次文件不同，已停止覆盖"
            ),
            minimum_delay: MAX_RETRY_DELAY,
        }),
        Err(UploadTransferError::SourceChanged) => Err(UploadFailure {
            state: "error",
            message: format!("源文件正在修改 ({rel_path})，待重试"),
            minimum_delay: Duration::from_secs(5),
        }),
        Err(UploadTransferError::Protocol) => Err(UploadFailure {
            state: "error",
            message: format!("服务器续传确认无效 ({rel_path})"),
            minimum_delay: Duration::from_secs(60),
        }),
        Err(UploadTransferError::Network) => Err(UploadFailure {
            state: "offline",
            message: format!("连接服务器失败 ({rel_path})，保留续传任务"),
            minimum_delay: Duration::ZERO,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn watcher_paths_stay_inside_current_root() {
        assert_eq!(
            relative_watch_path(Path::new("root"), Path::new("root/doc.txt")).as_deref(),
            Some("doc.txt")
        );
        assert!(relative_watch_path(Path::new("root"), Path::new("other/doc.txt")).is_none());
        assert!(!shared_core::sandbox::desktop_share_eligible(
            "root/~$temp.docx"
        ));
    }
}

