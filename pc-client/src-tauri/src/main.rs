#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod archive_upload;
mod archive_qr;
mod archive_download;
mod autostart;
mod config;
#[cfg(windows)]
mod desktop_update;
#[cfg(windows)]
mod desktop_update_policy;
#[cfg(windows)]
mod folder_picker;
mod history_client;
mod identity;
mod sync;
mod sync_admission;
mod tray_policy;

use config::{
    archive_client, archive_file_url, archive_is_configured, load_config, require_saved_archive_settings, save_config, validate_archive_settings, PcConfig,
};
use qrcode::{render::svg, QrCode};
use serde::{Deserialize, Serialize};
use shared_core::{
    device_auth::DevicePermissions,
    p2p::list_sandbox_files,
    trusted_p2p::{validate_private_relay, OwnerDeviceState, TrustedP2pNode},
    FileEntry, LanQrPayload, NodeId, QuotaStatus, SharedSandbox,
};
use std::sync::{Arc, atomic::{AtomicU64, Ordering}};
use sync::SyncManager;
use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    Emitter, Manager, WindowEvent,
};
use tokio::sync::{Mutex, RwLock};

struct PcState {
    config: Arc<RwLock<PcConfig>>,
    sandbox: Arc<RwLock<Option<SharedSandbox>>>,
    p2p: Arc<RwLock<Option<Arc<TrustedP2pNode>>>>,
    owner_devices: RwLock<Option<Arc<Mutex<OwnerDeviceState>>>>,
    sync_manager: RwLock<Option<Arc<SyncManager>>>,
    shared_root_update: Mutex<()>,
    archive_download_gate: Mutex<()>,
    history_restore: Mutex<Option<history_client::Intent>>,
    history_purge: Mutex<Option<history_client::PurgeIntent>>,
    // Shared by local mutations, initialization and the durable journal worker.
    // Restart takes the exclusive side without waiting on in-flight writes.
    lifecycle: Arc<tray_policy::LifecycleGate>,
    relay_revision: AtomicU64,
}

impl PcState {
    fn operation(&self) -> Result<tokio::sync::RwLockReadGuard<'_, ()>, String> {
        tray_policy::operation(&self.lifecycle)
    }
}

#[derive(Serialize)]
struct QrResponse {
    svg: String,
    payload: LanQrPayload,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CleanupSettings {
    auto_cleanup_enabled: bool,
    retention_days: i64,
}

#[derive(Serialize)]
struct PcConfigView {
    shared_dir: Option<String>,
    server_url: String,
    has_archive_token: bool,
    archive_configured: bool,
    relay_url: String,
    autostart_enabled: bool,
    device_id: String,
    config_read_only: bool,
}

#[tauri::command]
fn desktop_window_visible(window: tauri::WebviewWindow) -> Result<bool, String> {
    window.is_visible().map_err(|e| e.to_string())
}

#[tauri::command]
async fn get_config(state: tauri::State<'_, Arc<PcState>>) -> Result<PcConfigView, String> {
    let cfg = state.config.read().await;
    Ok(PcConfigView {
        shared_dir: cfg.shared_dir.clone(),
        server_url: cfg.server_url.clone(),
        has_archive_token: !cfg.auth_token.is_empty(),
        archive_configured: archive_is_configured(&cfg),
        relay_url: cfg.relay_url.clone(),
        autostart_enabled: autostart::is_autostart_enabled(),
        device_id: cfg.device_id.clone(),
        config_read_only: cfg.config_read_only,
    })
}

#[tauri::command]
async fn save_server_settings(
    server_url: String,
    auth_token: String,
    state: tauri::State<'_, Arc<PcState>>,
) -> Result<(), String> {
    let _operation = state.operation()?;
    // An empty password field is a request to retain the existing token at
    // the exact current URL, never a request to send it to another origin.
    let snapshot = state.config.read().await.clone();
    let token = if auth_token.is_empty() && server_url == snapshot.server_url {
        snapshot.auth_token.clone()
    } else {
        auth_token
    };
    validate_archive_settings(&server_url, &token)?;
    let response = archive_client()
        .map_err(|e| e.to_string())?
        .get(format!("{}/api/session", server_url.trim_end_matches('/')))
        .bearer_auth(&token)
        .timeout(std::time::Duration::from_secs(8))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status()));
    }
    let session: serde_json::Value = response.json().await.map_err(|e| e.to_string())?;
    if session.get("admin").and_then(|v| v.as_bool()) != Some(true) {
        return Err("电脑需使用归档服务器管理员 Token，手机使用独立设备 Token".into());
    }
    let mut cfg = state.config.write().await;
    if cfg.server_url != snapshot.server_url || cfg.auth_token != snapshot.auth_token {
        return Err("服务器配置已变化，请重新保存".into());
    }
    let mut next = cfg.clone();
    next.server_url = server_url;
    next.auth_token = token;
    save_config(&next).map_err(|_| "安全凭据保存失败，现有配置未更改".to_string())?;
    *cfg = next;
    *state.history_restore.lock().await = None;
    *state.history_purge.lock().await = None;
    Ok(())
}

#[derive(Serialize)]
struct RelayState {
    saved_url: String,
    active_url: Option<String>,
    online: bool,
    node_id: Option<String>,
    restart_revision: Option<u64>,
}

#[tauri::command]
async fn get_relay_state(state: tauri::State<'_, Arc<PcState>>) -> Result<RelayState, String> {
    let cfg = state.config.read().await;
    let node = state.p2p.read().await.clone();
    let active_url = node.as_ref().and_then(|n| n.configured_relay());
    let restart_revision = tray_policy::relay_restart_revision(
        state.relay_revision.load(Ordering::Acquire),
        &cfg.relay_url,
        active_url.as_deref(),
        cfg.config_read_only,
    );
    Ok(RelayState {
        saved_url: cfg.relay_url.clone(),
        active_url,
        online: node.as_ref().is_some_and(|n| n.reachability().relay_url.is_some()),
        node_id: node.as_ref().map(|n| n.node_id().to_string()),
        restart_revision,
    })
}

