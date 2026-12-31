mod download_jobs;

use chrono::Utc;
use serde::Serialize;
use shared_core::{
    download_cancel::{DownloadCancelCleanupFailed, DownloadCancellation, DownloadCancelled},
    p2p::select_download_route,
    trusted_p2p::{
        validate_private_relay, ClaimResult, DownloadPhase, DownloadProgress, TrustedP2pNode,
    },
    LanQrPayload, PeerReachability, PeerStatus,
};
use std::ffi::{CStr, CString};
use std::os::raw::c_char;
use std::path::Path;
use std::sync::{Arc, OnceLock};

#[derive(Serialize)]
struct FfiResult<T: Serialize> {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

fn ok_json<T: Serialize>(data: T) -> *mut c_char {
    let payload = FfiResult {
        ok: true,
        data: Some(data),
        error: None,
    };
    let s = serde_json::to_string(&payload)
        .unwrap_or_else(|_| r#"{"ok":false,"error":"serialize error"}"#.into());
    CString::new(s).unwrap().into_raw()
}

fn err_json(msg: impl Into<String>) -> *mut c_char {
    let payload: FfiResult<()> = FfiResult {
        ok: false,
        data: None,
        error: Some(msg.into()),
    };
    let s = serde_json::to_string(&payload)
        .unwrap_or_else(|_| r#"{"ok":false,"error":"serialize error"}"#.into());
    CString::new(s).unwrap().into_raw()
}

fn read_c_str(ptr: *const c_char) -> Result<String, String> {
    if ptr.is_null() {
        return Err("null string pointer".to_string());
    }
    unsafe { CStr::from_ptr(ptr) }
        .to_str()
        .map(|s| s.to_string())
        .map_err(|e| format!("invalid utf-8: {e}"))
}

fn runtime() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("failed to build tokio runtime for mobile-core")
    })
}

static NODE_KEY: OnceLock<[u8; 32]> = OnceLock::new();
static NODE_RELAY: OnceLock<Option<String>> = OnceLock::new();

fn normalized_relay(raw: &str) -> Result<Option<String>, String> {
    if raw.trim().is_empty() {
        return Ok(None);
    }
    validate_private_relay(raw.trim())
        .map(|url| Some(url.to_string()))
        .map_err(|_| "请输入自建 HTTPS 中继地址，禁止内置公共中继".to_string())
}

/// # Safety
/// Every non-null string pointer must refer to a valid, readable,
/// NUL-terminated string for the duration of this call.
#[no_mangle]
pub unsafe extern "C" fn mobile_core_validate_relay_url(value: *const c_char) -> *mut c_char {
    std::panic::catch_unwind(
        || match read_c_str(value).and_then(|raw| normalized_relay(&raw)) {
            Ok(relay) => ok_json(relay.unwrap_or_default()),
            Err(error) => err_json(error),
        },
    )
    .unwrap_or_else(|_| err_json("invalid relay configuration"))
}

/// # Safety
/// Every non-null string pointer must refer to a valid, readable,
/// NUL-terminated string for the duration of this call.
#[no_mangle]
pub unsafe extern "C" fn mobile_core_set_relay_url(value: *const c_char) -> *mut c_char {
    std::panic::catch_unwind(|| {
        let relay = match read_c_str(value).and_then(|raw| normalized_relay(&raw)) {
            Ok(value) => value,
            Err(error) => return err_json(error),
        };
        if NODE_RELAY.set(relay.clone()).is_err() && NODE_RELAY.get() != Some(&relay) {
            return err_json("中继配置已初始化，需彻底关闭并重新打开应用");
        }
        ok_json(relay.unwrap_or_default())
    })
    .unwrap_or_else(|_| err_json("relay initialization failed"))
}

/// Best-effort cleanup of the dedicated private P2P partial-cache root.
/// Call from a worker isolate, not the Flutter UI thread.
/// # Safety
/// The pointer must refer to a valid readable NUL-terminated UTF-8 string
/// identifying the app's private cache directory for this call.
#[no_mangle]
pub unsafe extern "C" fn mobile_core_prune_resume_cache(root: *const c_char) -> *mut c_char {
    std::panic::catch_unwind(|| match read_c_str(root) {
        Ok(value) if Path::new(&value).is_absolute()
            && Path::new(&value).file_name().is_some_and(|name| name == "p2p-resume") =>
        {
            match shared_core::prune_resume_cache(Path::new(&value)) {
                Ok(()) => ok_json(()),
                Err(_) => err_json("resume cache maintenance failed"),
            }
        }
        _ => err_json("invalid private resume cache path"),
    })
    .unwrap_or_else(|_| err_json("resume cache maintenance failed"))
}

