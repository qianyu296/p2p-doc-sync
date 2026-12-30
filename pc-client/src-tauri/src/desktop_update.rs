//! Native, signature-verified updates from our own stable GitHub releases.
//! The webview never supplies a download URL, key, path, command or installer args.
use serde::Serialize;
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_updater::{Update, UpdaterExt};
use tokio::sync::Mutex as AsyncMutex;

use super::desktop_update_policy::{
    allowed_asset, allowed_redirect, exact_selected_version, newer_stable, ENDPOINT,
};
const EVENT: &str = "desktop-update-status";
const UPDATE_LIMIT: u64 = 256 * 1024 * 1024;
const CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
const BUSY: &str = "已有更新操作正在进行";

fn build_public_key() -> Option<&'static str> {
    // Build-time input only. A developer build without a configured key may run
    // normally, but will never fetch or execute an unsigned installer.
    option_env!("DOC_SYNC_UPDATER_PUBKEY")
        .map(str::trim)
        .filter(|v| !v.is_empty())
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct UpdateStatus {
    phase: &'static str,
    current_version: String,
    latest_version: Option<String>,
    downloaded_bytes: u64,
    total_bytes: Option<u64>,
    message: &'static str,
}

impl UpdateStatus {
    fn new(phase: &'static str, current: &str, message: &'static str) -> Self {
        Self {
            phase,
            current_version: current.into(),
            latest_version: None,
            downloaded_bytes: 0,
            total_bytes: None,
            message,
        }
    }

    fn available(current: &str, latest: &str, message: &'static str) -> Self {
        let mut status = Self::new("available", current, message);
        status.latest_version = Some(latest.into());
        status
    }
}

pub(crate) struct UpdateManager {
    // Check and installation share one gate: no queued duplicate side effects.
    operation: AsyncMutex<()>,
    snapshot: Mutex<UpdateStatus>,
}

impl Default for UpdateManager {
    fn default() -> Self {
        let (phase, message) = if build_public_key().is_some() {
            ("idle", "等待检查更新")
        } else {
            (
                "disabled",
                "当前构建未配置更新签名公钥；请使用可信正式安装包",
            )
        };
        Self {
            operation: AsyncMutex::new(()),
            snapshot: Mutex::new(UpdateStatus::new(phase, env!("CARGO_PKG_VERSION"), message)),
        }
    }
}

impl UpdateManager {
    // Relaunch must not race a verified installer or its check admission.
    pub(crate) fn try_relaunch_guard(&self) -> Result<tokio::sync::MutexGuard<'_, ()>, String> {
        self.operation.try_lock().map_err(|_| "更新操作正在进行，请稍后重启".into())
    }

    fn read(&self) -> UpdateStatus {
        self.snapshot
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    fn publish(&self, app: &AppHandle, status: UpdateStatus) -> UpdateStatus {
        *self.snapshot.lock().unwrap_or_else(|p| p.into_inner()) = status.clone();
        let _ = app.emit(EVENT, &status);
        status
    }
}

async fn find_update(app: &AppHandle) -> Result<Option<Update>, &'static str> {
    let key = build_public_key().ok_or("当前构建未配置更新签名公钥")?;
    let endpoint = ENDPOINT.parse().map_err(|_| "更新配置无效")?;
    let updater = app
        .updater_builder()
        .pubkey(key)
        .endpoints(vec![endpoint])
        .map_err(|_| "更新配置无效")?
        .timeout(Duration::from_secs(25))
        // Pre-release tags are deliberately excluded from the stable channel.
        .version_comparator(|current, remote| newer_stable(&current, &remote.version))
        .configure_client(|client| {
            client.redirect(updater_http::redirect::Policy::custom(|attempt| {
                if attempt.previous().len() < 5 && allowed_redirect(attempt.url()) {
                    attempt.follow()
                } else {
                    attempt.error("invalid update redirect")
                }
            }))
        })
        .restart_after_install(true)
        .build()
        .map_err(|_| "更新配置无效")?;
    let update = updater
        .check()
        .await
        .map_err(|_| "检查更新失败，请稍后重试")?;
    if let Some(ref candidate) = update {
        if !allowed_asset(&candidate.download_url, &candidate.version)
            || candidate.signature.trim().is_empty()
        {
            return Err("更新发布信息无效，已拒绝下载安装");
        }
    }
    Ok(update)
}

async fn check(app: &AppHandle, manager: &UpdateManager) -> UpdateStatus {
    let Ok(_gate) = manager.operation.try_lock() else {
        return manager.read();
    };
    let current = app.package_info().version.to_string();
    if build_public_key().is_none() {
        return manager.publish(
            app,
            UpdateStatus::new(
                "disabled",
                &current,
                "当前构建未配置更新签名公钥；请使用可信正式安装包",
            ),
        );
    }
    manager.publish(
        app,
        UpdateStatus::new("checking", &current, "正在检查 GitHub 正式更新…"),
    );
    let result = match find_update(app).await {
        Ok(Some(update)) => UpdateStatus::available(
            &current,
            &update.version,
            "发现新版本，可下载安装并自动重启",
        ),
        Ok(None) => UpdateStatus::new("current", &current, "已是当前正式版本"),
        Err(message) => UpdateStatus::new("error", &current, message),
    };
    manager.publish(app, result)
}

pub(crate) fn start_periodic_check(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        // Independent of webview visibility, slow page loads or background timers.
        tokio::time::sleep(Duration::from_secs(3)).await;
        loop {
            let manager = app.state::<UpdateManager>();
            check(&app, &manager).await;
            tokio::time::sleep(CHECK_INTERVAL).await;
        }
    });
}