#[tauri::command]
async fn save_relay_settings(
    relay_url: String,
    state: tauri::State<'_, Arc<PcState>>,
) -> Result<String, String> {
    let _operation = state.operation()?;
    let normalized = if relay_url.trim().is_empty() {
        String::new()
    } else {
        validate_private_relay(relay_url.trim())
            .map_err(|_| "仅允许自建 HTTPS 中继地址，不使用公共中继".to_string())?
            .to_string()
    };
    let mut cfg = state.config.write().await;
    let changed = cfg.relay_url != normalized;
    let mut next = cfg.clone();
    next.relay_url = normalized.clone();
    save_config(&next).map_err(|_| "中继配置保存失败，现有配置未更改".to_string())?;
    *cfg = next;
    if changed {
        state.relay_revision.fetch_add(1, Ordering::AcqRel);
    }
    Ok(normalized)
}

#[tauri::command]
async fn restart_client(
    revision: u64,
    confirmed: bool,
    app: tauri::AppHandle,
    state: tauri::State<'_, Arc<PcState>>,
    updates: tauri::State<'_, desktop_update::UpdateManager>,
) -> Result<(), String> {
    if !confirmed {
        return Err("请先明确确认重启".into());
    }
    let _restart = tray_policy::relaunch(&state.lifecycle)?;
    let _updater = updates.try_relaunch_guard()?;
    let cfg = state.config.read().await;
    let node = state.p2p.read().await.clone();
    let active_url = node.as_ref().and_then(|n| n.configured_relay());
    if tray_policy::relay_restart_revision(
        state.relay_revision.load(Ordering::Acquire),
        &cfg.relay_url,
        active_url.as_deref(),
        cfg.config_read_only,
    ) != Some(revision) {
        return Err("中继设置已变化或不需要重启，请刷新状态".into());
    }
    drop(cfg);
    // Prevent new P2P claims/authorizations while relaunching. Existing
    // authenticated downloads must finish; list requests only read data.
    let owner = state.owner_devices.read().await.clone();
    let _owner_guard = if let Some(owner) = owner.as_ref() {
        let guard = owner.try_lock().map_err(|_| "P2P 正在处理授权或访问，请稍后重试".to_string())?;
        if guard.devices().iter().any(|d| guard.activity(d.node_id).active_download_requests > 0) {
            return Err("手机正在下载，请等待传输完成后重启".into());
        }
        Some(guard)
    } else {
        None
    };
    // Tauri performs its official desktop restart. Exclusive guards remain
    // held until process exit, so no local write/upload can start in this gap.
    app.restart()
}

fn validate_share_boundary(sandbox: &SharedSandbox) -> Result<(), String> {
    let private =
        identity::identity_directory().map_err(|_| "应用私有状态目录不可用".to_string())?;
    std::fs::create_dir_all(&private).map_err(|_| "应用私有状态目录不可用".to_string())?;
    let private =
        std::fs::canonicalize(private).map_err(|_| "应用私有状态目录不可用".to_string())?;
    if private.starts_with(sandbox.root()) || sandbox.root().starts_with(&private) {
        return Err("共享目录不能包含应用私有凭据或同步任务记录，请选择文档文件夹".into());
    }
    Ok(())
}

// Selecting a folder does not configure or expose it. The user must explicitly
// save the path through set_shared_directory, which performs the existing
// sandbox checks and read-only-config enforcement.
#[tauri::command]
async fn choose_shared_directory(window: tauri::WebviewWindow) -> Result<Option<String>, String> {
    #[cfg(windows)]
    {
        let owner = window.hwnd().map_err(|_| "无法获取当前窗口")?.0 as isize;
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let _picker_thread = std::thread::Builder::new()
            .name("docsync-folder-picker".into())
            .spawn(move || {
                let _ = sender.send(folder_picker::choose(owner));
            })
            .map_err(|_| "无法启动文件夹选择器")?;
        receiver.await.map_err(|_| "文件夹选择器已关闭")?
    }
    #[cfg(not(windows))]
    {
        let _ = window;
        Err("当前系统不支持原生文件夹选择，请手动输入目录".into())
    }
}

#[tauri::command]
async fn set_shared_directory(
    path: String,
    state: tauri::State<'_, Arc<PcState>>,
) -> Result<String, String> {
    let _operation = state.operation()?;
    let _directory_update = state.shared_root_update.lock().await;
    if state.config.read().await.config_read_only {
        return Err("配置不可读，已禁止修改共享文件夹".into());
    }
    let sandbox = SharedSandbox::new(&path).map_err(|e| e.to_string())?;
    validate_share_boundary(&sandbox)?;
    let display = sandbox
        .root()
        .to_str()
        .ok_or_else(|| "不支持此文件夹路径编码".to_string())?
        .to_owned();
    {
        let mut cfg = state.config.write().await;
        let mut next = cfg.clone();
        next.shared_dir = Some(display.clone());
        save_config(&next).map_err(|_| "共享目录配置保存失败，原配置未改变".to_string())?;
        *cfg = next;
    }
    *state.sandbox.write().await = Some(sandbox.clone());

    if let Some(mgr) = state.sync_manager.read().await.as_ref() {
        mgr.watch_directory(sandbox.root()).await.map_err(|_| {
            "共享位置已保存，但实时监听未启动。可在传输页检查并同步，或重新选择目录。".to_string()
        })?;
    }
    Ok(display)
}

#[tauri::command]
async fn set_autostart_enabled(
    enabled: bool,
    state: tauri::State<'_, Arc<PcState>>,
) -> Result<bool, String> {
    let _operation = state.operation()?;
    let mut cfg = state.config.write().await;
    if cfg.config_read_only {
        return Err("配置不可读，已禁止更改开机启动".into());
    }
    let previous = autostart::is_autostart_enabled();
    let mut next = cfg.clone();
    next.autostart_enabled = enabled;
    autostart::set_autostart(enabled).map_err(|e| e.to_string())?;
    if let Err(error) = save_config(&next) {
        if autostart::set_autostart(previous).is_err() {
            return Err("配置保存失败且开机启动回滚失败，请检查系统设置".into());
        }
        return Err(error.to_string());
    }
    *cfg = next;
    Ok(enabled)
}

