//! Private, bounded resumable archive staging. Partials are never addressable
//! in the shared archive. Each chunk is verified before appending; final
//! publication uses the same path lease, quota reservation and auth checks as
//! normal uploads. The state directory may be on another filesystem, so
//! finalize copies through a same-directory atomic stage outside the commit lock.
use crate::auth::{Access, SessionInfo};
use crate::quota::compute_archive_usage;
use crate::routes::{existing_snapshot, lease_error, storage_error, AppState, UploadError};
use anyhow::{bail, Context, Result};
use axum::{
    body::{to_bytes, Body},
    extract::{Path as AxumPath, State},
    http::{header, HeaderMap, StatusCode},
    Extension, Json,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use shared_core::{
    integrity::{is_valid_sha256, sha256_hex},
    QuotaStatus,
};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const MAX_SESSIONS: usize = 8;
pub const CHUNK_BYTES: usize = 4 * 1024 * 1024;
const SESSION_TTL: u64 = 7 * 24 * 3600;
const MAX_META: u64 = 16 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema: u8,
    id: String,
    owner: String,
    path: String,
    size: u64,
    sha256: String,
    base_version: Option<String>,
    touched: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartRequest {
    path: String,
    size_bytes: u64,
    sha256: String,
    #[serde(default)]
    guarded: bool,
    #[serde(default)]
    base_sha256: Option<String>,
    /// Optional stricter precondition for an explicitly previewed replacement.
    #[serde(default)]
    expected_base_version: Option<String>,
}
#[derive(Debug, Serialize)]
pub struct Progress {
    id: String,
    offset: u64,
    size_bytes: u64,
    completed: bool,
}

pub struct ResumeStore {
    root: PathBuf,
    gate: Mutex<()>,
    limit: u64,
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
fn hash_scope(values: &[&str]) -> String {
    let mut h = Sha256::new();
    h.update(b"archive/upload-resume/v1");
    for value in values {
        h.update((value.len() as u64).to_le_bytes());
        h.update(value.as_bytes());
    }
    sha256_hex(&h.finalize().into())
}
fn key(owner: &str, path: &str, size: u64, digest: &str) -> String {
    hash_scope(&[owner, path, &size.to_string(), digest])
}
fn err(status: StatusCode, message: &str) -> UploadError {
    (status, message.into())
}
fn valid_file(path: &Path) -> Result<bool> {
    let m = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    if !m.is_file() || m.file_type().is_symlink() {
        bail!("invalid private upload state file");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if m.nlink() != 1 {
            bail!("linked private upload state file");
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if m.file_attributes() & 0x400 != 0 {
            bail!("redirected private upload state");
        }
    }
    Ok(true)
}
fn delete_regular(path: &Path) -> Result<()> {
    if valid_file(path)? {
        fs::remove_file(path)?;
    }
    Ok(())
}
impl ResumeStore {
    pub fn open(root: PathBuf, limit: u64) -> Result<Self> {
        if !root.exists() {
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder.create(&root)?;
        }
        let m = fs::symlink_metadata(&root)?;
        if !m.is_dir() || m.file_type().is_symlink() {
            bail!("invalid private upload session directory");
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if m.file_attributes() & 0x400 != 0 {
                bail!("redirected private upload directory");
            }
        }
        let store = Self {
            root: fs::canonicalize(root)?,
            gate: Mutex::new(()),
            limit,
        };
        store.recover(|_| false)?;
        Ok(store)
    }
    fn meta(&self, id: &str) -> PathBuf {
        self.root.join(format!("{id}.json"))
    }
    fn part(&self, id: &str) -> PathBuf {
        self.root.join(format!("{id}.part"))
    }

    fn read_manifest(&self, id: &str) -> Result<Option<Manifest>> {
        if !is_valid_sha256(id) {
            return Ok(None);
        }
        let path = self.meta(id);
        if !valid_file(&path)? {
            return Ok(None);
        }
        let file = File::open(path)?;
        let mut buf = Vec::new();
        file.take(MAX_META + 1).read_to_end(&mut buf)?;
        if buf.len() as u64 > MAX_META {
            bail!("oversized upload metadata");
        }
        let m: Manifest = serde_json::from_slice(&buf)?;
        if m.schema != 1
            || m.id != id
            || !is_valid_sha256(&m.owner)
            || !is_valid_sha256(&m.sha256)
            || m.base_version.as_ref().is_some_and(|v| !is_valid_sha256(v))
            || m.path.is_empty()
            || m.path.len() > 4096
            || m.size > self.limit
            || key(&m.owner, &m.path, m.size, &m.sha256) != id
        {
            bail!("invalid upload metadata");
        }
        Ok(Some(m))
    }

    fn persist(&self, m: &Manifest) -> Result<()> {
        let path = self.meta(&m.id);
        let _ = valid_file(&path)?;
        let mut stage = tempfile::Builder::new()
            .prefix(".resume-meta-")
            .tempfile_in(&self.root)?;
        serde_json::to_writer(stage.as_file_mut(), m)?;
        stage.as_file_mut().flush()?;
        stage.as_file().sync_all()?;
        stage.persist(path).map_err(|e| e.error)?;
        #[cfg(unix)]
        File::open(&self.root)?.sync_all()?;
        Ok(())
    }
    fn remove_inner(&self, id: &str) -> Result<()> {
        delete_regular(&self.part(id))?;
        delete_regular(&self.meta(id))?;
        Ok(())
    }
    fn discard(&self, id: &str) -> Result<()> {
        let _guard = self
            .gate
            .lock()
            .map_err(|_| anyhow::anyhow!("resume lock unavailable"))?;
        self.remove_inner(id)
    }

    // Private store is bounded, so a scan on start is small. Expired or orphan
    // partials are deleted only inside the isolated directory, not archive data.
    pub fn prune(&self, active: impl Fn(&str) -> bool) -> Result<()> {
        self.recover(active).map(|_| ())
    }
    fn recover(&self, active: impl Fn(&str) -> bool) -> Result<Vec<Manifest>> {
        let _guard = self
            .gate
            .lock()
            .map_err(|_| anyhow::anyhow!("resume lock unavailable"))?;
        self.recover_inner(active)
    }
    fn recover_inner(&self, active: impl Fn(&str) -> bool) -> Result<Vec<Manifest>> {
        let mut sessions = Vec::new();
        let mut parts = Vec::new();
        let mut count = 0usize;
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            count += 1;
            if count > 128 {
                bail!("upload session directory entry limit reached");
            }
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if let Some(id) = name.strip_suffix(".json").filter(|id| is_valid_sha256(id)) {
                let m = self.read_manifest(id)?.context("missing upload metadata")?;
                let part = self.part(id);
                if !valid_file(&part)? {
                    delete_regular(&self.meta(id))?;
                    continue;
                }
                if fs::metadata(&part)?.len() > m.size
                    || (now().saturating_sub(m.touched) > SESSION_TTL && !active(&m.path))
                {
                    self.remove_inner(id)?;
                    continue;
                }
                sessions.push(m);
            } else if let Some(id) = name.strip_suffix(".part").filter(|id| is_valid_sha256(id)) {
                parts.push(id.to_owned());
            } else if name
                .strip_prefix(".resume-meta-")
                .is_some_and(|s| s.len() == 6 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
            {
                delete_regular(&entry.path())?;
            }
        }
        for id in parts {
            if !sessions.iter().any(|m| m.id == id) {
                delete_regular(&self.part(&id))?;
            }
        }
        if sessions.len() > MAX_SESSIONS
            || sessions
                .iter()
                .try_fold(0u64, |a, m| a.checked_add(m.size))
                .is_none_or(|v| v > self.limit)
        {
            bail!("upload staging capacity exceeded");
        }
        Ok(sessions)
    }
    fn get(&self, id: &str, owner: &str) -> Result<Option<Manifest>> {
        let _guard = self
            .gate
            .lock()
            .map_err(|_| anyhow::anyhow!("resume lock unavailable"))?;
        Ok(self.read_manifest(id)?.filter(|m| m.owner == owner))
    }
    fn start(
        &self,
        owner: &str,
        req: &StartRequest,
        base_version: Option<String>,
        active: impl Fn(&str) -> bool,
    ) -> Result<Progress, UploadError> {
        let _guard = self.gate.lock().map_err(storage_error)?;
        let id = key(owner, &req.path, req.size_bytes, &req.sha256);
        let mut sessions = self.recover_inner(active).map_err(storage_error)?;
        if let Some(m) = sessions.iter().find(|m| m.id == id) {
            if m.base_version != base_version {
                return Err(err(
                    StatusCode::CONFLICT,
                    "destination changed since upload began",
                ));
            }
            let offset = fs::metadata(self.part(&id)).map_err(storage_error)?.len();
            return Ok(Progress {
                id,
                offset,
                size_bytes: m.size,
                completed: false,
            });
        }
        // Only the same authenticated owner changing its source version may
        // retire its own old partial for this exact path.
        for stale in sessions
            .iter()
            .filter(|m| m.owner == owner && m.path == req.path)
        {
            self.remove_inner(&stale.id).map_err(storage_error)?;
        }
        sessions.retain(|m| !(m.owner == owner && m.path == req.path));
        let staged = sessions
            .iter()
            .try_fold(req.size_bytes, |sum, m| sum.checked_add(m.size));
        if sessions.len() >= MAX_SESSIONS || staged.is_none_or(|n| n > self.limit) {
            return Err(err(
                StatusCode::INSUFFICIENT_STORAGE,
                "resumable staging capacity is full",
            ));
        }
        let m = Manifest {
            schema: 1,
            id: id.clone(),
            owner: owner.to_owned(),
            path: req.path.clone(),
            size: req.size_bytes,
            sha256: req.sha256.clone(),
            base_version,
            touched: now(),
        };
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(self.part(&id))
            .map_err(storage_error)?
            .sync_all()
            .map_err(storage_error)?;
        if let Err(error) = self.persist(&m) {
            let _ = delete_regular(&self.part(&id));
            return Err(storage_error(error));
        }
        Ok(Progress {
            id,
            offset: 0,
            size_bytes: m.size,
            completed: false,
        })
    }
    fn append(
        &self,
        id: &str,
        owner: &str,
        offset: u64,
        data: &[u8],
    ) -> Result<Progress, UploadError> {
        let _guard = self.gate.lock().map_err(storage_error)?;
        let mut m = self
            .read_manifest(id)
            .map_err(storage_error)?
            .filter(|m| m.owner == owner)
            .ok_or(err(StatusCode::NOT_FOUND, "upload session unavailable"))?;
        let part = self.part(id);
        if !valid_file(&part).map_err(storage_error)? {
            return Err(err(StatusCode::NOT_FOUND, "upload partial unavailable"));
        }
        let mut f = OpenOptions::new()
            .append(true)
            .open(&part)
            .map_err(storage_error)?;
        let actual = f.metadata().map_err(storage_error)?.len();
        if actual != offset {
            return Err(err(StatusCode::CONFLICT, "upload offset changed"));
        }
        let next = offset
            .checked_add(data.len() as u64)
            .filter(|n| *n <= m.size)
            .ok_or(err(
                StatusCode::RANGE_NOT_SATISFIABLE,
                "upload exceeds declared size",
            ))?;
        f.write_all(data).map_err(storage_error)?;
        f.sync_data().map_err(storage_error)?;
        m.touched = now();
        self.persist(&m).map_err(storage_error)?;
        Ok(Progress {
            id: id.to_owned(),
            offset: next,
            size_bytes: m.size,
            completed: false,
        })
    }
}

async fn session_owner(state: &AppState, session: &SessionInfo) -> String {
    if session.admin {
        hash_scope(&["admin", &state.config.read().await.auth_token])
    } else {
        hash_scope(&["device", session.device_id.as_deref().unwrap_or("")])
    }
}

/// A lost finish response should not force a second upload if the current
/// authorized readable target already has the exact desired bytes. Hash from
/// one open handle and compare filesystem version before/after; no global
/// commit lock is held during hashing, only the target path lease.
fn inspect_target(
    sb: &shared_core::SharedSandbox,
    path: &str,
    expected_size: Option<u64>,
) -> Result<Option<(String, String)>> {
    let mut file = match sb.open_read(path) {
        Ok(file) => file,
        Err(_) => return Ok(None),
    };
    let size = file.metadata()?.len();
    if expected_size.is_some_and(|wanted| wanted != size) {
        return Ok(None);
    }
    let before = shared_core::integrity::file_snapshot_version(path, &file)?;
    let mut hash = Sha256::new();
    let mut read = 0u64;
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        read = read
            .checked_add(count as u64)
            .context("target length overflow")?;
        if read > size {
            return Ok(None);
        }
        hash.update(&buffer[..count]);
    }
    if read == size && shared_core::integrity::file_snapshot_version(path, &file)? == before {
        Ok(Some((before, sha256_hex(&hash.finalize().into()))))
    } else {
        Ok(None)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConflictPreviewRequest {
    path: String,
}
#[derive(Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ConflictPreview {
    Absent,
    Present {
        version: String,
        sha256: String,
        size_bytes: u64,
    },
}

/// Administrator-only, read-only preview. Hold one path lease while hashing
/// a bounded file, not the global commit mutex. No credentials or filesystem
/// paths escape the public API.
pub async fn conflict_preview(
    State(state): State<AppState>,
    Extension(session): Extension<SessionInfo>,
    Json(req): Json<ConflictPreviewRequest>,
) -> Result<Json<ConflictPreview>, UploadError> {
    let limit = state.config.read().await.quota_bytes;
    let lease = state.writes.acquire(&req.path).map_err(lease_error)?;
    let slot = state
        .download_slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| lease_error(crate::writes::WriteError::Busy))?;
    let sb = state.sandbox.clone();
    let path = req.path;
    let preview = tokio::task::spawn_blocking(move || {
        let _lease = lease;
        let _slot = slot;
        let (size, version) = existing_snapshot(&sb, &path)?;
        let Some(version) = version else {
            return Ok(ConflictPreview::Absent);
        };
        if size > limit {
            return Err(err(
                StatusCode::INSUFFICIENT_STORAGE,
                "archive target exceeds preview limit",
            ));
        }
        let (inspected, sha256) = inspect_target(&sb, &path, Some(size))
            .map_err(storage_error)?
            .ok_or_else(|| err(StatusCode::CONFLICT, "archive changed during conflict preview"))?;
        let (current_size, current_version) = existing_snapshot(&sb, &path)?;
        if inspected != version
            || current_size != size
            || current_version.as_deref() != Some(version.as_str())
        {
            return Err(err(
                StatusCode::CONFLICT,
                "archive changed during conflict preview",
            ));
        }
        Ok::<_, UploadError>(ConflictPreview::Present {
            version,
            sha256,
            size_bytes: size,
        })
    })
    .await
    .map_err(storage_error)??;
    if !state
        .archive_auth
        .read()
        .await
        .session_allows(&session, Access::Admin)
    {
        return Err(err(
            StatusCode::FORBIDDEN,
            "administrator authorization revoked",
        ));
    }
    Ok(Json(preview))
}

pub async fn start(
    State(state): State<AppState>,
    Extension(session): Extension<SessionInfo>,
    Json(req): Json<StartRequest>,
) -> Result<Json<Progress>, UploadError> {
    let limit = state.config.read().await.quota_bytes;
    if req.size_bytes > limit {
        return Err(err(
            StatusCode::INSUFFICIENT_STORAGE,
            "resumable upload exceeds archive quota",
        ));
    }
    if !is_valid_sha256(&req.sha256) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "invalid resumable upload digest",
        ));
    }
    if req
        .base_sha256
        .as_ref()
        .is_some_and(|digest| !req.guarded || !is_valid_sha256(digest))
    {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "invalid guarded upload baseline",
        ));
    }
    if let Some(expected) = req.expected_base_version.as_deref() {
        if !session.allows(Access::Admin) {
            return Err(err(StatusCode::FORBIDDEN, "administrator preview required"));
        }
        if !req.guarded || req.base_sha256.is_none() || !is_valid_sha256(expected) {
            return Err(err(StatusCode::BAD_REQUEST, "invalid expected archive snapshot"));
        }
    }
    let owner = session_owner(&state, &session).await;
    let lease = state.writes.acquire(&req.path).map_err(lease_error)?;
    let inspected = if session.allows(Access::Read) {
        let sb = state.sandbox.clone();
        let path = req.path.clone();
        let size = if req.guarded {
            None
        } else {
            Some(req.size_bytes)
        };
        let hold = lease.clone();
        tokio::task::spawn_blocking(move || {
            let _lease = hold;
            inspect_target(&sb, &path, size)
        })
        .await
        .map_err(storage_error)?
        .map_err(storage_error)?
    } else {
        None
    };
    let commit = state.writes.commit.clone().lock_owned().await;
    let auth = state.archive_auth.clone().read_owned().await;
    if !auth.session_allows(&session, Access::Upload) {
        return Err(err(StatusCode::FORBIDDEN, "upload authorization revoked"));
    }
    let sb = state.sandbox.clone();
    let store = state.resume_store.clone();
    let writes = state.writes.clone();
    tokio::task::spawn_blocking(move || {
        let _commit = commit;
        let _auth = auth;
        sb.resolve_write(&req.path)
            .map_err(|_| err(StatusCode::BAD_REQUEST, "invalid archive path"))?;
        let (existing, version) = existing_snapshot(&sb, &req.path)?;
        // A previewed overwrite must match the exact remote snapshot, even
        // when someone replaced it with identical bytes since the preview.
        if req
            .expected_base_version
            .as_deref()
            .is_some_and(|expected| version.as_deref() != Some(expected))
        {
            return Err(err(
                StatusCode::CONFLICT,
                "previewed destination changed; refresh conflict preview",
            ));
        }
        let current_digest = inspected
            .as_ref()
            .filter(|(snapshot, _)| Some(snapshot) == version.as_ref())
            .map(|(_, digest)| digest.as_str());
        if req.expected_base_version.is_some() && current_digest != req.base_sha256.as_deref() {
            return Err(err(
                StatusCode::CONFLICT,
                "previewed content changed; refresh conflict preview",
            ));
        }
        if current_digest == Some(req.sha256.as_str()) && existing == req.size_bytes {
            let id = key(&owner, &req.path, req.size_bytes, &req.sha256);
            // This scope's old partial is redundant now that exact committed
            // bytes have been verified. Failure to remove is harmless.
            let _ = store.discard(&id);
            return Ok(Json(Progress {
                id,
                offset: existing,
                size_bytes: existing,
                completed: true,
            }));
        }
        if req.guarded {
            match req.base_sha256.as_deref() {
                None if version.is_some() => {
                    return Err(err(
                        StatusCode::CONFLICT,
                        "remote file already exists without confirmed baseline",
                    ))
                }
                Some(baseline) if version.is_none() || current_digest != Some(baseline) => {
                    return Err(err(
                        StatusCode::CONFLICT,
                        "remote content changed or was deleted since confirmed baseline",
                    ))
                }
                _ => {}
            }
        }
        lease
            .reserve(
                compute_archive_usage(&sb).map_err(storage_error)?,
                existing,
                req.size_bytes,
                limit,
            )
            .map_err(lease_error)?;
        store
            .start(&owner, &req, version, |path| writes.path_active(path))
            .map(Json)
    })
    .await
    .map_err(storage_error)?
}

