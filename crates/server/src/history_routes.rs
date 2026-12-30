//! Explicitly authorized history browsing and compare-and-swap restoration. History is
//! never sent through the ordinary archive file list or download APIs.
use crate::{
    auth::{Access, SessionInfo},
    history::{HistoryChanged, HistoryCursorMissing, HistoryPage, PurgePreview, PurgeStatus, Version},
    quota::compute_archive_usage,
    routes::{existing_snapshot, history_error, lease_error, storage_error, AppState, UploadError},
    writes::WriteError,
};
use axum::{
    extract::{Path as AxumPath, Query, State},
    http::StatusCode,
    Extension, Json,
};
use serde::{Deserialize, Serialize};
use shared_core::{integrity::is_valid_sha256, QuotaStatus};
#[cfg(unix)]
use std::fs::File;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListQuery {
    after: Option<String>,
    limit: Option<usize>,
    path: Option<String>,
}
pub async fn list(
    State(state): State<AppState>,
    Extension(session): Extension<SessionInfo>,
    Query(query): Query<ListQuery>,
) -> Result<Json<HistoryPage>, UploadError> {
    let limit = query.limit.unwrap_or(30);
    if !(1..=50).contains(&limit)
        || query.after.as_deref().is_some_and(|s| !is_valid_sha256(s))
        || query.path.as_ref().is_some_and(|s| {
            s.is_empty()
                || s.len() > 4096
                || s.split('/').any(|p| {
                    p.is_empty()
                        || p == "."
                        || p == ".."
                        || p.chars().any(|c| c.is_control() || c == '\\' || c == ':')
                })
        })
    {
        return Err((StatusCode::BAD_REQUEST, "invalid history query".into()));
    }
    let store = state.history_store.clone();
    let page = tokio::task::spawn_blocking(move || {
        store.list(query.after.as_deref(), limit, query.path.as_deref())
    })
    .await
    .map_err(storage_error)?
    .map_err(|e| {
        if e.is::<HistoryCursorMissing>() {
            (StatusCode::CONFLICT, "history page changed; refresh from the first page".into())
        } else {
            storage_error(e)
        }
    })?;
    if !state.archive_auth.read().await.session_allows(&session, Access::HistoryRead) {
        return Err((StatusCode::FORBIDDEN, "history authorization revoked".into()));
    }
    Ok(Json(page))
}
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
enum TargetVersion {
    Absent,
    Present { version: String },
}
impl TargetVersion {
    fn from_snapshot(v: Option<String>) -> Self {
        match v {
            Some(version) => Self::Present { version },
            None => Self::Absent,
        }
    }
    fn valid(&self) -> bool {
        match self {
            Self::Absent => true,
            Self::Present { version } => is_valid_sha256(version),
        }
    }
}
#[derive(Serialize)]
pub struct RestorePreview {
    version: Version,
    current: TargetVersion,
    current_size_bytes: u64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RestoreRequest {
    expected_current: TargetVersion,
}
fn not_found() -> UploadError {
    (StatusCode::NOT_FOUND, "history version not found".into())
}
fn conflict() -> UploadError {
    (
        StatusCode::CONFLICT,
        "archive changed; refresh restore preview".into(),
    )
}
async fn load(state: &AppState, id: String) -> Result<Version, UploadError> {
    if !is_valid_sha256(&id) {
        return Err((StatusCode::BAD_REQUEST, "invalid history version ID".into()));
    }
    let store = state.history_store.clone();
    tokio::task::spawn_blocking(move || store.get(&id))
        .await
        .map_err(storage_error)?
        .map_err(storage_error)?
        .ok_or_else(not_found)
}
pub async fn preview(
    State(state): State<AppState>,
    Extension(session): Extension<SessionInfo>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<RestorePreview>, UploadError> {
    let v = load(&state, id).await?;
    let sb = state.sandbox.clone();
    let preview = tokio::task::spawn_blocking(move || {
        let (size, current) = existing_snapshot(&sb, &v.relative_path)?;
        Ok::<_, UploadError>(RestorePreview {
            version: v,
            current: TargetVersion::from_snapshot(current),
            current_size_bytes: size,
        })
    })
    .await
    .map_err(storage_error)??;
    if !state.archive_auth.read().await.session_allows(&session, Access::HistoryRead) {
        return Err((StatusCode::FORBIDDEN, "history authorization revoked".into()));
    }
    Ok(Json(preview))
}
pub async fn restore(
    State(state): State<AppState>,
    Extension(session): Extension<SessionInfo>,
    AxumPath(id): AxumPath<String>,
    Json(request): Json<RestoreRequest>,
) -> Result<Json<QuotaStatus>, UploadError> {
    if !request.expected_current.valid() {
        return Err((
            StatusCode::BAD_REQUEST,
            "invalid expected current version".into(),
        ));
    }
    let v = load(&state, id).await?;
    let slot = state
        .upload_slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| lease_error(WriteError::Busy))?;
    let lease = state
        .writes
        .acquire(&v.relative_path)
        .map_err(lease_error)?;
    let limit = state.config.read().await.quota_bytes;
    let expected = request.expected_current;
    let sb = state.sandbox.clone();
    let hold = lease.clone();
    let path = v.relative_path.clone();
    let size = v.size_bytes;
    let initial = expected.clone();
    let commit = state.writes.commit.clone().lock_owned().await;
    let (target, mut stage) = tokio::task::spawn_blocking(move || {
        let _commit = commit;
        let target = sb
            .resolve_write(&path)
            .map_err(|_| (StatusCode::BAD_REQUEST, "invalid history target".into()))?;
        let (existing, current) = existing_snapshot(&sb, &path)?;
        if TargetVersion::from_snapshot(current) != initial {
            return Err(conflict());
        }
        hold.reserve(
            compute_archive_usage(&sb).map_err(storage_error)?,
            existing,
            size,
            limit,
        )
        .map_err(lease_error)?;
        let parent = target
            .parent()
            .ok_or((StatusCode::BAD_REQUEST, "invalid history target".into()))?;
        let stage = tempfile::Builder::new()
            .prefix(shared_core::sandbox::STAGE_PREFIX)
            .tempfile_in(parent)
            .map_err(storage_error)?;
        Ok::<_, UploadError>((target, stage))
    })
    .await
    .map_err(storage_error)??;

    let sb = state.sandbox.clone();
    let history = state.history_store.clone();
    let hold = lease.clone();
    let initial = expected.clone();
    let path = v.relative_path.clone();
    let id = v.id.clone();
    let stage = tokio::task::spawn_blocking(move || {
        let _lease = hold;
        let copied = history
            .copy_version(&id, stage.as_file_mut())
            .map_err(storage_error)?;
        if copied.relative_path != path || copied.size_bytes != size {
            return Err(conflict());
        }
        if let TargetVersion::Present { version } = initial {
            history
                .capture(&sb, &path, &version, "restore")
                .map_err(history_error)?;
        }
        Ok::<_, UploadError>(stage)
    })
    .await
    .map_err(storage_error)??;

    let commit = state.writes.commit.clone().lock_owned().await;
    let auth = state.archive_auth.clone().read_owned().await;
    if !auth.session_allows(&session, Access::HistoryRestore) {
        return Err((
            StatusCode::FORBIDDEN,
            "history restoration authorization revoked".into(),
        ));
    }
    let sb = state.sandbox.clone();
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        let _commit = commit;
        let _auth = auth;
        let final_target = sb.resolve_write(&v.relative_path).map_err(|_| conflict())?;
        let (existing, current) = existing_snapshot(&sb, &v.relative_path)?;
        if final_target != target || TargetVersion::from_snapshot(current) != expected {
            return Err(conflict());
        }
        let used = compute_archive_usage(&sb).map_err(storage_error)?;
        lease
            .reserve(used, existing, size, limit)
            .map_err(lease_error)?;
        let updated = used
            .checked_sub(existing)
            .and_then(|n| n.checked_add(size))
            .ok_or_else(|| lease_error(WriteError::Quota))?;
        stage.persist(&target).map_err(storage_error)?;
        lease.release();
        #[cfg(unix)]
        File::open(target.parent().ok_or_else(conflict)?)
            .and_then(|d| d.sync_all())
            .map_err(storage_error)?;
        Ok(Json(QuotaStatus::from_usage(updated, limit)))
    })
    .await
    .map_err(storage_error)?
}