#[tauri::command]
async fn sync_now(state: tauri::State<'_, Arc<PcState>>) -> Result<(), String> {
    let _operation = state.operation()?;
    require_saved_archive_settings(&*state.config.read().await)?;
    let sb_guard = state.sandbox.read().await;
    let Some(sb) = sb_guard.as_ref() else {
        return Err("请先设置共享文件夹".to_string());
    };
    let mgr = state
        .sync_manager
        .read()
        .await
        .clone()
        .ok_or_else(|| "同步组件正在初始化，请稍候".to_string())?;
    mgr.enqueue_existing_files(sb.root());
    Ok(())
}

#[tauri::command]
async fn sync_queue_status(
    state: tauri::State<'_, Arc<PcState>>,
) -> Result<sync::SyncQueueStatus, String> {
    let manager = state
        .sync_manager
        .read()
        .await
        .clone()
        .ok_or_else(|| "同步组件正在初始化".to_string())?;
    Ok(manager.queue_status().await)
}

#[tauri::command]
async fn keep_remote_revision(
    state: tauri::State<'_, Arc<PcState>>,
    path: String,
    action_id: String,
) -> Result<(), String> {
    let _operation = state.operation()?;
    let manager = state
        .sync_manager
        .read()
        .await
        .clone()
        .ok_or_else(|| "同步组件正在初始化".to_string())?;
    manager.keep_remote(path, action_id).await
}

#[tauri::command]
async fn copy_conflict_revision(
    state: tauri::State<'_, Arc<PcState>>,
    path: String,
    action_id: String,
) -> Result<String, String> {
    let _operation = state.operation()?;
    let manager = state
        .sync_manager
        .read()
        .await
        .clone()
        .ok_or_else(|| "同步组件正在初始化".to_string())?;
    manager.copy_conflict(path, action_id).await
}

#[tauri::command]
async fn preview_conflict_overwrite(
    state: tauri::State<'_, Arc<PcState>>, path: String, action_id: String,
) -> Result<sync::OverwritePreviewView, String> {
    let _operation = state.operation()?;
    let manager = state.sync_manager.read().await.clone()
        .ok_or_else(|| "同步组件正在初始化".to_string())?;
    let sb = state.sandbox.read().await.clone()
        .ok_or_else(|| "未配置共享文件夹".to_string())?;
    manager.preview_overwrite(sb, path, action_id).await
}
#[tauri::command]
async fn confirm_conflict_overwrite(
    state: tauri::State<'_, Arc<PcState>>, nonce: String,
) -> Result<(), String> {
    let _operation = state.operation()?;
    let manager = state.sync_manager.read().await.clone()
        .ok_or_else(|| "同步组件正在初始化".to_string())?;
    manager.confirm_overwrite(nonce).await
}
#[tauri::command]
async fn cancel_conflict_overwrite(state: tauri::State<'_, Arc<PcState>>) -> Result<(), String> {
    let _operation = state.operation()?;
    let manager = state.sync_manager.read().await.clone()
        .ok_or_else(|| "同步组件正在初始化".to_string())?;
    manager.cancel_overwrite().await;
    Ok(())
}

#[tauri::command]
async fn retry_sync_pending(state: tauri::State<'_, Arc<PcState>>) -> Result<(), String> {
    let _operation = state.operation()?;
    require_saved_archive_settings(&*state.config.read().await)?;
    let manager = state
        .sync_manager
        .read()
        .await
        .clone()
        .ok_or_else(|| "同步组件正在初始化".to_string())?;
    manager.retry_pending();
    Ok(())
}

#[tauri::command]
async fn toggle_sync_pause(state: tauri::State<'_, Arc<PcState>>) -> Result<bool, String> {
    let _operation = state.operation()?;
    require_saved_archive_settings(&*state.config.read().await)?;
    let manager = state
        .sync_manager
        .read()
        .await
        .clone()
        .ok_or_else(|| "同步组件正在初始化".to_string())?;
    manager.toggle_pause().await
}

#[tauri::command]
async fn list_shared_files(
    state: tauri::State<'_, Arc<PcState>>,
) -> Result<Vec<FileEntry>, String> {
    let sb = state
        .sandbox
        .read()
        .await
        .clone()
        .ok_or_else(|| "尚未配置共享文件夹".to_string())?;
    let mut files = list_sandbox_files(sb.root()).map_err(|e| e.to_string())?;
    files.sort_by(|a, b| b.modified_at.cmp(&a.modified_at));
    Ok(files)
}