#[derive(Deserialize)]
pub struct ChunkQuery {
    offset: u64,
}
pub async fn chunk(
    State(state): State<AppState>,
    Extension(session): Extension<SessionInfo>,
    AxumPath(id): AxumPath<String>,
    axum::extract::Query(query): axum::extract::Query<ChunkQuery>,
    headers: HeaderMap,
    body: Body,
) -> Result<Json<Progress>, UploadError> {
    let length = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|n| *n > 0 && *n <= CHUNK_BYTES)
        .ok_or(err(
            StatusCode::BAD_REQUEST,
            "chunk length must be 1..4 MiB",
        ))?;
    let expected = headers
        .get("x-p2p-sha256")
        .and_then(|v| v.to_str().ok())
        .filter(|s| is_valid_sha256(s))
        .ok_or(err(StatusCode::BAD_REQUEST, "valid chunk SHA-256 required"))?
        .to_owned();
    let owner = session_owner(&state, &session).await;
    let store = state.resume_store.clone();
    let lookup = id.clone();
    let scope = owner.clone();
    let m = tokio::task::spawn_blocking(move || store.get(&lookup, &scope))
        .await
        .map_err(storage_error)?
        .map_err(storage_error)?
        .ok_or(err(StatusCode::NOT_FOUND, "upload session unavailable"))?;
    let slot = state
        .upload_slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| err(StatusCode::SERVICE_UNAVAILABLE, "upload busy"))?;
    let lease = state.writes.acquire(&m.path).map_err(lease_error)?;
    let data = tokio::time::timeout(Duration::from_secs(60), to_bytes(body, CHUNK_BYTES))
        .await
        .map_err(|_| err(StatusCode::REQUEST_TIMEOUT, "chunk timed out"))?
        .map_err(|_| err(StatusCode::BAD_REQUEST, "chunk interrupted or oversized"))?;
    if data.len() != length || sha256_hex(&Sha256::digest(&data).into()) != expected {
        return Err(err(
            StatusCode::UNPROCESSABLE_ENTITY,
            "chunk SHA-256 or length mismatch",
        ));
    }
    let auth = state.archive_auth.clone().read_owned().await;
    if !auth.session_allows(&session, Access::Upload) {
        return Err(err(StatusCode::FORBIDDEN, "upload authorization revoked"));
    }
    let store = state.resume_store.clone();
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        let _lease = lease;
        let _auth = auth;
        store.append(&id, &owner, query.offset, &data).map(Json)
    })
    .await
    .map_err(storage_error)?
}