#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PurgeRequest {
    confirmation: String,
}
pub async fn preview_purge(
    State(state): State<AppState>,
    Extension(session): Extension<SessionInfo>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<PurgePreview>, UploadError> {
    if !is_valid_sha256(&id) {
        return Err((StatusCode::BAD_REQUEST, "invalid history version ID".into()));
    }
    if !state.archive_auth.read().await.session_allows(&session, Access::Admin) {
        return Err((StatusCode::FORBIDDEN, "administrator required".into()));
    }
    let store = state.history_store.clone();
    let preview = tokio::task::spawn_blocking(move || store.purge_preview(&id))
        .await
        .map_err(storage_error)?
        .map_err(storage_error)?
        .ok_or_else(not_found)?;
    if !state.archive_auth.read().await.session_allows(&session, Access::Admin) {
        return Err((StatusCode::FORBIDDEN, "administrator required".into()));
    }
    Ok(Json(preview))
}
pub async fn purge(
    State(state): State<AppState>,
    Extension(session): Extension<SessionInfo>,
    AxumPath(id): AxumPath<String>,
    Json(request): Json<PurgeRequest>,
) -> Result<Json<PurgeStatus>, UploadError> {
    if !is_valid_sha256(&id) || !is_valid_sha256(&request.confirmation) {
        return Err((StatusCode::BAD_REQUEST, "invalid history purge confirmation".into()));
    }
    if !state.archive_auth.read().await.session_allows(&session, Access::Admin) {
        return Err((StatusCode::FORBIDDEN, "administrator required".into()));
    }
    let version = load(&state, id.clone()).await?;
    // Exclude a concurrent restore/capture for this archive path. The purge
    // itself never reads/writes the current archive file or reserves quota.
    let lease = state.writes.acquire(&version.relative_path).map_err(lease_error)?;
    let auth = state.archive_auth.clone().read_owned().await;
    if !auth.session_allows(&session, Access::Admin) {
        return Err((StatusCode::FORBIDDEN, "administrator required".into()));
    }
    let store = state.history_store.clone();
    tokio::task::spawn_blocking(move || {
        let _lease = lease;
        let _auth = auth;
        store.purge(&id, &request.confirmation).map(Json).map_err(|e| {
            if e.is::<HistoryChanged>() {
                (StatusCode::CONFLICT, "history version changed; refresh purge preview".into())
            } else {
                storage_error(e)
            }
        })
    })
    .await
    .map_err(storage_error)?
}