#[tauri::command]
async fn fetch_server_quota(state: tauri::State<'_, Arc<PcState>>) -> Result<QuotaStatus, String> {
    let cfg = state.config.read().await.clone();
    let url = format!("{}/api/quota", cfg.server_url.trim_end_matches('/'));
    require_saved_archive_settings(&cfg)?;
    let resp = archive_client()
        .map_err(|e| e.to_string())?
        .get(&url)
        .bearer_auth(&cfg.auth_token)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    resp.json::<QuotaStatus>().await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn list_server_files(
    state: tauri::State<'_, Arc<PcState>>,
) -> Result<Vec<FileEntry>, String> {
    let cfg = state.config.read().await.clone();
    let url = format!("{}/api/files", cfg.server_url.trim_end_matches('/'));
    require_saved_archive_settings(&cfg)?;
    let resp = archive_client()
        .map_err(|e| e.to_string())?
        .get(&url)
        .bearer_auth(&cfg.auth_token)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    let mut files = resp
        .json::<Vec<FileEntry>>()
        .await
        .map_err(|e| e.to_string())?;
    files.sort_by(|a, b| b.modified_at.cmp(&a.modified_at));
    Ok(files)
}

#[derive(Serialize)]
struct DownloadedArchiveView { path: String, bytes: u64 }

#[tauri::command]
async fn download_archive_to_local(path:String, window:tauri::WebviewWindow, state:tauri::State<'_,Arc<PcState>>) -> Result<Option<DownloadedArchiveView>,String> {
    let _operation = state.operation()?;
    let _gate=state.archive_download_gate.try_lock().map_err(|_|"已有存档下载正在进行，请等待完成".to_string())?;
    let cfg=state.config.read().await.clone();require_saved_archive_settings(&cfg)?;
    let owner=window.hwnd().map_err(|_|"无法获取当前窗口")?.0 as isize;
    let (sender,receiver)=tokio::sync::oneshot::channel();
    let _picker_thread=std::thread::Builder::new().name("docsync-archive-download-picker".into()).spawn(move||{let _=sender.send(folder_picker::choose_download(owner));}).map_err(|_|"无法启动文件夹选择器")?;
    let Some(selected)=receiver.await.map_err(|_|"文件夹选择器已关闭")?? else{return Ok(None);};
    let sandbox=SharedSandbox::new(&selected).map_err(|_|"请选择可安全访问的本地文件夹".to_string())?;
    validate_share_boundary(&sandbox)?;
    {
        let current=state.config.read().await;
        if !archive_is_configured(&current)||current.server_url!=cfg.server_url||current.auth_token!=cfg.auth_token {
            return Err("存档配置已变化，请重新发起下载".into());
        }
    }
    let verified=archive_download::download(&cfg,sandbox,path).await?;
    let current=state.config.read().await;
    if !archive_is_configured(&current)||current.server_url!=cfg.server_url||current.auth_token!=cfg.auth_token {
        return Err("下载期间存档配置已变化，未保存文件".into());
    }
    let bytes=verified.bytes;
    let output=verified.commit()?;
    Ok(Some(DownloadedArchiveView{path:output.to_string_lossy().into_owned(),bytes}))
}

#[tauri::command]
async fn locate_shared_file(path:Option<String>, state:tauri::State<'_,Arc<PcState>>) -> Result<(),String> {
    locate_shared_path(path, state.inner().as_ref()).await
}

async fn locate_shared_path(path: Option<String>, state: &PcState) -> Result<(), String> {
    let sandbox=state.sandbox.read().await.clone().ok_or_else(||"请先配置共享文件夹".to_string())?;
    let target=if let Some(relative)=path.as_deref(){
        if !shared_core::sandbox::desktop_share_eligible(relative){return Err("文件或路径不可定位".into());}
        let file=sandbox.open_read(relative).map_err(|_|"文件已变化或不可访问".to_string())?;
        let location=sandbox.resolve_read(relative).map_err(|_|"文件路径不可访问")?;
        drop(file);location
    }else{
        // Rebuild the sandbox from the saved root and refuse a redirected root.
        let root=SharedSandbox::new(sandbox.root()).map_err(|_|"共享目录不可访问")?;
        if root.root()!=sandbox.root(){return Err("共享目录已变化，请重新配置".into());}
        validate_share_boundary(&root)?;root.root().to_path_buf()
    };
    let explorer=std::env::var_os("SystemRoot").map(std::path::PathBuf::from).filter(|p|p.is_absolute()).ok_or_else(||"无法定位 Windows 资源管理器".to_string())?.join("explorer.exe");
    let mut cmd=std::process::Command::new(explorer);
    // No shell or arbitrary command; the path came from the validated sandbox.
    // Explorer handles conventional paths (canonicalized file handles used above
    // may carry an extended-length Windows prefix). Preserve the validated path.
    let text=target.to_string_lossy();
    let display_path=if let Some(rest)=text.strip_prefix(r"\\?\UNC\"){format!(r"\\{}",rest)}else{text.strip_prefix(r"\\?\").unwrap_or(&text).to_string()};
    if path.is_some(){let mut arg=std::ffi::OsString::from("/select,");arg.push(&display_path);cmd.arg(arg);}else{cmd.arg(&display_path);}
    cmd.spawn().map_err(|_|"无法打开资源管理器".to_string())?;
    Ok(())
}

#[tauri::command]
async fn list_archive_history(
    after: Option<String>,
    path: Option<String>,
    state: tauri::State<'_, Arc<PcState>>,
) -> Result<history_client::HistoryPage, String> {
    let cfg = state.config.read().await.clone();
    let page = history_client::list(&cfg, after, path).await?;
    let current = state.config.read().await;
    if current.server_url != cfg.server_url || current.auth_token != cfg.auth_token {
        return Err("服务器配置已变化，请刷新历史".into());
    }
    Ok(page)
}
#[tauri::command]
async fn preview_history_restore(
    id: String,
    state: tauri::State<'_, Arc<PcState>>,
) -> Result<history_client::PreviewView, String> {
    let _operation = state.operation()?;
    let cfg = state.config.read().await.clone();
    let (view, intent) = history_client::preview(&cfg, id).await?;
    let current = state.config.read().await;
    if current.server_url != cfg.server_url || current.auth_token != cfg.auth_token {
        return Err("服务器配置已变化，请重新预览".into());
    }
    *state.history_purge.lock().await = None;
    *state.history_restore.lock().await = Some(intent);
    Ok(view)
}
#[tauri::command]
async fn restore_history_version(
    nonce: String,
    state: tauri::State<'_, Arc<PcState>>,
) -> Result<QuotaStatus, String> {
    let _operation = state.operation()?;
    let cfg = state.config.read().await.clone();
    let intent = state
        .history_restore
        .lock()
        .await
        .take()
        .ok_or_else(|| "恢复预览已失效，请重新预览".to_string())?;
    if !intent.matches(&nonce, &cfg) {
        return Err("恢复预览已失效，请重新预览".into());
    }
    history_client::restore(&cfg, intent).await
}
#[tauri::command]
async fn cancel_history_restore(state: tauri::State<'_, Arc<PcState>>) -> Result<(), String> {
    let _operation = state.operation()?;
    *state.history_restore.lock().await = None;
    *state.history_purge.lock().await = None;
    Ok(())
}

#[tauri::command]
async fn preview_history_purge(
    id: String,
    state: tauri::State<'_, Arc<PcState>>,
) -> Result<history_client::PurgePreviewView, String> {
    let _operation = state.operation()?;
    let cfg = state.config.read().await.clone();
    let (view, intent) = history_client::preview_purge(&cfg, id).await?;
    let current = state.config.read().await;
    if current.server_url != cfg.server_url || current.auth_token != cfg.auth_token {
        return Err("服务器配置已变化，请重新预览".into());
    }
    *state.history_restore.lock().await = None;
    *state.history_purge.lock().await = Some(intent);
    Ok(view)
}

#[tauri::command]
async fn purge_history_version(
    nonce: String,
    state: tauri::State<'_, Arc<PcState>>,
) -> Result<history_client::PurgeStatus, String> {
    let _operation = state.operation()?;
    let cfg = state.config.read().await.clone();
    let intent = state.history_purge.lock().await.take()
        .ok_or_else(|| "历史删除预览已失效，请重新预览".to_string())?;
    if !intent.matches(&nonce, &cfg) {
        return Err("历史删除预览已失效，请重新预览".into());
    }
    history_client::purge(&cfg, intent).await
}

#[tauri::command]
async fn delete_server_file(
    path: String,
    state: tauri::State<'_, Arc<PcState>>,
) -> Result<QuotaStatus, String> {
    let _operation = state.operation()?;
    let cfg = state.config.read().await.clone();
    require_saved_archive_settings(&cfg)?;
    let url = archive_file_url(&cfg.server_url, &path)?;
    let resp = archive_client()
        .map_err(|e| e.to_string())?
        .delete(url)
        .bearer_auth(&cfg.auth_token)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    resp.json::<QuotaStatus>().await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn get_server_cleanup_settings(
    state: tauri::State<'_, Arc<PcState>>,
) -> Result<CleanupSettings, String> {
    let cfg = state.config.read().await.clone();
    let url = format!(
        "{}/api/settings/cleanup",
        cfg.server_url.trim_end_matches('/')
    );
    require_saved_archive_settings(&cfg)?;
    let resp = archive_client()
        .map_err(|e| e.to_string())?
        .get(&url)
        .bearer_auth(&cfg.auth_token)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    resp.json::<CleanupSettings>()
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn set_server_cleanup_settings(
    auto_cleanup_enabled: bool,
    retention_days: i64,
    state: tauri::State<'_, Arc<PcState>>,
) -> Result<CleanupSettings, String> {
    let _operation = state.operation()?;
    let cfg = state.config.read().await.clone();
    let url = format!(
        "{}/api/settings/cleanup",
        cfg.server_url.trim_end_matches('/')
    );
    require_saved_archive_settings(&cfg)?;
    let resp = archive_client()
        .map_err(|e| e.to_string())?
        .post(&url)
        .bearer_auth(&cfg.auth_token)
        .json(&CleanupSettings {
            auto_cleanup_enabled,
            retention_days,
        })
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    resp.json::<CleanupSettings>()
        .await
        .map_err(|e| e.to_string())
}

#[derive(Clone, Serialize, Deserialize)]
struct ArchivePermissions {
    read: bool,
    upload: bool,
    delete: bool,
    #[serde(default, skip_serializing_if = "disabled_permission")]
    history_read: bool,
    #[serde(default, skip_serializing_if = "disabled_permission")]
    history_restore: bool,
}
fn disabled_permission(value: &bool) -> bool { !*value }

#[derive(Serialize, Deserialize)]
struct ArchiveDevice {
    id: String,
    label: String,
    permissions: ArchivePermissions,
    created_at: String,
}

#[derive(Deserialize)]
struct ArchiveIssueResult {
    device: ArchiveDevice,
    token: String,
}

#[derive(Serialize)]
struct ArchiveIssueView {
    device: ArchiveDevice,
    token: String,
    qr_svg: Option<String>,
    expires_at: u64,
}

#[tauri::command]
async fn list_archive_devices(
    state: tauri::State<'_, Arc<PcState>>,
) -> Result<Vec<ArchiveDevice>, String> {
    let cfg = state.config.read().await.clone();
    require_saved_archive_settings(&cfg)?;
    let response = archive_client()
        .map_err(|e| e.to_string())?
        .get(format!(
            "{}/api/admin/devices",
            cfg.server_url.trim_end_matches('/')
        ))
        .bearer_auth(&cfg.auth_token)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status()));
    }
    response.json().await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn issue_archive_device(
    label: String,
    permissions: ArchivePermissions,
    state: tauri::State<'_, Arc<PcState>>,
) -> Result<ArchiveIssueView, String> {
    let _operation = state.operation()?;
    let cfg = state.config.read().await.clone();
    require_saved_archive_settings(&cfg)?;
    let response = archive_client()
        .map_err(|e| e.to_string())?
        .post(format!(
            "{}/api/admin/devices",
            cfg.server_url.trim_end_matches('/')
        ))
        .bearer_auth(&cfg.auth_token)
        .json(&serde_json::json!({ "label": label, "permissions": permissions }))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status()));
    }
    let issued: ArchiveIssueResult = response.json().await
        .map_err(|_| "无法读取签发结果；若服务器已签发，请刷新并撤销未交付凭据".to_string())?;
    // Bind the delivery to the actual server/administrator session that signed
    // the independent device credential. Never echo an administrator token.
    let current = state.config.read().await;
    if current.server_url != cfg.server_url || current.auth_token != cfg.auth_token
        || !archive_is_configured(&current) {
        return Err("配置已变化；如已签发，请刷新对应服务器并撤销未交付凭据".into());
    }
    if !archive_qr::valid_independent_credential(&issued.token, &cfg.auth_token) {
        return Err("服务器返回的独立凭据无效，已拒绝显示".into());
    }
    let expires_at = archive_qr::delivery_expiry()?;
    let qr_svg = archive_qr::render(&cfg.server_url, &issued.token, &cfg.auth_token, expires_at);
    Ok(ArchiveIssueView { device: issued.device, token: issued.token, qr_svg, expires_at })
}