pub async fn finish(
    State(state): State<AppState>,
    Extension(session): Extension<SessionInfo>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<QuotaStatus>, UploadError> {
    let owner = session_owner(&state, &session).await;
    let store = state.resume_store.clone();
    let lookup = id.clone();
    let scope = owner.clone();
    let m = tokio::task::spawn_blocking(move || store.get(&lookup, &scope))
        .await
        .map_err(storage_error)?
        .map_err(storage_error)?
        .ok_or(err(StatusCode::NOT_FOUND, "upload session unavailable"))?;
    let slot = state
        .upload_slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| err(StatusCode::SERVICE_UNAVAILABLE, "upload busy"))?;
    let lease = state.writes.acquire(&m.path).map_err(lease_error)?;
    let limit = state.config.read().await.quota_bytes;
    let sb = state.sandbox.clone();
    let store = state.resume_store.clone();
    let hold = lease.clone();
    let manifest = m.clone();
    let commit = state.writes.commit.clone().lock_owned().await;
    let target = tokio::task::spawn_blocking(move || {
        let _commit = commit;
        let target = sb
            .resolve_write(&manifest.path)
            .map_err(|_| err(StatusCode::BAD_REQUEST, "invalid archive path"))?;
        let (existing, version) = existing_snapshot(&sb, &manifest.path)?;
        if version != manifest.base_version {
            return Err(err(
                StatusCode::CONFLICT,
                "destination changed since upload began",
            ));
        }
        hold.reserve(
            compute_archive_usage(&sb).map_err(storage_error)?,
            existing,
            manifest.size,
            limit,
        )
        .map_err(lease_error)?;
        if !valid_file(&store.part(&manifest.id)).map_err(storage_error)?
            || fs::metadata(store.part(&manifest.id))
                .map_err(storage_error)?
                .len()
                != manifest.size
        {
            return Err(err(StatusCode::CONFLICT, "upload session incomplete"));
        }
        Ok::<_, UploadError>(target)
    })
    .await
    .map_err(storage_error)??;
    // Verify and copy to a true same-directory stage, OUTSIDE global lock.
    // The path lease remains held through all blocking work, even on cancellation.
    let hold = lease.clone();
    let manifest = m.clone();
    let path = target.clone();
    let store = state.resume_store.clone();
    let sb = state.sandbox.clone();
    let history = state.history_store.clone();
    let stage = tokio::task::spawn_blocking(move || {
        let _lease = hold;
        let mut input = File::open(store.part(&manifest.id)).map_err(storage_error)?;
        let parent = path
            .parent()
            .ok_or(err(StatusCode::BAD_REQUEST, "invalid archive path"))?;
        let mut stage = tempfile::Builder::new()
            .prefix(shared_core::sandbox::STAGE_PREFIX)
            .tempfile_in(parent)
            .map_err(storage_error)?;
        let mut hash = Sha256::new();
        let mut read = 0u64;
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            let n = input.read(&mut buffer).map_err(storage_error)?;
            if n == 0 {
                break;
            }
            read = read
                .checked_add(n as u64)
                .filter(|n| *n <= manifest.size)
                .ok_or(err(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "partial size changed",
                ))?;
            hash.update(&buffer[..n]);
            stage
                .as_file_mut()
                .write_all(&buffer[..n])
                .map_err(storage_error)?;
        }
        if read != manifest.size || sha256_hex(&hash.finalize().into()) != manifest.sha256 {
            drop(input);
            store.discard(&manifest.id).map_err(storage_error)?;
            return Err(err(
                StatusCode::UNPROCESSABLE_ENTITY,
                "complete upload digest mismatch",
            ));
        }
        stage.as_file_mut().flush().map_err(storage_error)?;
        stage.as_file().sync_all().map_err(storage_error)?;
        if let Some(version) = manifest.base_version.as_deref() {
            history
                .capture(&sb, &manifest.path, version, "replace")
                .map_err(crate::routes::history_error)?;
        }
        Ok::<_, UploadError>(stage)
    })
    .await
    .map_err(storage_error)??;
    let commit = state.writes.commit.clone().lock_owned().await;
    let auth = state.archive_auth.clone().read_owned().await;
    if !auth.session_allows(&session, Access::Upload) {
        return Err(err(StatusCode::FORBIDDEN, "upload authorization revoked"));
    }
    let sb = state.sandbox.clone();
    let store = state.resume_store.clone();
    tokio::task::spawn_blocking(move || {
        let _commit = commit;
        let _auth = auth;
        let _slot = slot;
        let final_target = sb
            .resolve_write(&m.path)
            .map_err(|_| err(StatusCode::BAD_REQUEST, "invalid archive path"))?;
        let (existing, version) = existing_snapshot(&sb, &m.path)?;
        if final_target != target || version != m.base_version {
            return Err(err(
                StatusCode::CONFLICT,
                "destination changed since upload began",
            ));
        }
        let used = compute_archive_usage(&sb).map_err(storage_error)?;
        lease
            .reserve(used, existing, m.size, limit)
            .map_err(lease_error)?;
        let updated = used
            .checked_sub(existing)
            .and_then(|n| n.checked_add(m.size))
            .ok_or(err(StatusCode::INSUFFICIENT_STORAGE, "quota overflow"))?;
        stage.persist(&target).map_err(storage_error)?;
        lease.release();
        #[cfg(unix)]
        File::open(
            target
                .parent()
                .ok_or(err(StatusCode::BAD_REQUEST, "invalid archive path"))?,
        )
        .and_then(|dir| dir.sync_all())
        .map_err(storage_error)?;
        // A committed file must be acknowledged even if private cleanup fails.
        if store.discard(&m.id).is_err() {
            tracing::warn!("committed upload session cleanup pending");
        }
        Ok::<_, UploadError>(Json(QuotaStatus::from_usage(updated, limit)))
    })
    .await
    .map_err(storage_error)?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn private_staging_budget_offsets_identity_and_restart() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("sessions");
        let owner = hash_scope(&["fixture-owner"]);
        let other = hash_scope(&["other-owner"]);
        let req = StartRequest {
            path: "a".into(),
            size_bytes: 6,
            sha256: sha256_hex(&Sha256::digest(b"abcdef").into()),
            guarded: false,
            base_sha256: None,
            expected_base_version: None,
        };
        let store = ResumeStore::open(root.clone(), 10).unwrap();
        let first = store.start(&owner, &req, None, |_| false).unwrap();
        assert_eq!(first.offset, 0);
        assert!(store.get(&first.id, &other).unwrap().is_none());
        assert_eq!(
            store.append(&first.id, &owner, 0, b"abc").unwrap().offset,
            3
        );
        assert_eq!(
            store.append(&first.id, &owner, 0, b"x").unwrap_err().0,
            StatusCode::CONFLICT
        );
        let b = StartRequest {
            path: "b".into(),
            size_bytes: 5,
            sha256: "1".repeat(64),
            guarded: false,
            base_sha256: None,
            expected_base_version: None,
        };
        assert_eq!(
            store.start(&owner, &b, None, |_| false).unwrap_err().0,
            StatusCode::INSUFFICIENT_STORAGE
        );
        drop(store);
        let store = ResumeStore::open(root, 10).unwrap();
        let resumed = store.start(&owner, &req, None, |_| false).unwrap();
        assert_eq!(resumed.offset, 3);
        assert_eq!(resumed.id, first.id);
        assert_eq!(
            store
                .start(&owner, &req, Some("a".repeat(64)), |_| false)
                .unwrap_err()
                .0,
            StatusCode::CONFLICT
        );
        assert_eq!(
            store.append(&first.id, &owner, 3, b"def").unwrap().offset,
            6
        );
        store.discard(&first.id).unwrap();
        assert!(store.start(&owner, &b, None, |_| false).is_ok());
    }

    #[test]
    fn recover_orphan_and_expired_sessions_only_in_private_store() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("sessions");
        let owner = hash_scope(&["fixture-owner"]);
        let req = StartRequest {
            path: "a".into(),
            size_bytes: 6,
            sha256: "2".repeat(64),
            guarded: false,
            base_sha256: None,
            expected_base_version: None,
        };
        let store = ResumeStore::open(root.clone(), 100).unwrap();
        let progress = store.start(&owner, &req, None, |_| false).unwrap();
        let mut m = store.get(&progress.id, &owner).unwrap().unwrap();
        m.touched = 0;
        store.persist(&m).unwrap();
        let orphan = root.join(format!("{}.part", "3".repeat(64)));
        fs::write(&orphan, b"orphan").unwrap();
        let keep = root.join("normal-file");
        fs::write(&keep, b"keep").unwrap();
        assert_eq!(store.recover(|path| path == "a").unwrap().len(), 1);
        assert!(!orphan.exists());
        drop(store);
        let store = ResumeStore::open(root, 100).unwrap();
        assert!(store.get(&progress.id, &owner).unwrap().is_none());
        assert_eq!(fs::read(keep).unwrap(), b"keep");
    }
}
