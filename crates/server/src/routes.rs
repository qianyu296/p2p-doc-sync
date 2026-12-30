use crate::auth::{
    Access, ArchiveAuthStore, ArchiveDevice, IssueRequest, IssuedCredential, MutationError,
    SessionInfo,
};
use crate::config::{persist_cleanup_settings, CleanupSettings, ServerConfig};
use crate::quota::{compute_archive_usage, quota_status};
use crate::writes::{ArchiveWrites, WriteError};
use axum::{
    body::{Body, Bytes},
    extract::{
        ConnectInfo, DefaultBodyLimit, MatchedPath, Path as AxumPath, Query, Request, State,
    },
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Extension, Json, Router,
};
use chrono::Utc;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use shared_core::failure_budget::FailureBudget;
use shared_core::integrity::{file_snapshot_version, is_valid_sha256, sha256_hex};
use shared_core::{
    trusted_p2p::normalize_reachability, FileEntry, NodeId, PeerReachability, PeerStatus,
    QuotaStatus, SharedSandbox,
};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{Mutex, RwLock, Semaphore};
use tokio_util::io::ReaderStream;

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<RwLock<ServerConfig>>,
    pub cleanup_config_path: std::path::PathBuf,
    pub resume_store: Arc<crate::upload_resume::ResumeStore>,
    pub history_store: Arc<crate::history::HistoryStore>,
    pub sandbox: Arc<SharedSandbox>,
    pub peers: Arc<RwLock<HashMap<String, PeerRecord>>>,
    pub archive_auth: Arc<RwLock<ArchiveAuthStore>>,
    pub auth_failures: Arc<Mutex<FailureBudget<IpAddr>>>,
    pub auth_backoff_slots: Arc<Semaphore>,
    pub request_slots: Arc<Semaphore>,
    pub download_slots: Arc<Semaphore>,
    pub writes: Arc<ArchiveWrites>,
    pub upload_slots: Arc<Semaphore>,
}

const PEER_ONLINE_TTL: Duration = Duration::from_secs(45);
const PEER_RECORD_TTL: Duration = Duration::from_secs(24 * 3600);

/// Use monotonic arrival time to decide liveness; a wall-clock adjustment
/// must not make stale network addresses appear online again.
pub struct PeerRecord {
    status: PeerStatus,
    received: Instant,
}
impl PeerRecord {
    fn fresh_status(&self, now: Instant) -> PeerStatus {
        let mut status = self.status.clone();
        status.online = now.saturating_duration_since(self.received) < PEER_ONLINE_TTL;
        if !status.online {
            status.reachability = PeerReachability::default();
        }
        status
    }
}

#[derive(Serialize)]
pub struct HealthResponse {
    pub status: &'static str,
}

#[derive(Deserialize)]
pub struct UploadQuery {
    pub path: String,
}

#[derive(Deserialize)]
pub struct HeartbeatRequest {
    pub device_id: String,
    pub iroh_node_id: String,
    #[serde(default)]
    pub reachability: PeerReachability,
}