#[tauri::command]
async fn revoke_archive_device(
    device_id: String,
    state: tauri::State<'_, Arc<PcState>>,
) -> Result<(), String> {
    let _operation = state.operation()?;
    if device_id.len() != 64 || !device_id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("设备 ID 无效".to_string());
    }
    let cfg = state.config.read().await.clone();
    require_saved_archive_settings(&cfg)?;
    let resp = archive_client()
        .map_err(|e| e.to_string())?
        .delete(format!(
            "{}/api/admin/devices/{}",
            cfg.server_url.trim_end_matches('/'),
            device_id
        ))
        .bearer_auth(&cfg.auth_token)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    Ok(())
}

#[tauri::command]
async fn generate_lan_qr(state: tauri::State<'_, Arc<PcState>>) -> Result<QrResponse, String> {
    let _operation = state.operation()?;
    let p2p = state
        .p2p
        .read()
        .await
        .clone()
        .ok_or_else(|| "P2P 节点正在初始化，请稍后再试".to_string())?;
    let cfg = state.config.read().await.clone();
    let owner = state
        .owner_devices
        .read()
        .await
        .clone()
        .ok_or_else(|| "可信设备注册表尚不可用".to_string())?;
    let addresses = p2p.local_addrs();
    if addresses.is_empty() {
        return Err("尚无可用局域网地址，请连接网络后重试".to_string());
    }
    let invite = owner
        .lock()
        .await
        .issue_invite()
        .map_err(|e| e.to_string())?;

    let payload = LanQrPayload {
        version: 2,
        device_name: cfg.device_id,
        iroh_node_id: p2p.node_id().to_string(),
        lan_addrs: addresses,
        // v2 QR carries only a one-time invitation. Never the archive token.
        token: invite.code,
        server_url: None,
    };

    let json = serde_json::to_string(&payload).map_err(|e| e.to_string())?;
    let code = QrCode::new(json.as_bytes()).map_err(|e| e.to_string())?;
    let svg = code.render::<svg::Color>().min_dimensions(220, 220).build();

    Ok(QrResponse { svg, payload })
}