/// Return the effective process-level configuration after Activity recreation.
#[no_mangle]
pub extern "C" fn mobile_core_active_relay_url() -> *mut c_char {
    ok_json(NODE_RELAY.get().cloned().flatten().unwrap_or_default())
}

#[no_mangle]
pub extern "C" fn mobile_core_local_node_id() -> *mut c_char {
    std::panic::catch_unwind(|| match NODE_KEY.get() {
        Some(key) => {
            let id = shared_core::trusted_p2p::public_node_id(key);
            ok_json(id)
        }
        None => err_json("设备身份尚未初始化"),
    })
    .unwrap_or_else(|_| err_json("node identity unavailable"))
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum DialHints {
    Lan(Vec<String>),
    Fresh(PeerReachability),
}

fn dial_timeout(hints: &DialHints) -> std::time::Duration {
    std::time::Duration::from_secs(match hints {
        DialHints::Lan(_) => 2,
        DialHints::Fresh(_) => 10,
    })
}

async fn dial_node(
    node: &TrustedP2pNode,
    id: &str,
    hints: &DialHints,
) -> anyhow::Result<shared_core::trusted_p2p::TrustedSession> {
    match hints {
        DialHints::Lan(addresses) => node.connect_by_id(id, addresses).await,
        DialHints::Fresh(hints) => node.connect_by_reachability(id, hints).await,
    }
}

fn configure_node_key(key: [u8; 32]) -> Result<(), String> {
    if NODE_KEY.set(key).is_err() && NODE_KEY.get() != Some(&key) {
        return Err("device identity already initialized; restart required".to_string());
    }
    Ok(())
}

/// Flutter must load a protected identity from platform secure storage first.
/// No random ephemeral fallback when protected identity is unavailable.
///
/// # Safety
/// Caller provides a readable buffer of exactly 32 bytes for the duration of
/// this call, along with its length. The returned JSON string is owned by Rust.
#[no_mangle]
pub unsafe extern "C" fn mobile_core_set_node_key(bytes: *const u8, len: usize) -> *mut c_char {
    std::panic::catch_unwind(|| {
        if bytes.is_null() || len != 32 {
            return err_json("invalid device identity buffer");
        }
        let mut key = [0u8; 32];
        // SAFETY: caller guarantees the readable buffer above.
        key.copy_from_slice(unsafe { std::slice::from_raw_parts(bytes, len) });
        match configure_node_key(key) {
            Ok(()) => ok_json(serde_json::json!({"initialized": true})),
            Err(error) => err_json(&error),
        }
    })
    .unwrap_or_else(|_| err_json("identity initialization failed"))
}

fn p2p_node() -> Result<Arc<TrustedP2pNode>, String> {
    static NODE: OnceLock<Arc<TrustedP2pNode>> = OnceLock::new();
    static INIT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let key = NODE_KEY
        .get()
        .ok_or_else(|| "protected identity not initialized".to_string())?;
    if let Some(node) = NODE.get() {
        return Ok(node.clone());
    }
    let _guard = INIT_LOCK
        .lock()
        .map_err(|_| "identity lock unavailable".to_string())?;
    if let Some(node) = NODE.get() {
        return Ok(node.clone());
    }
    let relay = NODE_RELAY.get_or_init(|| None);
    let node = runtime()
        .block_on(TrustedP2pNode::bind_from_bytes_with_relay(
            key,
            relay.as_deref(),
        ))
        .map(Arc::new)
        .map_err(|e| e.to_string())?;
    let _ = NODE.set(node.clone());
    Ok(node)
}

/// Called when Android resumes after a possible network transition.
#[no_mangle]
pub extern "C" fn mobile_core_network_changed() -> *mut c_char {
    std::panic::catch_unwind(|| match p2p_node() {
        Ok(node) => {
            runtime().block_on(node.network_changed());
            ok_json(true)
        }
        Err(error) => err_json(error),
    })
    .unwrap_or_else(|_| err_json("network refresh failed"))
}

/// Frees a C string previously returned by any `mobile_core_*` function.
///
/// # Safety
/// Pointer must be null or an unfreed Rust-owned result from this library.
#[no_mangle]
pub unsafe extern "C" fn mobile_core_free_string(ptr: *mut c_char) {
    if !ptr.is_null() {
        unsafe {
            let _ = CString::from_raw(ptr);
        }
    }
}

/// Returns version metadata for confirming the Rust core `.so` loaded properly.
#[no_mangle]
pub extern "C" fn mobile_core_version() -> *mut c_char {
    ok_json(serde_json::json!({
        "name": "mobile-core",
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

/// Validates and parses a LAN pairing QR code JSON payload using `shared_core::LanQrPayload`.
/// # Safety
/// Every non-null string pointer must refer to a valid, readable,
/// NUL-terminated string for the duration of this call.
#[no_mangle]
pub unsafe extern "C" fn mobile_core_parse_qr(qr_json: *const c_char) -> *mut c_char {
    std::panic::catch_unwind(|| {
        let raw = match read_c_str(qr_json) {
            Ok(s) => s,
            Err(e) => return err_json(e),
        };
        match serde_json::from_str::<LanQrPayload>(&raw) {
            Ok(payload) => ok_json(payload),
            Err(e) => err_json(format!("二维码内容无效: {e}")),
        }
    })
    .unwrap_or_else(|_| err_json("panic in mobile_core_parse_qr"))
}

/// Computes the preferred download route (`LanDirect` | `WanP2p` | `ServerArchive`).
/// # Safety
/// Every non-null string pointer must refer to a valid, readable,
/// NUL-terminated string for the duration of this call.
#[no_mangle]
pub unsafe extern "C" fn mobile_core_select_route(
    has_lan_peer: bool,
    pc_online: bool,
    device_id: *const c_char,
    node_id: *const c_char,
) -> *mut c_char {
    std::panic::catch_unwind(|| {
        let dev = read_c_str(device_id).unwrap_or_default();
        let nid = read_c_str(node_id).unwrap_or_default();
        let status = if !nid.is_empty() {
            Some(PeerStatus {
                device_id: dev,
                iroh_node_id: nid,
                online: pc_online,
                last_seen: Utc::now(),
                reachability: PeerReachability::default(),
            })
        } else {
            None
        };
        let route = select_download_route(has_lan_peer, status.as_ref());
        ok_json(route)
    })
    .unwrap_or_else(|_| err_json("panic in mobile_core_select_route"))
}

/// Present a one-time v2 invite. The desktop owner must confirm the
/// authenticated phone NodeId before any long-lived credential is created.
/// # Safety
/// Every non-null string pointer must refer to a valid, readable,
/// NUL-terminated string for the duration of this call.
#[no_mangle]
pub unsafe extern "C" fn mobile_core_request_device_pairing(
    node_id: *const c_char,
    lan_addrs_json: *const c_char,
    invite: *const c_char,
    label: *const c_char,
) -> *mut c_char {
    std::panic::catch_unwind(|| {
        let (Ok(node_id), Ok(addrs_raw), Ok(invite), Ok(label)) = (
            read_c_str(node_id),
            read_c_str(lan_addrs_json),
            read_c_str(invite),
            read_c_str(label),
        ) else {
            return err_json("invalid pairing arguments");
        };
        let Ok(addrs) = serde_json::from_str::<Vec<String>>(&addrs_raw) else {
            return err_json("invalid LAN addresses");
        };
        let node = match p2p_node() {
            Ok(node) => node,
            Err(_) => return err_json("protected P2P identity unavailable"),
        };
        let result = runtime().block_on(async {
            let session = node.connect_by_id(&node_id, &addrs).await?;
            session.request_pair(&invite, &label).await
        });
        match result {
            Ok(request_id) => ok_json(serde_json::json!({
                "request_id": request_id,
                "device_node_id": node.node_id().to_string()
            })),
            Err(_) => {
                err_json("trusted pairing request failed; verify invite and LAN connectivity")
            }
        }
    })
    .unwrap_or_else(|_| err_json("pairing request failed"))
}

/// # Safety
/// Every non-null string pointer must refer to a valid, readable,
/// NUL-terminated string for the duration of this call.
#[no_mangle]
pub unsafe extern "C" fn mobile_core_claim_device_pairing(
    node_id: *const c_char,
    lan_addrs_json: *const c_char,
    request_id: *const c_char,
) -> *mut c_char {
    std::panic::catch_unwind(|| {
        let (Ok(node_id), Ok(addrs_raw), Ok(request_id)) = (
            read_c_str(node_id),
            read_c_str(lan_addrs_json),
            read_c_str(request_id),
        ) else {
            return err_json("invalid claim arguments");
        };
        let Ok(addrs) = serde_json::from_str::<Vec<String>>(&addrs_raw) else {
            return err_json("invalid LAN addresses");
        };
        let node = match p2p_node() {
            Ok(node) => node,
            Err(_) => return err_json("protected P2P identity unavailable"),
        };
        let result = runtime().block_on(async {
            let session = node.connect_by_id(&node_id, &addrs).await?;
            session.claim(&request_id).await
        });
        match result {
            Ok(ClaimResult::Waiting) => ok_json(serde_json::json!({"status": "waiting"})),
            Ok(ClaimResult::Granted { token, device }) => ok_json(serde_json::json!({
                "status": "granted", "token": token,
                "device_node_id": device.node_id.to_string(),
                "permissions": device.permissions
            })),
            Err(_) => {
                err_json("trusted pairing claim rejected or expired; generate a fresh invite")
            }
        }
    })
    .unwrap_or_else(|_| err_json("pairing claim failed"))
}

/// Lists files inside the PC's shared sandbox via `iroh` QUIC P2P.
/// # Safety
/// Every non-null string pointer must refer to a valid, readable,
/// NUL-terminated string for the duration of this call.
#[no_mangle]
pub unsafe extern "C" fn mobile_core_p2p_list_files(
    node_id: *const c_char,
    lan_addrs_json: *const c_char,
    token: *const c_char,
) -> *mut c_char {
    std::panic::catch_unwind(|| {
        let node_id = match read_c_str(node_id) {
            Ok(s) => s,
            Err(e) => return err_json(e),
        };
        let addrs_raw = match read_c_str(lan_addrs_json) {
            Ok(s) => s,
            Err(e) => return err_json(e),
        };
        let token = match read_c_str(token) {
            Ok(s) => s,
            Err(e) => return err_json(e),
        };
        let addrs: DialHints = match serde_json::from_str(&addrs_raw) {
            Ok(hints) => hints,
            Err(_) => return err_json("invalid peer address hints"),
        };

        let node = match p2p_node() {
            Ok(n) => n,
            Err(e) => return err_json(format!("P2P 初始化失败: {e}")),
        };

        let result = runtime().block_on(async {
            let session =
                tokio::time::timeout(dial_timeout(&addrs), dial_node(&node, &node_id, &addrs))
                    .await
                    .map_err(|_| anyhow::anyhow!("P2P 连接超时"))??;
            session.list_with_observation(&token).await
        });

        match result {
            Ok((files, transport)) => {
                ok_json(serde_json::json!({"files":files,"transport":transport}))
            }
            Err(e) => err_json(e.to_string()),
        }
    })
    .unwrap_or_else(|_| err_json("panic in mobile_core_p2p_list_files"))
}

/// Downloads a file from the PC via `iroh` QUIC P2P directly to `dest_path`.
/// # Safety
/// Every non-null string pointer must refer to a valid, readable,
/// NUL-terminated string for the duration of this call.
#[no_mangle]
pub unsafe extern "C" fn mobile_core_p2p_download_file(
    node_id: *const c_char,
    lan_addrs_json: *const c_char,
    token: *const c_char,
    relative_path: *const c_char,
    dest_path: *const c_char,
) -> *mut c_char {
    std::panic::catch_unwind(|| {
        let (Ok(node_id), Ok(addrs_raw), Ok(token), Ok(relative_path), Ok(dest_path)) = (
            read_c_str(node_id),
            read_c_str(lan_addrs_json),
            read_c_str(token),
            read_c_str(relative_path),
            read_c_str(dest_path),
        ) else {
            return err_json("invalid arguments");
        };
        run_p2p_download(
            node_id,
            addrs_raw,
            token,
            relative_path,
            dest_path,
            DownloadRuntimeOptions::default(),
        )
    })
    .unwrap_or_else(|_| err_json("panic in mobile_core_p2p_download_file"))
}

/// Current Flutter clients supply a separate private cache root. Older ABI
/// download remains full and verified, not a silent downgrade of this call.
/// # Safety
/// All non-null string pointers must be readable and NUL-terminated throughout the call.
#[no_mangle]
pub unsafe extern "C" fn mobile_core_p2p_download_resumable(
    node_id: *const c_char,
    lan_addrs_json: *const c_char,
    token: *const c_char,
    relative_path: *const c_char,
    dest_path: *const c_char,
    private_cache: *const c_char,
) -> *mut c_char {
    std::panic::catch_unwind(|| {
        let (Ok(node_id), Ok(addrs_raw), Ok(token), Ok(relative_path), Ok(dest_path), Ok(cache)) = (
            read_c_str(node_id),
            read_c_str(lan_addrs_json),
            read_c_str(token),
            read_c_str(relative_path),
            read_c_str(dest_path),
            read_c_str(private_cache),
        ) else {
            return err_json("invalid resumable download arguments");
        };
        if !Path::new(&cache).is_absolute() {
            return err_json("invalid private cache path");
        }
        run_p2p_download(
            node_id,
            addrs_raw,
            token,
            relative_path,
            dest_path,
            DownloadRuntimeOptions {
                private_cache: Some(cache),
                ..Default::default()
            },
        )
    })
    .unwrap_or_else(|_| err_json("panic in resumable P2P download"))
}

/// Progress conveys actual bytes written to private staging and final publication.
/// The optional callback must remain callable until this function returns. It
/// receives numeric data only (never credentials, paths, or remote content).
/// # Safety
/// All string pointers must be readable and NUL-terminated; a non-null callback
/// must remain valid and callable from the native transfer thread.
#[no_mangle]
pub unsafe extern "C" fn mobile_core_p2p_download_resumable_with_progress(
    node_id: *const c_char,
    lan_addrs_json: *const c_char,
    token: *const c_char,
    relative_path: *const c_char,
    dest_path: *const c_char,
    private_cache: *const c_char,
    callback: Option<extern "C" fn(u64, u64, u64, u8)>,
) -> *mut c_char {
    std::panic::catch_unwind(|| {
        let (Ok(node_id), Ok(addrs_raw), Ok(token), Ok(relative_path), Ok(dest_path), Ok(cache)) = (
            read_c_str(node_id),
            read_c_str(lan_addrs_json),
            read_c_str(token),
            read_c_str(relative_path),
            read_c_str(dest_path),
            read_c_str(private_cache),
        ) else {
            return err_json("invalid resumable download arguments");
        };
        if !Path::new(&cache).is_absolute() {
            return err_json("invalid private cache path");
        }
        run_p2p_download(
            node_id,
            addrs_raw,
            token,
            relative_path,
            dest_path,
            DownloadRuntimeOptions {
                private_cache: Some(cache),
                progress: callback,
                ..Default::default()
            },
        )
    })
    .unwrap_or_else(|_| err_json("panic in resumable P2P progress download"))
}

/// Register an opaque local job before dispatching its blocking worker.
/// Return zero when the bounded registry is busy or exhausted.
#[no_mangle]
pub extern "C" fn mobile_core_download_job_create() -> u64 {
    std::panic::catch_unwind(download_jobs::create).unwrap_or(0)
}

/// Request cancellation from another FFI caller (typically the Flutter main
/// isolate). Returns 1 when accepted, or already requested; 0 is unknown or
/// too late. Native cleanup is performed only by the worker holding the lease.
#[no_mangle]
pub extern "C" fn mobile_core_download_job_cancel(job_id: u64) -> u8 {
    std::panic::catch_unwind(|| u8::from(download_jobs::cancel(job_id))).unwrap_or(0)
}

/// Release an unstarted registration, for example if launching the worker
/// failed. Active/finished/unknown IDs are safe no-ops. Active workers remove
/// their own entry only after the synchronous FFI call exits.
#[no_mangle]
pub extern "C" fn mobile_core_download_job_release(job_id: u64) -> u8 {
    std::panic::catch_unwind(|| u8::from(download_jobs::release(job_id))).unwrap_or(0)
}

fn cancelled_json(cleanup_failed: bool) -> *mut c_char {
    let json = if cleanup_failed {
        r#"{"ok":false,"error":"download cancellation cleanup failed","code":"cancel_cleanup_failed"}"#
    } else {
        r#"{"ok":false,"error":"download cancelled","code":"cancelled"}"#
    };
    CString::new(json)
        .expect("constant JSON contains no NUL")
        .into_raw()
}

/// New local cancellable ABI. Existing resumable and progress ABIs remain
/// compatible. The callback may have in-flight notifications when a request
/// is accepted; the caller must ignore queued progress for cancelled jobs.
/// # Safety
/// Every string pointer must be readable and NUL-terminated throughout the
/// call. A non-null progress callback must remain callable until this call
/// returns, including all cleanup after cancellation.
#[no_mangle]
pub unsafe extern "C" fn mobile_core_p2p_download_resumable_cancellable(
    job_id: u64,
    node_id: *const c_char,
    lan_addrs_json: *const c_char,
    token: *const c_char,
    relative_path: *const c_char,
    dest_path: *const c_char,
    private_cache: *const c_char,
    callback: Option<extern "C" fn(u64, u64, u64, u8)>,
) -> *mut c_char {
    let Some(job) = download_jobs::claim(job_id) else {
        return err_json("unknown or already active download job");
    };
    let control = job.control();
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if control.is_cancelled() {
            return cancelled_json(false);
        }
        let (Ok(node_id), Ok(addrs_raw), Ok(token), Ok(relative_path), Ok(dest_path), Ok(cache)) = (
            read_c_str(node_id),
            read_c_str(lan_addrs_json),
            read_c_str(token),
            read_c_str(relative_path),
            read_c_str(dest_path),
            read_c_str(private_cache),
        ) else {
            return if control.cancellation_won_failure() {
                cancelled_json(false)
            } else {
                err_json("invalid resumable download arguments")
            };
        };
        if !Path::new(&cache).is_absolute() {
            return if control.cancellation_won_failure() {
                cancelled_json(false)
            } else {
                err_json("invalid private cache path")
            };
        }
        run_p2p_download(
            node_id,
            addrs_raw,
            token,
            relative_path,
            dest_path,
            DownloadRuntimeOptions {
                private_cache: Some(cache),
                progress: callback,
                control: Some(control),
            },
        )
    }))
    .unwrap_or_else(|_| {
        // Unwinding is not proof that scope cleanup completed. Never claim a
        // clean cancellation or start a fallback on a cancelled panic.
        if control.cancellation_won_failure() {
            cancelled_json(true)
        } else {
            err_json("panic in resumable P2P download")
        }
    })
}

#[derive(Default)]
struct DownloadRuntimeOptions<'a> {
    private_cache: Option<String>,
    progress: Option<extern "C" fn(u64, u64, u64, u8)>,
    control: Option<&'a DownloadCancellation>,
}

fn run_p2p_download(
    node_id: String,
    addrs_raw: String,
    token: String,
    relative_path: String,
    dest_path: String,
    options: DownloadRuntimeOptions<'_>,
) -> *mut c_char {
    let DownloadRuntimeOptions {
        private_cache,
        progress,
        control,
    } = options;
    // Legacy calls use the same verification path, with no external job ID.
    let unregistered = DownloadCancellation::new();
    let control = control.unwrap_or(&unregistered);
    let result = (|| -> anyhow::Result<_> {
        control.check()?;
        let addrs: DialHints = serde_json::from_str(&addrs_raw)
            .map_err(|_| anyhow::anyhow!("invalid peer address hints"))?;
        // Global protected endpoint initialization is not owned by any one
        // download, so do not abort it while another caller may use it.
        let node = p2p_node().map_err(|e| anyhow::anyhow!("P2P 初始化失败: {e}"))?;
        control.check()?;
        runtime().block_on(async {
            let connect_started = std::time::Instant::now();
            let session = control
                .network(async {
                    tokio::time::timeout(dial_timeout(&addrs), dial_node(&node, &node_id, &addrs))
                        .await
                        .map_err(|_| anyhow::anyhow!("P2P 连接超时"))?
                })
                .await?;
            let connect_ms = connect_started.elapsed().as_millis().min(u64::MAX as u128) as u64;
            let receipt = if let Some(cache) = private_cache.as_deref() {
                let mut last = std::time::Instant::now();
                let mut phase: Option<DownloadPhase> = None;
                session
                    .download_resumable_cancellable_with_progress(
                        &token,
                        &relative_path,
                        Path::new(&dest_path),
                        Path::new(cache),
                        control,
                        |p: DownloadProgress| {
                            if let Some(callback) = progress {
                                if !control.is_cancelled()
                                    && (phase != Some(p.phase)
                                        || last.elapsed() >= std::time::Duration::from_millis(250))
                                {
                                    last = std::time::Instant::now();
                                    phase = Some(p.phase);
                                    callback(
                                        p.written_bytes,
                                        p.total_bytes,
                                        p.resumed_bytes,
                                        p.phase as u8,
                                    );
                                }
                            }
                        },
                    )
                    .await?
            } else {
                session
                    .download_with_receipt(&token, &relative_path, Path::new(&dest_path))
                    .await?
            };
            Ok((receipt, connect_ms))
        })
    })();

    match result {
        Ok((receipt, connect_ms)) => {
            control.finish();
            ok_json(serde_json::json!({
                "dest_path": dest_path,
                "size_bytes": receipt.size_bytes,
                "resumed_bytes": receipt.resumed_bytes,
                "sha256": receipt.sha256,
                "elapsed_ms": receipt.elapsed_ms,
                "connect_ms": connect_ms,
                "transport": receipt.transport,
            }))
        }
        Err(error) => {
            let cleanup_failed = error
                .downcast_ref::<DownloadCancelCleanupFailed>()
                .is_some();
            // The locked cache implementation already decides failure vs
            // cancellation and performs cleanup. Early failures (before
            // cache acquisition) contend here and have no owned staging.
            let cancelled = cleanup_failed
                || error.downcast_ref::<DownloadCancelled>().is_some()
                || control.cancellation_won_failure();
            control.finish();
            if cancelled {
                cancelled_json(cleanup_failed)
            } else {
                err_json(error.to_string())
            }
        }
    }
}

/// Existing ABI callers receive an explicit fail-closed error until secure,
/// atomic upload and directory-race protections are implemented for v2.
/// # Safety
/// Every non-null string pointer must refer to a valid, readable,
/// NUL-terminated string for the duration of this call.
#[no_mangle]
pub unsafe extern "C" fn mobile_core_p2p_upload_file(
    _node_id: *const c_char,
    _lan_addrs_json: *const c_char,
    _token: *const c_char,
    _local_path: *const c_char,
) -> *mut c_char {
    err_json("trusted v2 is read-only; secure upload is not yet enabled")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellable_download_abi_prestart_cancel_is_typed_and_one_shot() {
        fn decode(ptr: *mut c_char) -> serde_json::Value {
            let raw = unsafe { CStr::from_ptr(ptr) }.to_str().unwrap().to_owned();
            unsafe { mobile_core_free_string(ptr) };
            serde_json::from_str(&raw).unwrap()
        }
        extern "C" fn forbidden_progress(_: u64, _: u64, _: u64, _: u8) {
            // No callback is permitted for a job cancelled before launch.
            // Count via a process atomic, not a panic across FFI.
            CALLBACKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        static CALLBACKS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        CALLBACKS.store(0, std::sync::atomic::Ordering::Relaxed);
        let id = mobile_core_download_job_create();
        assert_ne!(id, 0);
        assert_eq!(mobile_core_download_job_cancel(id), 1);
        assert_eq!(mobile_core_download_job_cancel(id), 1);
        let result = decode(unsafe {
            mobile_core_p2p_download_resumable_cancellable(
                id,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                Some(forbidden_progress),
            )
        });
        assert_eq!(result["ok"], false);
        assert_eq!(result["code"], "cancelled");
        assert_eq!(CALLBACKS.load(std::sync::atomic::Ordering::Relaxed), 0);
        assert_eq!(mobile_core_download_job_cancel(id), 0);
        assert_eq!(mobile_core_download_job_release(id), 0);
        let stale = decode(unsafe {
            mobile_core_p2p_download_resumable_cancellable(
                id,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                None,
            )
        });
        assert_eq!(stale["ok"], false);
        assert!(stale.get("code").is_none());

        let abandoned = mobile_core_download_job_create();
        assert_ne!(abandoned, 0);
        assert_eq!(mobile_core_download_job_release(abandoned), 1);
        assert_eq!(mobile_core_download_job_cancel(abandoned), 0);

        let invalid = mobile_core_download_job_create();
        let result = decode(unsafe {
            mobile_core_p2p_download_resumable_cancellable(
                invalid,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                None,
            )
        });
        assert_eq!(result["ok"], false);
        assert!(result.get("code").is_none());
        assert_eq!(mobile_core_download_job_release(invalid), 0);
    }

    #[test]
    fn private_relay_config_and_fresh_hints_are_explicit() {
        assert_eq!(normalized_relay("").unwrap(), None);
        assert_eq!(
            normalized_relay("https://relay.example.test")
                .unwrap()
                .as_deref(),
            Some("https://relay.example.test/")
        );
        assert!(normalized_relay("http://relay.example.test").is_err());
        assert!(matches!(
            serde_json::from_str::<DialHints>(r#"["192.168.1.5:1234"]"#).unwrap(),
            DialHints::Lan(_)
        ));
        let fresh = r#"{"wire":1,"direct_addrs":["192.168.1.5:1234"],"relay_url":"https://relay.example.test"}"#;
        assert!(matches!(
            serde_json::from_str::<DialHints>(fresh).unwrap(),
            DialHints::Fresh(_)
        ));
        assert!(
            serde_json::from_str::<DialHints>(r#"{"wire":1,"token":"not an address"}"#).is_err()
        );
    }

    #[test]
    fn stale_lan_probe_is_bounded_without_shortening_fresh_connect_budget() {
        assert_eq!(dial_timeout(&DialHints::Lan(vec![])).as_secs(), 2);
        assert_eq!(
            dial_timeout(&DialHints::Fresh(PeerReachability::default())).as_secs(),
            10
        );
    }

    #[test]
    fn native_relay_configuration_survives_activity_recreation() {
        let original = CString::new("https://relay.example.test").unwrap();
        let changed = CString::new("https://new-relay.example.test").unwrap();
        for (value, success) in [(&original, true), (&original, true), (&changed, false)] {
            let ptr = unsafe { mobile_core_set_relay_url(value.as_ptr()) };
            let payload: serde_json::Value =
                serde_json::from_str(unsafe { CStr::from_ptr(ptr) }.to_str().unwrap()).unwrap();
            assert_eq!(payload["ok"], success);
            unsafe { mobile_core_free_string(ptr) };
        }
        let ptr = mobile_core_active_relay_url();
        let payload: serde_json::Value =
            serde_json::from_str(unsafe { CStr::from_ptr(ptr) }.to_str().unwrap()).unwrap();
        assert_eq!(payload["data"], "https://relay.example.test/");
        unsafe { mobile_core_free_string(ptr) };
    }

    #[test]
    fn node_key_ffi_refuses_invalid_length_and_identity_replacement() {
        assert!(configure_node_key([11u8; 32]).is_ok());
        assert!(configure_node_key([11u8; 32]).is_ok());
        assert!(configure_node_key([12u8; 32]).is_err());
        let bad = unsafe { mobile_core_set_node_key(std::ptr::null(), 31) };
        let text = unsafe { std::ffi::CStr::from_ptr(bad) }.to_str().unwrap();
        assert!(text.contains("invalid device identity buffer"));
        unsafe { mobile_core_free_string(bad) };
    }

    #[test]
    fn ffi_version_and_parse_qr_work() {
        let ver_ptr = mobile_core_version();
        let ver = unsafe { CStr::from_ptr(ver_ptr) }
            .to_str()
            .unwrap()
            .to_string();
        unsafe { mobile_core_free_string(ver_ptr) };
        assert!(ver.contains("\"ok\":true"));
        assert!(ver.contains("mobile-core"));

        let sample = CString::new(
            r#"{"version":1,"device_name":"PC","iroh_node_id":"abc","lan_addrs":["192.168.1.6:4433"],"token":"tok"}"#,
        )
        .unwrap();
        let out_ptr = unsafe { mobile_core_parse_qr(sample.as_ptr()) };
        let out = unsafe { CStr::from_ptr(out_ptr) }
            .to_str()
            .unwrap()
            .to_string();
        unsafe { mobile_core_free_string(out_ptr) };
        assert!(out.contains("\"ok\":true"));
        assert!(out.contains("192.168.1.6:4433"));
    }

    #[test]
    fn ffi_route_selection_prefers_lan_then_p2p_then_server() {
        let dev = CString::new("PC").unwrap();
        let nid = CString::new("node123").unwrap();

        let r1 = unsafe { mobile_core_select_route(true, true, dev.as_ptr(), nid.as_ptr()) };
        let s1 = unsafe { CStr::from_ptr(r1) }.to_str().unwrap().to_string();
        unsafe { mobile_core_free_string(r1) };
        assert!(s1.contains("LanDirect"));

        let r2 = unsafe { mobile_core_select_route(false, true, dev.as_ptr(), nid.as_ptr()) };
        let s2 = unsafe { CStr::from_ptr(r2) }.to_str().unwrap().to_string();
        unsafe { mobile_core_free_string(r2) };
        assert!(s2.contains("WanP2p"));

        let r3 = unsafe { mobile_core_select_route(false, false, dev.as_ptr(), nid.as_ptr()) };
        let s3 = unsafe { CStr::from_ptr(r3) }.to_str().unwrap().to_string();
        unsafe { mobile_core_free_string(r3) };
        assert!(s3.contains("ServerArchive"));
    }
}