pub fn build_router(state: AppState) -> Router {
    let protected = Router::new()
        .route("/api/session", get(get_session))
        .route(
            "/api/admin/devices",
            get(list_archive_devices).post(issue_archive_device),
        )
        .route("/api/admin/devices/{id}", delete(revoke_archive_device))
        .route("/api/admin/history", get(crate::history_routes::list))
        .route(
            "/api/admin/history/{id}/preview",
            get(crate::history_routes::preview),
        )
        .route(
            "/api/admin/history/{id}/restore",
            post(crate::history_routes::restore),
        )
        .route(
            "/api/admin/history/{id}/purge-preview",
            get(crate::history_routes::preview_purge),
        )
        .route(
            "/api/admin/history/{id}/purge",
            post(crate::history_routes::purge),
        )
        .route(
            "/api/admin/conflict-preview",
            post(crate::upload_resume::conflict_preview),
        )
        // Independent opt-in device history access. Legacy administrator
        // endpoints remain administrator-only.
        .route("/api/history", get(crate::history_routes::list))
        .route("/api/history/{id}/preview", get(crate::history_routes::preview))
        .route("/api/history/{id}/restore", post(crate::history_routes::restore))
        .route("/api/quota", get(get_quota))
        .route("/api/files", get(list_files))
        .route("/api/files/upload", post(upload_file))
        .route(
            "/api/files/upload-resume/start",
            post(crate::upload_resume::start),
        )
        .route(
            "/api/files/upload-resume/chunk/{id}",
            post(crate::upload_resume::chunk),
        )
        .route(
            "/api/files/upload-resume/finish/{id}",
            post(crate::upload_resume::finish),
        )
        // Cancellation is independent of deleting a published archive file.
        .route(
            "/api/upload-resume/{id}",
            delete(crate::upload_resume::cancel),
        )
        .route("/api/files/download/{*path}", get(download_file))
        .route(
            "/api/files/download-verified/{*path}",
            get(download_verified_file),
        )
        .route("/api/files/{*path}", delete(delete_file))
        .route("/api/peers/heartbeat", post(peer_heartbeat))
        .route("/api/peers", get(list_peers))
        .route(
            "/api/settings/cleanup",
            get(get_cleanup_settings).post(update_cleanup_settings),
        )
        .layer(DefaultBodyLimit::max(64 * 1024))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_auth));

    Router::new()
        .route("/api/health", get(health))
        .merge(protected)
        .with_state(state)
}

async fn require_auth(
    State(state): State<AppState>,
    mut req: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    // The socket address is trustworthy; forwarded headers are not used.
    // A local reverse proxy must apply external-source limits at its own edge.
    let source = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip())
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let head_size = req.uri().to_string().len().saturating_add(
        req.headers()
            .iter()
            .map(|(k, v)| k.as_str().len() + v.as_bytes().len())
            .sum::<usize>(),
    );
    if head_size > 16 * 1024 || req.headers().len() > 64 {
        return Err(StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE);
    }
    let expected = state.config.read().await.auth_token.clone();
    let token = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    let session = if let Some(token) = token {
        state
            .archive_auth
            .read()
            .await
            .authenticate(&expected, token)
    } else {
        None
    };
    let Some(session) = session else {
        let (limited, count) = {
            let mut failures = state.auth_failures.lock().await;
            let limited = failures.record_failure(source, Instant::now());
            (limited, failures.window_failures())
        };
        if count >= 8 && count.is_power_of_two() {
            tracing::warn!(
                failed_requests = count,
                "archive authorization failures in current window"
            );
        }
        if !limited {
            return Err(StatusCode::UNAUTHORIZED);
        }
        // Bounded backoff: flood traffic cannot create an unbounded set of
        // sleeping requests. A correct credential never enters this queue.
        if let Ok(_slot) = state.auth_backoff_slots.clone().try_acquire_owned() {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        let mut response = StatusCode::TOO_MANY_REQUESTS.into_response();
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("60"));
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return Ok(response);
    };
    let _slot = state
        .request_slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    // Authorize by the actual matched route template, not raw URI or a
    // caller-supplied action. Unknown routes default to deny.
    let path = req
        .extensions()
        .get::<MatchedPath>()
        .map(MatchedPath::as_str)
        .ok_or(StatusCode::FORBIDDEN)?;
    let access = match (req.method(), path) {
        (&Method::GET, "/api/session") => Access::Any,
        (
            &Method::GET,
            "/api/quota"
            | "/api/files"
            | "/api/files/download/{*path}"
            | "/api/files/download-verified/{*path}"
            | "/api/peers"
            | "/api/settings/cleanup",
        ) => Access::Read,
        (
            &Method::POST,
            "/api/files/upload"
            | "/api/files/upload-resume/start"
            | "/api/files/upload-resume/chunk/{id}"
            | "/api/files/upload-resume/finish/{id}",
        ) => Access::Upload,
        (&Method::DELETE, "/api/upload-resume/{id}") => Access::Upload,
        (&Method::DELETE, "/api/files/{*path}") => Access::Delete,
        (&Method::GET, "/api/history" | "/api/history/{id}/preview") => Access::HistoryRead,
        (&Method::POST, "/api/history/{id}/restore") => Access::HistoryRestore,
        (
            &Method::POST,
            "/api/peers/heartbeat"
            | "/api/settings/cleanup"
            | "/api/admin/devices"
            | "/api/admin/history/{id}/restore"
            | "/api/admin/history/{id}/purge"
            | "/api/admin/conflict-preview",
        ) => Access::Admin,
        (
            &Method::GET,
            "/api/admin/devices"
            | "/api/admin/history"
            | "/api/admin/history/{id}/preview"
            | "/api/admin/history/{id}/purge-preview",
        ) => Access::Admin,
        (&Method::DELETE, "/api/admin/devices/{id}") => Access::Admin,
        _ => return Err(StatusCode::FORBIDDEN),
    };
    if !session.allows(access) {
        return Err(StatusCode::FORBIDDEN);
    }
    req.extensions_mut().insert(session);
    let mut response = next.run(req).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