#[tauri::command]
pub(crate) fn desktop_update_status(manager: State<'_, UpdateManager>) -> UpdateStatus {
    manager.read()
}

#[tauri::command]
pub(crate) async fn check_desktop_update(
    app: AppHandle,
    manager: State<'_, UpdateManager>,
) -> Result<UpdateStatus, String> {
    Ok(check(&app, &manager).await)
}

// The plugin's `download` buffers without an application-level size limit.
// Use a bounded HTTPS byte stream, then verify using *the official updater*;
// the installer is never written/executed by our webview or custom shell code.
async fn download_verified(
    app: &AppHandle,
    manager: &UpdateManager,
    update: &Update,
) -> Result<Vec<u8>, &'static str> {
    let version = update.version.clone();
    let current = update.current_version.clone();
    let mut status = UpdateStatus::available(&current, &version, "正在下载安装包…");
    status.phase = "downloading";
    manager.publish(app, status.clone());
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(600))
        .connect_timeout(Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() < 5 && allowed_redirect(attempt.url()) {
                attempt.follow()
            } else {
                attempt.error("invalid update redirect")
            }
        }))
        .user_agent(concat!("P2P-Doc-Sync/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|_| "无法初始化下载")?;
    let mut response = client
        .get(update.download_url.clone())
        .send()
        .await
        .map_err(|_| "下载安装包失败，请重试")?;
    if !response.status().is_success() || !allowed_redirect(response.url()) {
        return Err("下载安装包失败，请重试");
    }
    let expected = response.content_length();
    if expected.is_some_and(|n| n == 0 || n > UPDATE_LIMIT) {
        return Err("安装包大小无效，已取消更新");
    }
    status.total_bytes = expected;
    manager.publish(app, status.clone());
    let mut bytes = Vec::new();
    let mut emitted = Instant::now();
    loop {
        let next = tokio::time::timeout(Duration::from_secs(30), response.chunk())
            .await
            .map_err(|_| "下载安装包超时，请重试")?
            .map_err(|_| "下载安装包失败，请重试")?;
        let Some(chunk) = next else {
            break;
        };
        let next_size = (bytes.len() as u64).saturating_add(chunk.len() as u64);
        if next_size > UPDATE_LIMIT || expected.is_some_and(|n| next_size > n) {
            return Err("安装包大小无效，已取消更新");
        }
        bytes.extend_from_slice(&chunk);
        status.downloaded_bytes = next_size;
        if emitted.elapsed() >= Duration::from_millis(150) {
            manager.publish(app, status.clone());
            emitted = Instant::now();
        }
    }
    if bytes.is_empty() || expected.is_some_and(|n| n != bytes.len() as u64) {
        return Err("安装包不完整，已取消更新");
    }
    status.phase = "verifying";
    status.total_bytes = Some(bytes.len() as u64);
    status.downloaded_bytes = bytes.len() as u64;
    status.message = "正在验证安装包签名及版本…";
    manager.publish(app, status);
    update
        .verify(&bytes)
        .map_err(|_| "安装包签名或版本验证失败，未安装")?;
    Ok(bytes)
}

#[tauri::command]
pub(crate) async fn install_desktop_update(
    app: AppHandle,
    manager: State<'_, UpdateManager>,
    expected_version: String,
) -> Result<(), String> {
    let _gate = manager.operation.try_lock().map_err(|_| BUSY.to_string())?;
    let previous = manager.read();
    // A click can only approve the precise version that was shown. If a newer
    // version was released meanwhile, refresh the UI and require another click.
    if !exact_selected_version(
        previous.phase,
        previous.latest_version.as_deref(),
        &expected_version,
    ) {
        return Err("请先检查并确认新版本".into());
    }
    let current = app.package_info().version.to_string();
    let mut status = UpdateStatus::available(&current, &expected_version, "正在重新确认更新版本…");
    status.phase = "checking";
    manager.publish(&app, status);
    let update = match find_update(&app).await {
        Ok(Some(update)) if update.version == expected_version => update,
        Ok(Some(update)) => {
            manager.publish(
                &app,
                UpdateStatus::available(
                    &current,
                    &update.version,
                    "发布版本已变化，请确认新的版本后再更新",
                ),
            );
            return Err("发布版本已变化，请重新确认".into());
        }
        Ok(None) => {
            manager.publish(
                &app,
                UpdateStatus::new("current", &current, "该更新不再可用"),
            );
            return Err("该更新不再可用".into());
        }
        Err(message) => {
            manager.publish(
                &app,
                UpdateStatus::available(&current, &expected_version, message),
            );
            return Err(message.into());
        }
    };
    let bytes = match download_verified(&app, &manager, &update).await {
        Ok(bytes) => bytes,
        Err(message) => {
            manager.publish(
                &app,
                UpdateStatus::available(&current, &expected_version, message),
            );
            return Err(message.into());
        }
    };
    // Updating exits the process; the sync queue and configuration are already
    // durable and the same current-user AppData state is used after restart.
    // The updater verifies the signature AGAIN, starts the per-user NSIS
    // installer in passive upgrade mode, exits and requests app restart.
    let mut status = UpdateStatus::available(
        &current,
        &expected_version,
        "安装包验证通过，正在升级并重新启动…",
    );
    status.phase = "installing";
    status.total_bytes = Some(bytes.len() as u64);
    status.downloaded_bytes = bytes.len() as u64;
    manager.publish(&app, status);
    if update.install(&bytes).is_err() {
        let message = "无法启动已验证的安装包，未完成更新，请重试";
        manager.publish(
            &app,
            UpdateStatus::available(&current, &expected_version, message),
        );
        return Err(message.into());
    }
    Ok(())
}
