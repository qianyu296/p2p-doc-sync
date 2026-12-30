use crate::auth::{
    Access, ArchiveAuthStore, ArchiveDevice, IssueRequest, IssuedCredential, MutationError,
    SessionInfo,
};
use crate::config::ServerConfig;
use crate::quota::{quota_status, walk_files};
use axum::{
    body::Body,
    extract::{
        ConnectInfo, DefaultBodyLimit, MatchedPath, Path as AxumPath, Query, Request, State,
    },
    http::{header, HeaderValue, Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Extension, Json, Router,
};
use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use shared_core::failure_budget::FailureBudget;
use shared_core::{FileEntry, PeerStatus, QuotaStatus, SharedSandbox};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio::sync::{Mutex, RwLock, Semaphore};
use tokio_util::io::ReaderStream;

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<RwLock<ServerConfig>>,
    pub sandbox: Arc<SharedSandbox>,
    pub peers: Arc<RwLock<HashMap<String, PeerStatus>>>,
    pub archive_auth: Arc<RwLock<ArchiveAuthStore>>,
    pub auth_failures: Arc<Mutex<FailureBudget<IpAddr>>>,
    pub auth_backoff_slots: Arc<Semaphore>,
    pub request_slots: Arc<Semaphore>,
    pub download_slots: Arc<Semaphore>,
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
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CleanupSettings {
    pub auto_cleanup_enabled: bool,
    pub retention_days: i64,
}

pub fn build_router(state: AppState) -> Router {
    let protected = Router::new()
        .route("/api/session", get(get_session))
        .route(
            "/api/admin/devices",
            get(list_archive_devices).post(issue_archive_device),
        )
        .route("/api/admin/devices/{id}", delete(revoke_archive_device))
        .route("/api/quota", get(get_quota))
        .route("/api/files", get(list_files))
        .route("/api/files/upload", post(upload_file))
        .route("/api/files/download/{*path}", get(download_file))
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
            | "/api/peers"
            | "/api/settings/cleanup",
        ) => Access::Read,
        (&Method::POST, "/api/files/upload") => Access::Upload,
        (&Method::DELETE, "/api/files/{*path}") => Access::Delete,
        (
            &Method::POST,
            "/api/peers/heartbeat" | "/api/settings/cleanup" | "/api/admin/devices",
        ) => Access::Admin,
        (&Method::GET, "/api/admin/devices") => Access::Admin,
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
    let credential = state
        .archive_auth
        .write()
        .await
        .issue(request)
        .map_err(mutation_status)?;
    Ok((StatusCode::CREATED, Json(credential)))
}

async fn revoke_archive_device(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<StatusCode, StatusCode> {
    if state
        .archive_auth
        .write()
        .await
        .revoke(&id)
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
    let cfg = state.config.read().await;
    let quota = quota_status(state.sandbox.root(), cfg.quota_bytes)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(quota))
}

async fn list_files(State(state): State<AppState>) -> Result<Json<Vec<FileEntry>>, StatusCode> {
    let root = state.sandbox.root();
    let files = walk_files(root).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let mut entries = Vec::with_capacity(files.len());
    for path in files {
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        let modified_at: DateTime<Utc> = meta
            .modified()
            .map(Into::into)
            .unwrap_or_else(|_| Utc::now());
        entries.push(FileEntry {
            relative_path: rel.to_string_lossy().replace('\\', "/"),
            size_bytes: meta.len(),
            modified_at,
            is_dir: false,
        });
    }
    Ok(Json(entries))
}