async fn get_session(Extension(info): Extension<SessionInfo>) -> Json<SessionInfo> {
    Json(info)
}

fn mutation_status(error: MutationError) -> StatusCode {
    match error {
        MutationError::InvalidRequest => StatusCode::BAD_REQUEST,
        MutationError::Limit => StatusCode::CONFLICT,
        MutationError::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
    }
}

async fn list_archive_devices(
    State(state): State<AppState>,
) -> Result<Json<Vec<ArchiveDevice>>, StatusCode> {
    state
        .archive_auth
        .read()
        .await
        .list()
        .map(Json)
        .map_err(mutation_status)
}

async fn issue_archive_device(
    State(state): State<AppState>,
    Json(request): Json<IssueRequest>,
) -> Result<(StatusCode, Json<IssuedCredential>), StatusCode> {
    let mut auth = state.archive_auth.clone().write_owned().await;
    let credential = tokio::task::spawn_blocking(move || auth.issue(request))
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .map_err(mutation_status)?;
    Ok((StatusCode::CREATED, Json(credential)))
}

async fn revoke_archive_device(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<StatusCode, StatusCode> {
    let mut auth = state.archive_auth.clone().write_owned().await;
    let store = state.resume_store.clone();
    let writes = state.writes.clone();
    if tokio::task::spawn_blocking(move || {
        let revoked = auth.revoke(&id)?;
        if revoked {
            // Persist revocation first. Idle partial sessions are reclaimed under
            // a nonblocking path lease; any active lease is handled on release
            // or on the next prune/start. Cleanup must not roll back revocation.
            if store.reclaim_device(&id, &writes).is_err() {
                tracing::warn!("revoked upload staging cleanup pending");
            }
        }
        Ok::<_, MutationError>(revoked)
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    .map_err(mutation_status)?
    {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(StatusCode::NOT_FOUND)
    }
}

async fn health() -> Json<HealthResponse> {
    // Public liveness only; do not scan the filesystem or leak quota.
    Json(HealthResponse { status: "ok" })
}

async fn get_quota(State(state): State<AppState>) -> Result<Json<QuotaStatus>, StatusCode> {
    let limit = state.config.read().await.quota_bytes;
    let sb = state.sandbox.clone();
    let quota = tokio::task::spawn_blocking(move || quota_status(&sb, limit))
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(quota))
}

async fn list_files(State(state): State<AppState>) -> Result<Json<Vec<FileEntry>>, StatusCode> {
    let sb = state.sandbox.clone();
    let entries =
        tokio::task::spawn_blocking(move || shared_core::p2p::list_existing_sandbox(&sb, 100_000))
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(entries))
}

pub(crate) type UploadError = (StatusCode, String);

pub(crate) fn history_error(error: anyhow::Error) -> UploadError {
    if error.is::<crate::history::HistoryFull>() {
        (
            StatusCode::INSUFFICIENT_STORAGE,
            "archive history capacity exhausted; existing file retained".into(),
        )
    } else if error.is::<crate::history::HistoryChanged>() {
        (
            StatusCode::CONFLICT,
            "destination version changed before history preservation".into(),
        )
    } else {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "archive history unavailable; existing file retained".into(),
        )
    }
}
pub(crate) fn storage_error(_: impl std::fmt::Display) -> UploadError {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        "archive storage operation failed".into(),
    )
}
pub(crate) fn lease_error(e: WriteError) -> UploadError {
    match e {
        WriteError::Busy => (
            StatusCode::SERVICE_UNAVAILABLE,
            "archive path busy; retry".into(),
        ),
        WriteError::Quota => (
            StatusCode::INSUFFICIENT_STORAGE,
            "archive quota reserved or exceeded".into(),
        ),
        WriteError::Unavailable => (
            StatusCode::SERVICE_UNAVAILABLE,
            "archive write coordinator unavailable".into(),
        ),
    }
}
pub(crate) fn existing_snapshot(
    sb: &SharedSandbox,
    relative: &str,
) -> Result<(u64, Option<String>), UploadError> {
    match sb.open_read(relative) {
        Ok(file) => Ok((
            file.metadata().map_err(storage_error)?.len(),
            Some(file_snapshot_version(relative, &file).map_err(storage_error)?),
        )),
        Err(shared_core::SandboxError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            Ok((0, None))
        }
        Err(_) => Err((
            StatusCode::BAD_REQUEST,
            "invalid or forbidden archive path".into(),
        )),
    }
}

