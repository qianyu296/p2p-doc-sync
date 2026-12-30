//! Private, bounded immutable snapshots. Publish bytes and metadata together
//! before a destructive archive mutation; never expose this tree via sharing.
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use shared_core::{
    integrity::{file_snapshot_version, is_valid_sha256, sha256_hex},
    SharedSandbox,
};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};
const MAX_RECORDS: usize = 10_000;
const MAX_META: u64 = 16 * 1024;
const STAGE_PREFIX: &str = ".history-stage-";

#[derive(Debug)]
pub struct HistoryFull;
impl std::fmt::Display for HistoryFull {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("archive history capacity exhausted")
    }
}
impl std::error::Error for HistoryFull {}
#[derive(Debug)]
pub struct HistoryChanged;
impl std::fmt::Display for HistoryChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("archive source changed before history capture")
    }
}
impl std::error::Error for HistoryChanged {}
fn open_source(sb: &SharedSandbox, path: &str) -> Result<File> {
    match sb.open_read(path) {
        Ok(f) => Ok(f),
        Err(shared_core::SandboxError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            Err(HistoryChanged.into())
        }
        Err(e) => Err(e.into()),
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Version {
    schema: u8,
    pub id: String,
    pub relative_path: String,
    pub source_version: String,
    pub sha256: String,
    pub size_bytes: u64,
    pub saved_at: i64,
    pub reason: String,
}

#[derive(Serialize)]
pub struct HistoryPage {
    pub versions: Vec<Version>,
    pub next_after: Option<String>,
    pub history_used_bytes: u64,
    pub history_limit_bytes: u64,
    pub total_records: usize,
}

pub struct HistoryStore {
    root: PathBuf,
    limit: u64,
    gate: Mutex<()>,
}

fn id_for(path: &str, version: &str, reason: &str) -> Result<String> {
    Ok(sha256_hex(
        &Sha256::digest(serde_json::to_vec(&(path, version, reason))?).into(),
    ))
}
fn relative_valid(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 4096
        && path.split('/').all(|p| {
            !p.is_empty()
                && p != "."
                && p != ".."
                && !p.chars().any(|c| c.is_control() || c == '\\' || c == ':')
        })
}
fn regular(path: &Path) -> Result<fs::Metadata> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.file_type().is_symlink() {
        bail!("invalid history file");
    }
    Ok(meta)
}
fn directory(path: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        bail!("invalid history directory");
    }
    Ok(())
}
fn sync_dir(path: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}
fn record(root: &Path, id: &str) -> Result<Version> {
    if !is_valid_sha256(id) {
        bail!("invalid history ID");
    }
    let path = root.join(id);
    directory(&path)?;
    let meta_path = path.join("version.json");
    if regular(&meta_path)?.len() > MAX_META {
        bail!("oversized history record");
    }
    let mut raw = Vec::new();
    File::open(&meta_path)?
        .take(MAX_META + 1)
        .read_to_end(&mut raw)?;
    if raw.len() as u64 > MAX_META {
        bail!("oversized history record");
    }
    let v: Version = serde_json::from_slice(&raw)?;
    if v.schema != 1
        || v.id != id
        || !relative_valid(&v.relative_path)
        || !is_valid_sha256(&v.source_version)
        || !is_valid_sha256(&v.sha256)
        || !matches!(
            v.reason.as_str(),
            "delete" | "replace" | "cleanup" | "restore"
        )
        || id_for(&v.relative_path, &v.source_version, &v.reason)? != id
        || regular(&path.join("content"))?.len() != v.size_bytes
    {
        bail!("invalid history record");
    }
    if fs::read_dir(&path)?.take(3).count() != 2 {
        bail!("unexpected history files");
    }
    Ok(v)
}
fn copy_hash(mut input: impl Read, mut output: impl Write, size: u64) -> Result<String> {
    let mut remaining = size;
    let mut digest = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    while remaining > 0 {
        let want = remaining.min(buffer.len() as u64) as usize;
        let n = input.read(&mut buffer[..want])?;
        if n == 0 {
            bail!("history source truncated");
        }
        digest.update(&buffer[..n]);
        output.write_all(&buffer[..n])?;
        remaining -= n as u64;
    }
    if input.read(&mut buffer[..1])? != 0 {
        bail!("history source grew");
    }
    Ok(sha256_hex(&digest.finalize().into()))
}