/// Uploads a document via streaming write, overwriting any existing file with the same path.
/// Rejects new uploads with 507 Insufficient Storage when the 10GB quota is full or exceeded mid-stream.
async fn upload_file(
    State(state): State<AppState>,
    Query(query): Query<UploadQuery>,
    body: Body,
) -> Result<Json<QuotaStatus>, (StatusCode, String)> {
    let cfg = state.config.read().await.clone();
    let status = quota_status(state.sandbox.root(), cfg.quota_bytes)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let target = state
        .sandbox
        .resolve_write(&query.path)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;

    let existing_len = std::fs::metadata(&target).map(|m| m.len()).unwrap_or(0);
    if status.is_full && existing_len == 0 {
        return Err((
            StatusCode::INSUFFICIENT_STORAGE,
            "10GB storage quota is full; delete old files before uploading".to_string(),
        ));
    }

    // Write stream to a sibling temporary file first, then atomically replace target.
    let tmp_name = format!(
        ".{}.uploading",
        target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file")
    );
    let tmp_path = target.with_file_name(tmp_name);
    let mut tmp_file = tokio::fs::File::create(&tmp_path)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let base_used = status.used_bytes.saturating_sub(existing_len);
    let mut written = 0u64;
    let mut stream = body.into_data_stream();

    while let Some(chunk_res) = stream.next().await {
        let chunk = match chunk_res {
            Ok(c) => c,
            Err(err) => {
                drop(tmp_file);
                let _ = tokio::fs::remove_file(&tmp_path).await;
                return Err((
                    StatusCode::BAD_REQUEST,
                    format!("upload stream error: {err}"),
                ));
            }
        };
        written = written.saturating_add(chunk.len() as u64);
        if base_used.saturating_add(written) > cfg.quota_bytes {
            drop(tmp_file);
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return Err((
                StatusCode::INSUFFICIENT_STORAGE,
                "file exceeds remaining 10GB quota".to_string(),
            ));
        }
        if let Err(err) = tmp_file.write_all(&chunk).await {
            drop(tmp_file);
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return Err((StatusCode::INTERNAL_SERVER_ERROR, err.to_string()));
        }
    }

    if let Err(err) = tmp_file.flush().await {
        drop(tmp_file);
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err((StatusCode::INTERNAL_SERVER_ERROR, err.to_string()));
    }
    drop(tmp_file);

    // Overwrite existing file directly as specified.
    tokio::fs::rename(&tmp_path, &target)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let updated = quota_status(state.sandbox.root(), cfg.quota_bytes)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(updated))
}

async fn download_file(
    State(state): State<AppState>,
    AxumPath(path): AxumPath<String>,
) -> Result<Response, StatusCode> {
    let permit = state
        .download_slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let resolved = state
        .sandbox
        .resolve_read(&path)
        .map_err(|_| StatusCode::NOT_FOUND)?;
    let file = tokio::fs::File::open(&resolved)
        .await
        .map_err(|_| StatusCode::NOT_FOUND)?;
    let meta = file.metadata().await.ok();
    let content_type = guess_content_type(&resolved);
    // Keep the slot until the body is consumed or the client disconnects.
    let stream = ReaderStream::new(file).map(move |chunk| {
        let _permit = &permit;
        chunk
    });

    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type);
    if let Some(m) = meta {
        builder = builder.header(header::CONTENT_LENGTH, m.len());
    }
    builder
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
    AxumPath(path): AxumPath<String>,
) -> Result<Json<QuotaStatus>, StatusCode> {
    let resolved = state
        .sandbox
        .resolve_read(&path)
        .map_err(|_| StatusCode::NOT_FOUND)?;
    tokio::fs::remove_file(&resolved)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    let cfg = state.config.read().await;
    let updated = quota_status(state.sandbox.root(), cfg.quota_bytes)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(updated))
}

async fn peer_heartbeat(
    State(state): State<AppState>,
    Json(req): Json<HeartbeatRequest>,
) -> StatusCode {
    let mut peers = state.peers.write().await;
    peers.insert(
        req.device_id.clone(),
        PeerStatus {
            device_id: req.device_id,
            iroh_node_id: req.iroh_node_id,
            online: true,
            last_seen: Utc::now(),
        },
    );
    StatusCode::OK
}

async fn list_peers(State(state): State<AppState>) -> Json<Vec<PeerStatus>> {
    let peers = state.peers.read().await;
    let now = Utc::now();
    let list = peers
        .values()
        .cloned()
        .map(|mut p| {
            // Mark peer offline if no heartbeat in the last 45 seconds.
            p.online = (now - p.last_seen).num_seconds() < 45;
            p
        })
        .collect();
    Json(list)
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
) -> Json<CleanupSettings> {
    let mut cfg = state.config.write().await;
    cfg.auto_cleanup_enabled = req.auto_cleanup_enabled;
    if req.retention_days > 0 {
        cfg.retention_days = req.retention_days;
    }
    Json(CleanupSettings {
        auto_cleanup_enabled: cfg.auto_cleanup_enabled,
        retention_days: cfg.retention_days,
    })
}