/// Uploads a document via streaming write, overwriting any existing file with the same path.
/// Rejects new uploads with 507 Insufficient Storage when the 10GB quota is full or exceeded mid-stream.
async fn upload_file(
    State(state): State<AppState>,
    Extension(session): Extension<SessionInfo>,
    Query(query): Query<UploadQuery>,
    headers: HeaderMap,
    body: Body,
) -> Result<Json<QuotaStatus>, UploadError> {
    let expected_digest = headers
        .get("x-p2p-sha256")
        .and_then(|v| v.to_str().ok())
        .filter(|value| is_valid_sha256(value))
        .ok_or((
            StatusCode::BAD_REQUEST,
            "valid X-P2P-SHA256 upload digest required".into(),
        ))?
        .to_owned();
    // Exact byte count permits pre-reservation. Desktop already sends it.
    let declared = headers
        .get(header::CONTENT_LENGTH)
        .ok_or((
            StatusCode::LENGTH_REQUIRED,
            "Content-Length is required".into(),
        ))?
        .to_str()
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .ok_or((StatusCode::BAD_REQUEST, "invalid Content-Length".into()))?;
    let limit = state.config.read().await.quota_bytes;
    if declared > limit {
        return Err(lease_error(WriteError::Quota));
    }
    let _slot = state
        .upload_slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| lease_error(WriteError::Busy))?;
    let lease = state.writes.acquire(&query.path).map_err(lease_error)?;

    // Move owned guards into blocking tasks so cancellation cannot unlock a
    // mutation still running in the blocking pool. No lock across network I/O.
    let commit = state.writes.commit.clone().lock_owned().await;
    let sb = state.sandbox.clone();
    let relative = query.path.clone();
    let hold = lease.clone();
    let (target, previous, stage) = tokio::task::spawn_blocking(move || {
        let _commit = commit;
        let target = sb.resolve_write(&relative).map_err(|_| {
            (
                StatusCode::BAD_REQUEST,
                "invalid or forbidden archive path".into(),
            )
        })?;
        let (existing, previous) = existing_snapshot(&sb, &relative)?;
        let used = compute_archive_usage(&sb).map_err(storage_error)?;
        hold.reserve(used, existing, declared, limit)
            .map_err(lease_error)?;
        let parent = target
            .parent()
            .ok_or((StatusCode::BAD_REQUEST, "invalid archive path".into()))?;
        let stage = tempfile::Builder::new()
            .prefix(shared_core::sandbox::STAGE_PREFIX)
            .tempfile_in(parent)
            .map_err(storage_error)?;
        Ok::<_, UploadError>((target, previous, stage))
    })
    .await
    .map_err(storage_error)??;

    let mut tmp = tokio::fs::File::from_std(stage.as_file().try_clone().map_err(storage_error)?);
    let mut written = 0u64;
    let mut hash = Sha256::new();
    let mut stream = body.into_data_stream();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4 * 3600);
    loop {
        let idle_deadline = (tokio::time::Instant::now() + Duration::from_secs(30)).min(deadline);
        let next = tokio::time::timeout_at(idle_deadline, stream.next())
            .await
            .map_err(|_| {
                (
                    StatusCode::REQUEST_TIMEOUT,
                    "upload stalled or exceeded deadline".into(),
                )
            })?;
        let Some(chunk) = next else { break };
        let chunk = chunk.map_err(|_| (StatusCode::BAD_REQUEST, "upload interrupted".into()))?;
        written = written
            .checked_add(chunk.len() as u64)
            .ok_or_else(|| lease_error(WriteError::Quota))?;
        if written > declared {
            return Err((
                StatusCode::BAD_REQUEST,
                "upload exceeds declared length".into(),
            ));
        }
        if !state
            .archive_auth
            .read()
            .await
            .session_allows(&session, Access::Upload)
        {
            return Err((StatusCode::FORBIDDEN, "upload authorization revoked".into()));
        }
        hash.update(&chunk);
        tokio::time::timeout_at(idle_deadline, tmp.write_all(&chunk))
            .await
            .map_err(|_| {
                (
                    StatusCode::REQUEST_TIMEOUT,
                    "archive write timed out".into(),
                )
            })?
            .map_err(storage_error)?;
    }
    if written != declared {
        return Err((StatusCode::BAD_REQUEST, "upload length mismatch".into()));
    }
    if sha256_hex(&hash.finalize().into()) != expected_digest {
        return Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            "upload SHA-256 verification failed".into(),
        ));
    }
    tmp.flush().await.map_err(storage_error)?;
    tmp.sync_all().await.map_err(storage_error)?;
    drop(tmp);
    // Preserve the old content under its path lease, without blocking other
    // paths or revocation during a potentially lengthy copy.
    if let Some(version) = previous.clone() {
        if !state
            .archive_auth
            .read()
            .await
            .session_allows(&session, Access::Upload)
        {
            return Err((StatusCode::FORBIDDEN, "upload authorization revoked".into()));
        }
        let sb = state.sandbox.clone();
        let history = state.history_store.clone();
        let relative = query.path.clone();
        let hold = lease.clone();
        tokio::task::spawn_blocking(move || {
            let _lease = hold;
            history
                .capture(&sb, &relative, &version, "replace")
                .map_err(history_error)
        })
        .await
        .map_err(storage_error)??;
    }

    let commit = state.writes.commit.clone().lock_owned().await;
    let auth = state.archive_auth.clone().read_owned().await;
    if !auth.session_allows(&session, Access::Upload) {
        return Err((StatusCode::FORBIDDEN, "upload authorization revoked".into()));
    }
    let sb = state.sandbox.clone();
    let relative = query.path;
    let hold = lease.clone();
    let updated = tokio::task::spawn_blocking(move || {
        let _commit = commit;
        let _auth = auth;
        let final_target = sb.resolve_write(&relative).map_err(|_| {
            (
                StatusCode::BAD_REQUEST,
                "destination changed during upload".into(),
            )
        })?;
        let (existing, current) = existing_snapshot(&sb, &relative)?;
        if final_target != target || current != previous {
            return Err((
                StatusCode::CONFLICT,
                "destination version changed during upload".into(),
            ));
        }
        let used = compute_archive_usage(&sb).map_err(storage_error)?;
        hold.reserve(used, existing, written, limit)
            .map_err(lease_error)?;
        let updated = used
            .checked_sub(existing)
            .and_then(|n| n.checked_add(written))
            .ok_or_else(|| lease_error(WriteError::Quota))?;
        stage.persist(&target).map_err(storage_error)?;
        // Published bytes are now counted in committed usage.
        hold.release();
        #[cfg(unix)]
        std::fs::File::open(
            target
                .parent()
                .ok_or((StatusCode::BAD_REQUEST, "invalid archive path".into()))?,
        )
        .and_then(|dir| dir.sync_all())
        .map_err(storage_error)?;
        Ok::<_, UploadError>(QuotaStatus::from_usage(updated, limit))
    })
    .await
    .map_err(storage_error)??;
    Ok(Json(updated))
}