#[derive(Serialize)]
struct PendingDeviceView {
    request_id: String,
    node_id: String,
    label: String,
    approved: bool,
}

#[tauri::command]
async fn pending_device_pairing(
    state: tauri::State<'_, Arc<PcState>>,
) -> Result<Option<PendingDeviceView>, String> {
    let owner = state
        .owner_devices
        .read()
        .await
        .clone()
        .ok_or_else(|| "可信设备注册表尚不可用".to_string())?;
    let owner = owner.lock().await;
    Ok(owner.pending().map(|request| PendingDeviceView {
        approved: owner.is_approved(&request.request_id),
        request_id: request.request_id,
        node_id: request.node_id.to_string(),
        label: request.label,
    }))
}

#[tauri::command]
async fn approve_device_pairing(
    request_id: String,
    state: tauri::State<'_, Arc<PcState>>,
) -> Result<(), String> {
    let _operation = state.operation()?;
    let owner = state
        .owner_devices
        .read()
        .await
        .clone()
        .ok_or_else(|| "可信设备注册表尚不可用".to_string())?;
    let result = owner
        .lock()
        .await
        .approve(&request_id, DevicePermissions::READ_ONLY)
        .map_err(|e| e.to_string());
    result
}

#[tauri::command]
async fn deny_device_pairing(
    request_id: String,
    state: tauri::State<'_, Arc<PcState>>,
) -> Result<(), String> {
    let _operation = state.operation()?;
    let owner = state
        .owner_devices
        .read()
        .await
        .clone()
        .ok_or_else(|| "可信设备注册表尚不可用".to_string())?;
    if owner.lock().await.deny(&request_id) {
        Ok(())
    } else {
        Err("申请已过期或不存在".to_string())
    }
}

#[derive(Serialize)]
struct TrustedDeviceView {
    node_id: String,
    label: String,
    list: bool,
    download: bool,
    upload: bool,
    last_access_seconds_ago:Option<u64>,
    active_download_requests:usize,
}

#[derive(Serialize)]
struct PairingSnapshot {
    pending: Option<PendingDeviceView>,
    devices: Vec<TrustedDeviceView>,
}

#[tauri::command]
async fn pairing_snapshot(state: tauri::State<'_, Arc<PcState>>) -> Result<PairingSnapshot, String> {
    let owner = state.owner_devices.read().await.clone()
        .ok_or_else(|| "可信设备注册表尚不可用".to_string())?;
    let owner = owner.lock().await;
    let pending = owner.pending().map(|request| PendingDeviceView {
        approved: owner.is_approved(&request.request_id),
        request_id: request.request_id,
        node_id: request.node_id.to_string(),
        label: request.label,
    });
    let devices=trusted_device_views(&owner);
    Ok(PairingSnapshot { pending, devices })
}

#[tauri::command]
async fn trusted_devices(
    state: tauri::State<'_, Arc<PcState>>,
) -> Result<Vec<TrustedDeviceView>, String> {
    let owner = state
        .owner_devices
        .read()
        .await
        .clone()
        .ok_or_else(|| "可信设备注册表尚不可用".to_string())?;
    let owner=owner.lock().await;
    Ok(trusted_device_views(&owner))
}

fn trusted_device_views(owner:&OwnerDeviceState)->Vec<TrustedDeviceView>{
    owner.devices().into_iter().map(|device|{
        let activity=owner.activity(device.node_id);
        TrustedDeviceView{node_id:device.node_id.to_string(),label:device.label,list:device.permissions.list,download:device.permissions.download,upload:device.permissions.upload,last_access_seconds_ago:activity.last_access_seconds_ago,active_download_requests:activity.active_download_requests}
    }).collect()
}

