//! Archive authorization is separate from the P2P NodeId ACL.
//! The bootstrap admin token never appears in an issued device credential.
use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Utc};
use rand::{rngs::OsRng, RngCore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use shared_core::protocol::is_valid_access_token;
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};
use subtle::ConstantTimeEq;

const MAX_DEVICES: usize = 64;
const MAX_STORE_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArchivePermissions {
    pub read: bool,
    pub upload: bool,
    pub delete: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub history_read: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub history_restore: bool,
}
fn is_false(value: &bool) -> bool {
    !*value
}

impl ArchivePermissions {
    pub const ADMIN: Self = Self {
        read: true,
        upload: true,
        delete: true,
        history_read: true,
        history_restore: true,
    };
    #[cfg(test)]
    pub const READER: Self = Self {
        read: true,
        upload: false,
        delete: false,
        history_read: false,
        history_restore: false,
    };

    fn valid(self) -> bool {
        (self.read || self.upload || self.delete)
            && (!self.history_read || self.read)
            && (!self.history_restore || (self.read && self.upload && self.history_read))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArchiveDevice {
    pub id: String,
    pub label: String,
    pub permissions: ArchivePermissions,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionInfo {
    pub admin: bool,
    pub device_id: Option<String>,
    pub permissions: ArchivePermissions,
}

#[derive(Clone, Copy)]
pub enum Access {
    Any,
    Read,
    Upload,
    Delete,
    HistoryRead,
    HistoryRestore,
    Admin,
}

impl SessionInfo {
    pub fn allows(&self, access: Access) -> bool {
        match access {
            Access::Any => true,
            Access::Admin => self.admin,
            Access::Read => self.permissions.read,
            Access::Upload => self.permissions.upload,
            Access::Delete => self.permissions.delete,
            Access::HistoryRead => self.admin || (self.permissions.read && self.permissions.history_read),
            Access::HistoryRestore => self.admin || (self.permissions.read && self.permissions.upload
                && self.permissions.history_read && self.permissions.history_restore),
        }
    }
}

/// Returned once, only to the already-authenticated administrator over TLS.
/// Intentionally has no Debug implementation.
#[derive(Serialize)]
pub struct IssuedCredential {
    pub device: ArchiveDevice,
    pub token: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IssueRequest {
    pub label: String,
    pub permissions: ArchivePermissions,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    device: ArchiveDevice,
    digest: [u8; 32],
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoreData {
    version: u8,
    devices: Vec<Entry>,
}

impl Default for StoreData {
    fn default() -> Self {
        Self {
            version: 1,
            devices: Vec::new(),
        }
    }
}

pub struct ArchiveAuthStore {
    file: PathBuf,
    data: StoreData,
    healthy: bool,
}

#[derive(Debug)]
pub enum MutationError {
    InvalidRequest,
    Limit,
    Unavailable,
}

impl ArchiveAuthStore {
    pub fn state_directory(&self) -> &Path {
        self.file.parent().expect("validated state file parent")
    }

    pub fn open(archive_root: &Path, state_dir: Option<PathBuf>) -> Result<Self> {
        let archive_root = fs::canonicalize(archive_root)?;
        let dir = match state_dir {
            Some(dir) => dir,
            None => {
                let name = archive_root
                    .file_name()
                    .ok_or_else(|| anyhow!("Archive root must have a separate state directory"))?;
                let mut name = name.to_os_string();
                name.push(".security");
                archive_root.with_file_name(name)
            }
        };
        // Validate the prospective parent BEFORE creating the state directory.
        // A bad setting must not create authorization state inside file data.
        let parent = dir
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let mut ancestor = parent;
        while !ancestor
            .try_exists()
            .context("Cannot inspect archive state directory parent")?
        {
            ancestor = ancestor
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
        }
        let canonical_ancestor = fs::canonicalize(ancestor)?;
        if canonical_ancestor.starts_with(&archive_root) {
            bail!("Archive state directory must be outside the shared archive");
        }
        if dir.try_exists()? {
            let existing = fs::canonicalize(&dir)?;
            if existing.starts_with(&archive_root) || archive_root.starts_with(&existing) {
                bail!("Archive state directory must be isolated from the shared archive");
            }
        }
        if !dir.try_exists()? {
            let mut builder = fs::DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder.create(&dir)?;
        }
        let dir = fs::canonicalize(dir)?;
        if dir.starts_with(&archive_root) || archive_root.starts_with(&dir) {
            bail!("Archive state directory must be isolated from the shared archive");
        }
        let file = dir.join("archive-devices.json");
        let data = match fs::symlink_metadata(&file) {
            Ok(meta) => {
                if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > MAX_STORE_BYTES
                {
                    bail!("Invalid authorization registry file");
                }
                let mut bytes = Vec::new();
                File::open(&file)?
                    .take(MAX_STORE_BYTES + 1)
                    .read_to_end(&mut bytes)?;
                if bytes.len() as u64 > MAX_STORE_BYTES {
                    bail!("Authorization registry exceeds size limit");
                }
                serde_json::from_slice(&bytes).context("Invalid archive authorization registry")?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => StoreData::default(),
            Err(e) => return Err(e.into()),
        };
        validate_data(&data)?;
        Ok(Self {
            file,
            data,
            healthy: true,
        })
    }

    pub fn list(&self) -> Result<Vec<ArchiveDevice>, MutationError> {
        if !self.healthy {
            return Err(MutationError::Unavailable);
        }
        Ok(self
            .data
            .devices
            .iter()
            .map(|entry| entry.device.clone())
            .collect())
    }

    pub fn authenticate(&self, admin: &str, supplied: &str) -> Option<SessionInfo> {
        if !is_valid_access_token(supplied) {
            return None;
        }
        let supplied_hash = digest(supplied);
        if is_valid_access_token(admin) && bool::from(digest(admin).ct_eq(&supplied_hash)) {
            return Some(SessionInfo {
                admin: true,
                device_id: None,
                permissions: ArchivePermissions::ADMIN,
            });
        }
        if !self.healthy {
            return None;
        }
        self.data
            .devices
            .iter()
            .find(|d| bool::from(d.digest.ct_eq(&supplied_hash)))
            .map(|entry| SessionInfo {
                admin: false,
                device_id: Some(entry.device.id.clone()),
                permissions: entry.device.permissions,
            })
    }

    /// Revalidate a previously authenticated session before committing writes.
    /// Existing authenticated admin sessions remain bounded by the process's
    /// immutable bootstrap master credential.
    pub fn session_allows(&self, session: &SessionInfo, access: Access) -> bool {
        if session.admin {
            return session.allows(access);
        }
        self.healthy
            && self.data.devices.iter().any(|entry| {
                Some(&entry.device.id) == session.device_id.as_ref()
                    && SessionInfo {
                        admin: false,
                        device_id: session.device_id.clone(),
                        permissions: entry.device.permissions,
                    }
                    .allows(access)
            })
    }

    pub fn issue(&mut self, request: IssueRequest) -> Result<IssuedCredential, MutationError> {
        if !self.healthy {
            return Err(MutationError::Unavailable);
        }
        let label = request.label.trim();
        if !valid_label(label) || !request.permissions.valid() {
            return Err(MutationError::InvalidRequest);
        }
        if self.data.devices.len() >= MAX_DEVICES {
            return Err(MutationError::Limit);
        }
        let token = random_token().map_err(|_| MutationError::Unavailable)?;
        let id = random_token().map_err(|_| MutationError::Unavailable)?;
        if self
            .data
            .devices
            .iter()
            .any(|e| e.device.id == id || e.digest == digest(&token))
        {
            return Err(MutationError::Unavailable);
        }
        let device = ArchiveDevice {
            id,
            label: label.to_owned(),
            permissions: request.permissions,
            created_at: Utc::now(),
        };
        let mut next = self.data.clone();
        next.devices.push(Entry {
            device: device.clone(),
            digest: digest(&token),
        });
        self.commit(next)?;
        Ok(IssuedCredential { device, token })
    }

    pub fn revoke(&mut self, id: &str) -> Result<bool, MutationError> {
        if !self.healthy {
            return Err(MutationError::Unavailable);
        }
        let mut next = self.data.clone();
        let before = next.devices.len();
        next.devices.retain(|e| e.device.id != id);
        if next.devices.len() == before {
            return Ok(false);
        }
        self.commit(next)?;
        Ok(true)
    }

    fn commit(&mut self, next: StoreData) -> Result<(), MutationError> {
        if persist(&self.file, &next).is_err() {
            // Fail closed for all device credentials, including failed revokes.
            self.healthy = false;
            return Err(MutationError::Unavailable);
        }
        self.data = next;
        Ok(())
    }
}

fn valid_label(label: &str) -> bool {
    !label.is_empty()
        && label == label.trim()
        && label.chars().count() <= 64
        && !label.chars().any(char::is_control)
}

fn validate_data(data: &StoreData) -> Result<()> {
    if data.version != 1 || data.devices.len() > MAX_DEVICES {
        bail!("Unsupported archive authorization registry");
    }
    let mut ids = HashSet::new();
    let mut hashes = HashSet::new();
    for entry in &data.devices {
        if !valid_label(&entry.device.label)
            || !is_valid_access_token(&entry.device.id)
            || !entry.device.permissions.valid()
            || entry.digest == [0; 32]
            || !ids.insert(&entry.device.id)
            || !hashes.insert(entry.digest)
        {
            bail!("Malformed archive authorization registry");
        }
    }
    Ok(())
}

fn persist(file: &Path, data: &StoreData) -> Result<()> {
    let parent = file
        .parent()
        .ok_or_else(|| anyhow!("Invalid registry path"))?;
    let mut stage = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(stage.as_file_mut(), data)?;
    stage.as_file_mut().flush()?;
    stage.as_file().sync_all()?;
    stage.persist(file).map_err(|e| e.error)?;
    #[cfg(unix)]
    File::open(parent)?.sync_all()?;
    Ok(())
}

fn digest(value: &str) -> [u8; 32] {
    Sha256::digest(value.as_bytes()).into()
}

fn random_token() -> Result<String> {
    use std::fmt::Write as _;
    for _ in 0..4 {
        let mut bytes = [0u8; 32];
        OsRng
            .try_fill_bytes(&mut bytes)
            .map_err(|_| anyhow!("OS random source unavailable"))?;
        let mut out = String::with_capacity(64);
        for byte in bytes {
            write!(&mut out, "{byte:02x}")?;
        }
        if is_valid_access_token(&out) {
            return Ok(out);
        }
    }
    bail!("OS random source unavailable")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_permissions_do_not_grant_history_and_restore_requires_explicit_read_write() {
        let legacy:ArchivePermissions=serde_json::from_str(r#"{"read":true,"upload":true,"delete":true}"#).unwrap();
        assert!(legacy.valid());
        assert!(!legacy.history_read && !legacy.history_restore);
        let read=ArchivePermissions{history_read:true,..legacy};
        assert!(read.valid());
        let restore=ArchivePermissions{history_restore:true,..read};
        assert!(restore.valid());
        assert!(!ArchivePermissions{upload:false,..restore}.valid());
        assert!(!ArchivePermissions{history_read:false,..restore}.valid());
        let session=SessionInfo{admin:false,device_id:Some("device".into()),permissions:legacy};
        assert!(!session.allows(Access::HistoryRead));
        assert!(!session.allows(Access::HistoryRestore));
    }

    #[test]
    fn separate_roles_revocation_and_digest_only_persistence() {
        let folder = tempfile::tempdir().unwrap();
        let archive = folder.path().join("archive");
        fs::create_dir(&archive).unwrap();
        let admin = random_token().unwrap();
        let mut store = ArchiveAuthStore::open(&archive, None).unwrap();
        assert!(store
            .authenticate(&admin, &admin)
            .unwrap()
            .allows(Access::Admin));
        let reader = store
            .issue(IssueRequest {
                label: "Phone".into(),
                permissions: ArchivePermissions::READER,
            })
            .unwrap();
        let writer = store
            .issue(IssueRequest {
                label: "PC".into(),
                permissions: ArchivePermissions {
                    read: true,
                    upload: true,
                    delete: false,
                    history_read: false,
                    history_restore: false,
                },
            })
            .unwrap();
        assert_ne!(reader.token, writer.token);
        let session = store.authenticate(&admin, &reader.token).unwrap();
        assert!(session.allows(Access::Read));
        assert!(!session.allows(Access::Upload));
        assert!(!session.allows(Access::Delete));
        assert!(!session.allows(Access::Admin));
        assert!(store
            .authenticate(&admin, &writer.token)
            .unwrap()
            .allows(Access::Upload));
        let json = fs::read_to_string(&store.file).unwrap();
        assert!(
            !json.contains(&reader.token)
                && !json.contains(&writer.token)
                && !json.contains(&admin)
        );
        let mut reopened = ArchiveAuthStore::open(&archive, None).unwrap();
        assert!(reopened.revoke(&reader.device.id).unwrap());
        assert!(ArchiveAuthStore::open(&archive, None)
            .unwrap()
            .authenticate(&admin, &reader.token)
            .is_none());
        assert!(reopened.authenticate(&admin, &writer.token).is_some());
    }

    #[test]
    fn rejects_registry_inside_archive_and_malformed_storage() {
        let folder = tempfile::tempdir().unwrap();
        let archive = folder.path().join("archive");
        fs::create_dir(&archive).unwrap();
        assert!(ArchiveAuthStore::open(&archive, Some(archive.join("auth"))).is_err());
        assert!(!archive.join("auth").exists());
        let store = ArchiveAuthStore::open(&archive, None).unwrap();
        fs::write(&store.file, b"corrupt").unwrap();
        assert!(ArchiveAuthStore::open(&archive, None).is_err());
    }
}