async fn download_file(
    State(state): State<AppState>,
    Extension(session): Extension<SessionInfo>,
    AxumPath(path): AxumPath<String>,
) -> Result<Response, StatusCode> {
    let permit = state
        .download_slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let content_type = guess_content_type(Path::new(&path));
    let sb = state.sandbox.clone();
    let opened = tokio::task::spawn_blocking(move || sb.open_read(&path))
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .map_err(|_| StatusCode::NOT_FOUND)?;
    let file = tokio::fs::File::from_std(opened);
    let size = file
        .metadata()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .len();
    // Keep the slot until the body is consumed or the client disconnects.
    let store = state.archive_auth.clone();
    let stream = ReaderStream::new(file.take(size)).then(move |chunk| {
        let _permit = &permit;
        let store = store.clone();
        let session = session.clone();
        async move {
            if !store.read().await.session_allows(&session, Access::Read) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "download authorization revoked",
                ));
            }
            chunk
        }
    });

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CONTENT_LENGTH, size)
        .body(Body::from_stream(stream))
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

/// Verified streaming archive representation v1: exactly N file bytes followed
/// by 32 raw SHA-256 digest bytes. Legacy raw download remains a separate
/// endpoint so no client accidentally saves digest bytes as file contents.
struct VerifiedArchiveStream {
    file: tokio::fs::File,
    remaining: u64,
    prefix_remaining: u64,
    size: u64,
    modified: Option<std::time::SystemTime>,
    hash: Sha256,
    store: Arc<RwLock<ArchiveAuthStore>>,
    session: SessionInfo,
    _permit: tokio::sync::OwnedSemaphorePermit,
}