impl HistoryStore {
    pub fn open(root: PathBuf, archive_root: &Path, limit: u64) -> Result<Self> {
        if limit == 0 {
            bail!("invalid history capacity");
        }
        let parent = fs::canonicalize(root.parent().context("history parent missing")?)?;
        let archive_root = fs::canonicalize(archive_root)?;
        if parent.starts_with(&archive_root) || archive_root.starts_with(&parent) {
            bail!("history directory must be private and separate");
        }
        if !root.try_exists()? {
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder.create(&root)?;
        }
        directory(&root)?;
        let root = fs::canonicalize(root)?;
        if root.starts_with(&archive_root) || archive_root.starts_with(&root) {
            bail!("invalid history root");
        }
        let store = Self {
            root,
            limit,
            gate: Mutex::new(()),
        };
        // Only process-generated unpublished stages can be reclaimed. Never
        // remove committed records or unknown files when recovery is uncertain.
        for entry in fs::read_dir(&store.root)?.take(MAX_RECORDS + 2) {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_str().context("invalid history filename")?;
            if let Some(suffix) = name.strip_prefix(STAGE_PREFIX) {
                if suffix.len() != 16 || !suffix.bytes().all(|c| c.is_ascii_alphanumeric()) {
                    bail!("invalid history stage");
                }
                directory(&entry.path())?;
                for file in fs::read_dir(entry.path())? {
                    let file = file?;
                    if !matches!(file.file_name().to_str(), Some("content" | "version.json")) {
                        bail!("unknown staging content");
                    }
                    regular(&file.path())?;
                }
                fs::remove_dir_all(entry.path())?;
            }
        }
        sync_dir(&store.root)?;
        store.usage()?;
        Ok(store)
    }
    fn usage(&self) -> Result<(usize, u64)> {
        let mut count = 0;
        let mut bytes = 0u64;
        for e in fs::read_dir(&self.root)? {
            count += 1;
            if count > MAX_RECORDS {
                bail!("too many history records");
            }
            let e = e?;
            let name = e.file_name();
            let v = record(
                &self.root,
                name.to_str().context("invalid history filename")?,
            )?;
            bytes = bytes
                .checked_add(v.size_bytes)
                .ok_or_else(|| anyhow!("history size overflow"))?;
        }
        Ok((count, bytes))
    }
    pub fn get(&self, id: &str) -> Result<Option<Version>> {
        if !is_valid_sha256(id) {
            return Ok(None);
        }
        let dir = self.root.join(id);
        match fs::symlink_metadata(&dir) {
            Ok(_) => record(&self.root, id).map(Some),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn list(
        &self,
        after: Option<&str>,
        limit: usize,
        path: Option<&str>,
    ) -> Result<HistoryPage> {
        if !(1..=50).contains(&limit)
            || after.is_some_and(|v| !is_valid_sha256(v))
            || path.is_some_and(|p| !relative_valid(p))
        {
            bail!("invalid history query");
        }
        let _guard = self
            .gate
            .lock()
            .map_err(|_| anyhow!("history store unavailable"))?;
        let mut ids = Vec::new();
        for e in fs::read_dir(&self.root)? {
            let e = e?;
            if ids.len() >= MAX_RECORDS {
                bail!("too many history records");
            }
            ids.push(
                e.file_name()
                    .into_string()
                    .map_err(|_| anyhow!("invalid history filename"))?,
            );
        }
        let cursor = after.map(|id| record(&self.root, id)).transpose()?;
        let count = ids.len();
        let mut used = 0u64;
        let mut page = Vec::new();
        // Keep only the newest limit+1 results while scanning the bounded
        // registry, with ID tie-breaks for stable cursor pagination.
        let newer =
            |a: &Version, b: &Version| b.saved_at.cmp(&a.saved_at).then_with(|| a.id.cmp(&b.id));
        for id in ids {
            let v = record(&self.root, &id)?;
            used = used
                .checked_add(v.size_bytes)
                .ok_or_else(|| anyhow!("history size overflow"))?;
            if cursor
                .as_ref()
                .is_some_and(|last| newer(&v, last) != std::cmp::Ordering::Greater)
                || path.is_some_and(|p| v.relative_path != p)
            {
                continue;
            }
            page.push(v);
            page.sort_unstable_by(newer);
            page.truncate(limit + 1);
        }
        let more = page.len() > limit;
        page.truncate(limit);
        let next_after = if more {
            page.last().map(|v| v.id.clone())
        } else {
            None
        };
        Ok(HistoryPage {
            versions: page,
            next_after,
            history_used_bytes: used,
            history_limit_bytes: self.limit,
            total_records: count,
        })
    }

    /// Copy only verified immutable saved bytes into the archive's private
    /// stage; the caller publishes after rechecking the target precondition.
    pub fn copy_version(&self, id: &str, output: &mut File) -> Result<Version> {
        let v = self
            .get(id)?
            .ok_or_else(|| anyhow!("history record missing"))?;
        let input = File::open(self.root.join(id).join("content"))?;
        if copy_hash(input, &mut *output, v.size_bytes)? != v.sha256 {
            bail!("history digest mismatch");
        }
        output.sync_all()?;
        Ok(v)
    }

    /// Call with the archive path lease held. The
    /// history store also serializes its own bounded writes.
    pub fn capture(
        &self,
        sb: &SharedSandbox,
        path: &str,
        expected_version: &str,
        reason: &str,
    ) -> Result<()> {
        if !relative_valid(path)
            || !is_valid_sha256(expected_version)
            || !matches!(reason, "delete" | "replace" | "cleanup" | "restore")
        {
            bail!("invalid history capture request");
        }
        let _guard = self
            .gate
            .lock()
            .map_err(|_| anyhow!("history store unavailable"))?;
        let file = open_source(sb, path)?;
        if file_snapshot_version(path, &file)? != expected_version {
            return Err(HistoryChanged.into());
        }
        let size = file.metadata()?.len();
        let id = id_for(path, expected_version, reason)?;
        let target = self.root.join(&id);
        if target.try_exists()? {
            // A crash may occur after preservation but before mutation. Reuse
            // only a fully verified existing record; never overwrite it.
            let prior = record(&self.root, &id)?;
            if prior.size_bytes != size
                || copy_hash(&file, std::io::sink(), size)? != prior.sha256
                || copy_hash(File::open(target.join("content"))?, std::io::sink(), size)?
                    != prior.sha256
            {
                bail!("existing history does not match source");
            }
            if file_snapshot_version(path, &open_source(sb, path)?)? != expected_version {
                return Err(HistoryChanged.into());
            }
            return sync_dir(&self.root);
        }
        let (count, used) = self.usage()?;
        if count >= MAX_RECORDS || used.checked_add(size).is_none_or(|n| n > self.limit) {
            return Err(HistoryFull.into());
        }
        let stage = tempfile::Builder::new()
            .prefix(STAGE_PREFIX)
            .rand_bytes(16)
            .tempdir_in(&self.root)?;
        let mut data = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(stage.path().join("content"))?;
        let digest = copy_hash(&file, &mut data, size)?;
        data.sync_all()?;
        if file_snapshot_version(path, &file)? != expected_version
            || file_snapshot_version(path, &open_source(sb, path)?)? != expected_version
        {
            return Err(HistoryChanged.into());
        }
        let v = Version {
            schema: 1,
            id,
            relative_path: path.into(),
            source_version: expected_version.into(),
            sha256: digest,
            size_bytes: size,
            saved_at: chrono::Utc::now().timestamp(),
            reason: reason.into(),
        };
        let raw = serde_json::to_vec(&v)?;
        if raw.len() as u64 > MAX_META {
            bail!("history metadata exceeds limit");
        }
        let mut manifest = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(stage.path().join("version.json"))?;
        manifest.write_all(&raw)?;
        manifest.sync_all()?;
        drop(data);
        drop(manifest);
        sync_dir(stage.path())?;
        fs::rename(stage.path(), &target)?;
        sync_dir(&self.root)?;
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn private_capture_is_atomic_bounded_and_idempotent_across_restart() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("archive");
        let private = dir.path().join("state");
        fs::create_dir(&archive).unwrap();
        fs::create_dir(&private).unwrap();
        let sb = SharedSandbox::new(&archive).unwrap();
        let path = "a.txt";
        fs::write(archive.join(path), b"old data").unwrap();
        let version = file_snapshot_version(path, &sb.open_read(path).unwrap()).unwrap();
        let root = private.join("history");
        let history = HistoryStore::open(root.clone(), sb.root(), 8).unwrap();
        history.capture(&sb, path, &version, "delete").unwrap();
        let id = id_for(path, &version, "delete").unwrap();
        assert_eq!(
            fs::read(root.join(&id).join("content")).unwrap(),
            b"old data"
        );
        assert_eq!(history.usage().unwrap(), (1, 8));
        assert_eq!(sb.walk_file_metadata(100).unwrap().len(), 1);
        drop(history);
        let stage = root.join(format!("{STAGE_PREFIX}abcdefghijklmnop"));
        fs::create_dir(&stage).unwrap();
        fs::write(stage.join("content"), b"partial").unwrap();
        let history = HistoryStore::open(root.clone(), sb.root(), 8).unwrap();
        assert!(!stage.exists());
        history.capture(&sb, path, &version, "delete").unwrap();
        assert_eq!(history.usage().unwrap(), (1, 8));
        fs::write(archive.join("b.txt"), b"x").unwrap();
        let other = file_snapshot_version("b.txt", &sb.open_read("b.txt").unwrap()).unwrap();
        assert!(history
            .capture(&sb, "b.txt", &other, "delete")
            .unwrap_err()
            .is::<HistoryFull>());
        assert_eq!(fs::read(archive.join("b.txt")).unwrap(), b"x");
        assert!(HistoryStore::open(archive.join("forbidden"), sb.root(), 8).is_err());
        fs::write(root.join(&id).join("content"), b"tampered").unwrap();
        assert!(history.capture(&sb, path, &version, "delete").is_err());
        assert_eq!(fs::read(archive.join(path)).unwrap(), b"old data");
    }
}