#[tauri::command]
async fn rename_trusted_device(node_id:String,label:String,state:tauri::State<'_,Arc<PcState>>)->Result<(),String>{
    let _operation = state.operation()?;
    let node_id:NodeId=node_id.parse().map_err(|_|"无效设备身份".to_string())?;
    let owner=state.owner_devices.read().await.clone().ok_or_else(||"可信设备注册表尚不可用".to_string())?;
    let mut guard=owner.lock_owned().await;
    let result=tokio::task::spawn_blocking(move||guard.rename(node_id,&label)).await.map_err(|_|"设备备注保存失败".to_string())?.map_err(|_|"设备备注未保存；请用 1–64 个非控制字符并检查存储状态".to_string())?;
    if !result{return Err("设备已不存在或撤销".into());}Ok(())
}

#[tauri::command]
async fn revoke_trusted_device(
    node_id: String,
    state: tauri::State<'_, Arc<PcState>>,
) -> Result<(), String> {
    let _operation = state.operation()?;
    let node_id: NodeId = node_id.parse().map_err(|_| "无效设备身份".to_string())?;
    let owner = state
        .owner_devices
        .read()
        .await
        .clone()
        .ok_or_else(|| "可信设备注册表尚不可用".to_string())?;
    let mut guard = owner.lock_owned().await;
    let result = tokio::task::spawn_blocking(move || guard.revoke(node_id))
        .await
        .map_err(|_| "设备撤销任务失败".to_string())?
        .map_err(|e| e.to_string())?;
    if result {
        Ok(())
    } else {
        Err("设备不存在或已撤销".to_string())
    }
}

fn setup_tray(app: &tauri::App) -> tauri::Result<()> {
    let status_item = MenuItem::with_id(app, "sync_status", "同步状态：正在读取", false, None::<&str>)?;
    let show_item = MenuItem::with_id(app, "show", "显示主窗口", true, None::<&str>)?;
    let open_item = MenuItem::with_id(app, "open_share", "打开共享目录", false, None::<&str>)?;
    let pause_item = MenuItem::with_id(app, "toggle_pause", "暂停静默同步", false, None::<&str>)?;
    let quit_item = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&status_item, &show_item, &open_item, &pause_item, &quit_item])?;

    let mut builder = TrayIconBuilder::new()
        .menu(&menu)
        .show_menu_on_left_click(false)
        .tooltip("P2P 文档同步助手 · 状态未确认")
        .on_menu_event(|app, event| match event.id.as_ref() {
            "show" => {
                if let Some(w) = app.get_webview_window("main") {
                    let _ = w.show();
                    let _ = w.set_focus();
                    let _ = w.emit("desktop-visibility", true);
                }
            }
            "open_share" => {
                let handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    let state = handle.state::<Arc<PcState>>();
                    if locate_shared_path(None, state.inner().as_ref()).await.is_err() {
                        if let Some(w) = handle.get_webview_window("main") {
                            let _ = w.show();
                            let _ = w.set_focus();
                            let _ = w.emit("desktop-visibility", true);
                            let _ = w.emit("tray-action-status", "open_failed");
                        }
                    }
                });
            }
            "toggle_pause" => {
                let handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    let state = handle.state::<Arc<PcState>>();
                    let result = async {
                        let _operation = state.operation()?;
                        {
                            let cfg = state.config.read().await;
                            require_saved_archive_settings(&cfg)?;
                        }
                        if state.sandbox.read().await.is_none() {
                            return Err("请先配置共享目录".to_string());
                        }
                        let mgr = state.sync_manager.read().await.clone()
                            .ok_or_else(|| "同步组件正在初始化".to_string())?;
                        if !mgr.tray_queue().await.available {
                            return Err("同步状态未确认".into());
                        }
                        mgr.toggle_pause().await
                    }.await;
                    let event = match result {
                        Ok(true) => "paused",
                        Ok(false) => "resumed",
                        Err(_) => "pause_failed",
                    };
                    // Fixed allowlist only; no raw sync log or path is emitted.
                    let _ = handle.emit("tray-action-status", event);
                });
            }
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event {
                if let Some(w) = tray.app_handle().get_webview_window("main") {
                    let _ = w.show();
                    let _ = w.set_focus();
                    let _ = w.emit("desktop-visibility", true);
                }
            }
        });

    if let Some(icon) = app.default_window_icon().cloned() {
        builder = builder.icon(icon);
    }
    let tray = builder.build(app)?;
    let handle = app.handle().clone();
    // Runs while the webview is hidden. No network, filenames, URLs or tokens.
    // Only update native controls when the scalar snapshot changes.
    tauri::async_runtime::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(2));
        let mut previous = None;
        loop {
            interval.tick().await;
            let state = handle.state::<Arc<PcState>>();
            let (archive, read_only, paused) = {
                let cfg = state.config.read().await;
                (archive_is_configured(&cfg), cfg.config_read_only, cfg.sync_paused)
            };
            let has_root = state.sandbox.read().await.is_some();
            let manager = state.sync_manager.read().await.clone();
            // The queue view projects the scalar fields under its read lock;
            // the tray never even clones path or error-message fields.
            let queue = if let Some(manager) = manager {
                Some(manager.tray_queue().await)
            } else {
                None
            };
            let view = tray_policy::view(archive, has_root, read_only, paused, queue);
            if previous.as_ref() != Some(&view) {
                let menu_text = format!("状态：{}", view.status);
                let tooltip = format!("P2P 文档同步助手 · {}", view.status);
                // Retry later if any platform update failed.
                if status_item.set_text(menu_text).is_ok()
                    && tray.set_tooltip(Some(tooltip)).is_ok()
                    && open_item.set_enabled(view.open_enabled).is_ok()
                    && pause_item.set_text(view.pause_action).is_ok()
                    && pause_item.set_enabled(view.pause_enabled).is_ok()
                {
                    previous = Some(view);
                }
            }
        }
    });
    Ok(())
}

async fn install_sync_manager(state: &PcState, mgr: Arc<SyncManager>) {
    // The same lock serializes directory selection and watcher installation.
    // Always read the current sandbox, not the startup snapshot.
    let _directory_update = state.shared_root_update.lock().await;
    if let Some(sb) = state.sandbox.read().await.clone() {
        if let Err(error) = mgr.watch_directory(sb.root()).await {
            tracing::warn!("directory watcher initialization failed: {error}");
        }
    }
    *state.sync_manager.write().await = Some(mgr);
}