async fn download_verified_file(
    State(state): State<AppState>,
    Extension(session): Extension<SessionInfo>,
    AxumPath(path): AxumPath<String>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    let permit = state
        .download_slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let sb = state.sandbox.clone();
    let (opened, version) = tokio::task::spawn_blocking(move || {
        let opened = sb.open_read(&path).map_err(|_| StatusCode::NOT_FOUND)?;
        let version =
            file_snapshot_version(&path, &opened).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        Ok::<_, StatusCode>((opened, version))
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)??;
    let file = tokio::fs::File::from_std(opened);
    let meta = file
        .metadata()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let size = meta.len();
    let offset = match headers.get("x-p2p-resume-offset") {
        Some(value) => value
            .to_str()
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or(StatusCode::BAD_REQUEST)?,
        None => 0,
    };
    if offset > size {
        return Err(StatusCode::RANGE_NOT_SATISFIABLE);
    }
    if offset > 0
        && headers
            .get("x-p2p-resume-version")
            .and_then(|v| v.to_str().ok())
            != Some(version.as_str())
    {
        return Err(StatusCode::CONFLICT);
    }
    let body_size = (size - offset)
        .checked_add(32)
        .ok_or(StatusCode::INTERNAL_SERVER_ERROR)?;
    let initial = VerifiedArchiveStream {
        file,
        remaining: size - offset,
        prefix_remaining: offset,
        size,
        modified: meta.modified().ok(),
        hash: Sha256::new(),
        store: state.archive_auth.clone(),
        session,
        _permit: permit,
    };
    let stream = futures_util::stream::unfold(Some(initial), |state| async move {
        let mut state = state?;
        if !state
            .store
            .read()
            .await
            .session_allows(&state.session, Access::Read)
        {
            return Some((
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "download authorization revoked",
                )),
                None,
            ));
        }
        // Rehash the skipped prefix from this same open snapshot. The client
        // validates the complete hash of its durable prefix plus the suffix,
        // so a same-metadata replacement still cannot publish mixed bytes.
        while state.prefix_remaining > 0 {
            if !state
                .store
                .read()
                .await
                .session_allows(&state.session, Access::Read)
            {
                return Some((
                    Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "download authorization revoked",
                    )),
                    None,
                ));
            }
            let want = state.prefix_remaining.min(64 * 1024) as usize;
            let mut prefix = vec![0u8; want];
            match tokio::time::timeout(Duration::from_secs(30), state.file.read(&mut prefix)).await
            {
                Ok(Ok(count)) if count != 0 => {
                    state.hash.update(&prefix[..count]);
                    state.prefix_remaining -= count as u64;
                }
                Ok(Err(error)) => return Some((Err(error), None)),
                _ => {
                    return Some((
                        Err(std::io::Error::other("archive prefix changed or stalled")),
                        None,
                    ))
                }
            }
        }
        if state.remaining == 0 {
            if !state
                .store
                .read()
                .await
                .session_allows(&state.session, Access::Read)
            {
                return Some((
                    Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "download authorization revoked",
                    )),
                    None,
                ));
            }
            let meta = match state.file.metadata().await {
                Ok(meta) => meta,
                Err(error) => return Some((Err(error), None)),
            };
            if meta.len() != state.size || meta.modified().ok() != state.modified {
                return Some((
                    Err(std::io::Error::other(
                        "archive file changed during transfer",
                    )),
                    None,
                ));
            }
            let digest = state.hash.finalize();
            return Some((Ok(Bytes::copy_from_slice(&digest)), None));
        }
        let want = state.remaining.min(64 * 1024) as usize;
        let mut data = vec![0u8; want];
        match tokio::time::timeout(Duration::from_secs(30), state.file.read(&mut data)).await {
            Ok(Ok(count)) if count != 0 => {
                data.truncate(count);
                state.remaining -= count as u64;
                state.hash.update(&data);
                Some((Ok(Bytes::from(data)), Some(state)))
            }
            Ok(Err(error)) => Some((Err(error), None)),
            Ok(Ok(_)) => Some((
                Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "archive file truncated",
                )),
                None,
            )),
            Err(_) => Some((
                Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "archive read stalled",
                )),
                None,
            )),
        }
    });
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header("x-p2p-integrity", "sha256-trailer-v1")
        .header("x-p2p-file-size", size.to_string())
        .header("x-p2p-file-offset", offset.to_string())
        .header("x-p2p-version", version)
        .header(header::CONTENT_LENGTH, body_size)
        .body(Body::from_stream(stream))
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

fn guess_content_type(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("pdf") => "application/pdf",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("txt") | Some("log") => "text/plain; charset=utf-8",
        Some("md") | Some("markdown") => "text/markdown; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("docx") => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        Some("xlsx") => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        Some("pptx") => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        _ => "application/octet-stream",
    }
}

async fn delete_file(
    State(state): State<AppState>,
    Extension(session): Extension<SessionInfo>,
    AxumPath(path): AxumPath<String>,
) -> Result<Json<QuotaStatus>, StatusCode> {
    let lease = state.writes.acquire(&path).map_err(|e| lease_error(e).0)?;
    if !state
        .archive_auth
        .read()
        .await
        .session_allows(&session, Access::Delete)
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let sb = state.sandbox.clone();
    let history = state.history_store.clone();
    let copy_path = path.clone();
    let hold = lease.clone();
    let version = tokio::task::spawn_blocking(move || {
        let _lease = hold;
        let file = sb
            .open_read(&copy_path)
            .map_err(|_| StatusCode::NOT_FOUND)?;
        let version = file_snapshot_version(&copy_path, &file)
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        drop(file);
        history
            .capture(&sb, &copy_path, &version, "delete")
            .map_err(|e| history_error(e).0)?;
        Ok::<_, StatusCode>(version)
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)??;
    let commit = state.writes.commit.clone().lock_owned().await;
    let auth = state.archive_auth.clone().read_owned().await;
    if !auth.session_allows(&session, Access::Delete) {
        return Err(StatusCode::FORBIDDEN);
    }
    let limit = state.config.read().await.quota_bytes;
    let sb = state.sandbox.clone();
    let updated = tokio::task::spawn_blocking(move || {
        let _commit = commit;
        let _auth = auth;
        let file = sb.open_read(&path).map_err(|_| StatusCode::NOT_FOUND)?;
        let current =
            file_snapshot_version(&path, &file).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        drop(file);
        if current != version {
            return Err(StatusCode::CONFLICT);
        }
        let resolved = sb.resolve_read(&path).map_err(|_| StatusCode::NOT_FOUND)?;
        std::fs::remove_file(&resolved).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::INTERNAL_SERVER_ERROR
            }
        })?;
        lease.release();
        #[cfg(unix)]
        std::fs::File::open(resolved.parent().ok_or(StatusCode::INTERNAL_SERVER_ERROR)?)
            .and_then(|dir| dir.sync_all())
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        quota_status(&sb, limit).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)??;
    Ok(Json(updated))
}