fn main() {
    let mut initial_cfg = load_config();
    // The first installed version may replace a portable executable at a new
    // path. Preserve an already-authorized autostart preference by pointing its
    // existing entry at the new executable. Never enable a disabled entry or
    // change startup settings when the saved config is damaged/read-only.
    if !initial_cfg.config_read_only
        && initial_cfg.autostart_enabled
        && autostart::is_autostart_enabled()
    {
        if autostart::set_autostart(true).is_err() {
            tracing::warn!("cannot refresh existing desktop autostart path");
        }
    }
    let initial_sandbox = initial_cfg
        .shared_dir
        .as_deref()
        .and_then(|p| SharedSandbox::new(p).ok())
        .filter(|sandbox| validate_share_boundary(sandbox).is_ok());

    if let Some(sb) = initial_sandbox.as_ref() {
        initial_cfg.shared_dir = sb.root().to_str().map(str::to_owned);
    }
    let state = Arc::new(PcState {
        config: Arc::new(RwLock::new(initial_cfg)),
        sandbox: Arc::new(RwLock::new(initial_sandbox.clone())),
        p2p: Arc::new(RwLock::new(None)),
        owner_devices: RwLock::new(None),
        sync_manager: RwLock::new(None),
        shared_root_update: Mutex::new(()),
        archive_download_gate: Mutex::new(()),
        history_restore: Mutex::new(None),
        history_purge: Mutex::new(None),
        lifecycle: Arc::new(RwLock::new(())),
        relay_revision: AtomicU64::new(0),
    });

    let silent_launch = std::env::args().any(|a| a == "--silent");

    tauri::Builder::default()
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(desktop_update::UpdateManager::default())
        .manage(state.clone())
        .setup(move |app| {
            setup_tray(app)?;
            desktop_update::start_periodic_check(app.handle().clone());

            if silent_launch {
                if let Some(w) = app.get_webview_window("main") {
                    let _ = w.hide();
                    let _ = w.emit("desktop-visibility", false);
                }
            }

            // Initialize iroh on Tauri's long-lived background Tokio runtime (keeps the main
            // GUI thread in STA mode for OleInitialize AND keeps iroh actor tasks alive!).
            let app_handle = app.handle().clone();
            let state_init = state.clone();
            tauri::async_runtime::spawn(async move {
                let _initializing = state_init.lifecycle.read().await;
                let result = async {
                    let (key, owner) = tokio::task::spawn_blocking(|| {
                        let key = identity::load_or_create_identity()?;
                        let owner = OwnerDeviceState::open(
                            identity::identity_directory()?.join("trusted-devices.json"),
                        )?;
                        Ok::<_, anyhow::Error>((key, owner))
                    })
                    .await??;
                    let relay = state_init.config.read().await.relay_url.clone();
                    let node = TrustedP2pNode::bind_desktop_from_bytes(&key, Some(&relay)).await?;
                    Ok::<_, anyhow::Error>((node, owner))
                }
                .await;
                match result {
                    Ok((node, owner)) => {
                        let node = Arc::new(node);
                        let owner = Arc::new(Mutex::new(owner));
                        *state_init.owner_devices.write().await = Some(owner.clone());
                        *state_init.p2p.write().await = Some(node.clone());

                        let p2p_serve = node.clone();
                        let sb_serve = state_init.sandbox.clone();
                        tauri::async_runtime::spawn(async move {
                            p2p_serve.serve(sb_serve, owner).await;
                        });

                        let mgr = SyncManager::start(
                            app_handle,
                            state_init.config.clone(),
                            state_init.sandbox.clone(),
                            state_init.lifecycle.clone(),
                            Some(node.clone()),
                        );
                        install_sync_manager(&state_init, mgr).await;
                    }
                    Err(err) => {
                        let _ = app_handle.emit(
                            "sync-status",
                            sync::SyncStatusEvent {
                                state: "error".to_string(),
                                message: format!("P2P 节点初始化失败: {err}"),
                                quota: None,
                            },
                        );
                        // Archive sync remains available when a relay or P2P
                        // identity cannot initialize. No heartbeat is emitted.
                        let mgr = SyncManager::start(
                            app_handle,
                            state_init.config.clone(),
                            state_init.sandbox.clone(),
                            state_init.lifecycle.clone(),
                            None,
                        );
                        install_sync_manager(&state_init, mgr).await;
                    }
                }
            });

            Ok(())
        })
        .on_window_event(|window, event| {
            // Minimize to system tray instead of closing the background sync daemon.
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
                let _ = window.emit("desktop-visibility", false);
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_config,
            desktop_update::desktop_update_status,
            desktop_update::check_desktop_update,
            desktop_update::install_desktop_update,
            desktop_window_visible,
            save_server_settings,
            get_relay_state,
            save_relay_settings,
            restart_client,
            choose_shared_directory,
            set_shared_directory,
            set_autostart_enabled,
            sync_now,
            sync_queue_status,
            retry_sync_pending,
            keep_remote_revision,
            copy_conflict_revision,
            preview_conflict_overwrite,
            confirm_conflict_overwrite,
            cancel_conflict_overwrite,
            toggle_sync_pause,
            list_shared_files,
            fetch_server_quota,
            list_server_files,
            download_archive_to_local,
            locate_shared_file,
            delete_server_file,
            list_archive_history,
            preview_history_restore,
            restore_history_version,
            cancel_history_restore,
            preview_history_purge,
            purge_history_version,
            get_server_cleanup_settings,
            set_server_cleanup_settings,
            list_archive_devices,
            issue_archive_device,
            revoke_archive_device,
            generate_lan_qr,
            pending_device_pairing,
            pairing_snapshot,
            approve_device_pairing,
            deny_device_pairing,
            trusted_devices,
            rename_trusted_device,
            revoke_trusted_device
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