async fn peer_heartbeat(
    State(state): State<AppState>,
    Json(req): Json<HeartbeatRequest>,
) -> StatusCode {
    if req.device_id.is_empty()
        || req.device_id.len() > 128
        || req.device_id.chars().any(char::is_control)
        || req.iroh_node_id.is_empty()
        || req.iroh_node_id.len() > 128
    {
        return StatusCode::BAD_REQUEST;
    }
    let Ok(hints) = normalize_reachability(&req.reachability) else {
        return StatusCode::BAD_REQUEST;
    };
    let identity = if hints.wire == 1 {
        let Ok(node) = req.iroh_node_id.parse::<NodeId>() else {
            return StatusCode::BAD_REQUEST;
        };
        node.to_string()
    } else {
        req.iroh_node_id.clone()
    };
    let now = Instant::now();
    let mut peers = state.peers.write().await;
    peers.retain(|_, p| now.saturating_duration_since(p.received) < PEER_RECORD_TTL);
    if !peers.contains_key(&identity) && peers.len() >= 128 {
        return StatusCode::SERVICE_UNAVAILABLE;
    }
    peers.insert(
        identity.clone(),
        PeerRecord {
            received: now,
            status: PeerStatus {
                device_id: req.device_id,
                iroh_node_id: identity,
                online: true,
                last_seen: Utc::now(),
                reachability: hints,
            },
        },
    );
    StatusCode::OK
}

async fn list_peers(State(state): State<AppState>) -> Json<Vec<PeerStatus>> {
    let mut peers = state.peers.write().await;
    let now = Instant::now();
    peers.retain(|_, peer| now.saturating_duration_since(peer.received) < PEER_RECORD_TTL);
    Json(peers.values().map(|peer| peer.fresh_status(now)).collect())
}

async fn get_cleanup_settings(State(state): State<AppState>) -> Json<CleanupSettings> {
    let cfg = state.config.read().await;
    Json(CleanupSettings {
        auto_cleanup_enabled: cfg.auto_cleanup_enabled,
        retention_days: cfg.retention_days,
    })
}

async fn update_cleanup_settings(
    State(state): State<AppState>,
    Json(req): Json<CleanupSettings>,
) -> Result<Json<CleanupSettings>, StatusCode> {
    if !(1..=3650).contains(&req.retention_days) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let mut cfg = state.config.clone().write_owned().await;
    let path = state.cleanup_config_path.clone();
    // Keep the owned guard and update the live policy in the same blocking
    // transaction. Client disconnect cannot save a new policy without applying it.
    tokio::task::spawn_blocking(move || {
        persist_cleanup_settings(&path, &req).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        cfg.auto_cleanup_enabled = req.auto_cleanup_enabled;
        cfg.retention_days = req.retention_days;
        Ok::<_, StatusCode>(Json(req))
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
}

#[cfg(test)]
mod peer_liveness_tests {
    use super::*;
    #[test]
    fn monotonic_heartbeat_expiry_hides_stale_dial_hints() {
        let received = Instant::now();
        let record = PeerRecord {
            received,
            status: PeerStatus {
                device_id: "fixture".into(),
                iroh_node_id: "fixture".into(),
                online: true,
                last_seen: Utc::now() + chrono::Duration::days(30), // wall clock deliberately wrong
                reachability: PeerReachability {
                    wire: 1,
                    direct_addrs: vec!["192.168.1.20:4321".into()],
                    relay_url: Some("https://relay.example.test/".into()),
                },
            },
        };
        assert!(
            record
                .fresh_status(received + Duration::from_secs(44))
                .online
        );
        assert_eq!(
            record
                .fresh_status(received + Duration::from_secs(44))
                .reachability
                .wire,
            1
        );
        let stale = record.fresh_status(received + Duration::from_secs(45));
        assert!(!stale.online);
        assert_eq!(stale.reachability, PeerReachability::default());
    }
}
