//! Private Android P2P partial file state, independent of HTTP archive cache.
//! Call blocking filesystem operations from the blocking pool. A scope includes
//! the authenticated source node, credential and path; no token is serialized.
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

// Soft idle limits. An active transfer is never evicted, even if it temporarily
// exceeds these limits. This preserves the existing 10 GiB download size limit.
const RESUME_TTL: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const RESUME_MAX_BYTES: u64 = 10 * 1024 * 1024 * 1024;
const RESUME_MAX_ENTRIES: usize = 1024;
// Never unlink this one stable inode. The gate serializes opening/reclaiming
// each per-scope lock, not the download itself. All users of this private cache
// must follow the gate-before-key protocol.
const MAINTENANCE_GATE: &str = "resume-maintenance.lock";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResumeManifest {
    schema: u8,
    pub version: String,
    pub size: u64,
}

impl ResumeManifest {
    pub fn new(version: String, size: u64) -> Result<Self> {
        if !crate::integrity::is_valid_sha256(&version) {
            bail!("invalid snapshot version");
        }
        Ok(Self {
            schema: 1,
            version,
            size,
        })
    }
    fn valid(&self) -> bool {
        self.schema == 1 && crate::integrity::is_valid_sha256(&self.version)
    }
}

pub(crate) struct ResumeCache {
    part: PathBuf,
    manifest: PathBuf,
    // Option lets us close the handle under the gate before unlinking it.
    lock: Option<File>,
    lock_path: PathBuf,
    root: PathBuf,
}

fn scope_key(node: &str, token: &str, path: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(b"p2p-doc-sync/private-p2p-cache/v1");
    for value in [node, token, path] {
        hash.update((value.len() as u64).to_le_bytes());
        hash.update(value.as_bytes());
    }
    crate::integrity::sha256_hex(&hash.finalize().into())
}

fn safe_metadata(path: &Path) -> Result<Option<Metadata>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if !meta.is_file() || meta.file_type().is_symlink() {
        bail!("invalid private resume file");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 {
            bail!("invalid private resume file");
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            bail!("invalid private resume file");
        }
    }
    Ok(Some(meta))
}

fn regular_file(path: &Path) -> Result<bool> {
    Ok(safe_metadata(path)?.is_some())
}

fn private_open(path: &Path, create: bool, write: bool, exclusive: bool) -> Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true)
        .write(write)
        .create(create && !exclusive)
        .create_new(exclusive);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(
            (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32,
        );
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.custom_flags(0x00200000);
    }
    let f = opts.open(path)?;
    if !regular_file(path)? || !f.metadata()?.is_file() {
        bail!("invalid private resume file");
    }
    Ok(f)
}


fn gate(root: &Path, wait: bool) -> Result<File> {
    let lock = private_open(&root.join(MAINTENANCE_GATE), true, true, false)?;
    // Only a short lock-open/reclaim operation can hold this global gate.
    // Bounded waits apply to download acquisition; housekeeping never waits.
    let attempts = if wait { 200 } else { 1 };
    for attempt in 0..attempts {
        if lock.try_lock().is_ok() {
            return Ok(lock);
        }
        if attempt + 1 < attempts {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    bail!("resume cache maintenance temporarily busy")
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CacheEntry {
    key: String,
    bytes: u64,
    modified: SystemTime,
    has_payload: bool,
}

fn cache_key(filename: &str) -> Option<&str> {
    let (key, extension) = filename.rsplit_once('.')?;
    if !matches!(extension, "part" | "json" | "lock")
        || !crate::integrity::is_valid_sha256(key)
    {
        return None;
    }
    Some(key)
}

fn snapshot(root: &Path, key: &str) -> Result<Option<CacheEntry>> {
    let mut payload_bytes = 0_u64;
    let mut payload_modified = None;
    for extension in ["part", "json"] {
        if let Some(metadata) = safe_metadata(&root.join(format!("{key}.{extension}")))? {
            let modified = metadata.modified()?;
            payload_bytes = payload_bytes.saturating_add(metadata.len());
            payload_modified = Some(payload_modified.map_or(modified, |previous: SystemTime| {
                previous.max(modified)
            }));
        }
    }
    // An invalid lock must never be opened, replaced, or used to remove data.
    let lock = safe_metadata(&root.join(format!("{key}.lock")))?;
    let modified = match (payload_modified, lock) {
        (Some(modified), _) => modified,
        (None, Some(metadata)) => metadata.modified()?,
        (None, None) => return Ok(None),
    };
    Ok(Some(CacheEntry {
        key: key.to_owned(),
        bytes: payload_bytes,
        modified,
        has_payload: payload_modified.is_some(),
    }))
}

fn expired(now: SystemTime, modified: SystemTime, ttl: Duration) -> bool {
    now.duration_since(modified).is_ok_and(|age| age >= ttl)
}

/// Delete only this cache's recognized state, after opening the same lock as
/// a downloader. Revalidate the snapshot after acquiring the lock: a download
/// may have completed or appended between the directory scan and this point.
/// The gate remains held until the key lock is closed and unlinked, so another
/// cooperating process cannot open the old inode while we reclaim it.
fn evict(root: &Path, entry: &CacheEntry, now: SystemTime, ttl: Duration, pressure: bool) -> Result<bool> {
    let _gate = gate(root, false)?;
    let lock_path = root.join(format!("{}.lock", entry.key));
    let lock = private_open(&lock_path, true, true, false)?;
    if lock.try_lock().is_err() {
        return Ok(false);
    }
    let current = match snapshot(root, &entry.key)? {
        Some(current) => current,
        None => return Ok(false),
    };
    if current.has_payload {
        if current != *entry || (!expired(now, current.modified, ttl) && !pressure) {
            return Ok(false);
        }
        for extension in ["part", "json"] {
            let path = root.join(format!("{}.{extension}", entry.key));
            if safe_metadata(&path)?.is_some() {
                fs::remove_file(path)?;
            }
        }
    }
    drop(lock);
    if safe_metadata(&lock_path)?.is_some() {
        fs::remove_file(lock_path)?;
    }
    Ok(true)
}

fn prune_with_limits(root: &Path, now: SystemTime, ttl: Duration, max_bytes: u64, max_entries: usize) -> Result<()> {
    let mut keys = BTreeSet::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if let Some(key) = entry.file_name().to_str().and_then(cache_key) {
            keys.insert(key.to_owned());
        }
    }
    let mut entries: Vec<_> = keys.iter().filter_map(|key| {
        // Skip invalid/special files and entries that disappeared concurrently.
        snapshot(root, key).ok().flatten()
    }).collect();
    entries.sort_unstable_by(|a, b| a.modified.cmp(&b.modified).then(a.key.cmp(&b.key)));
    let mut bytes = entries.iter().fold(0_u64, |total, entry| total.saturating_add(entry.bytes));
    let mut count = entries.iter().filter(|entry| entry.has_payload).count();
    for entry in entries {
        let pressure = bytes > max_bytes || count > max_entries;
        if (!entry.has_payload || expired(now, entry.modified, ttl) || pressure)
            && evict(root, &entry, now, ttl, pressure).unwrap_or(false)
        {
            bytes = bytes.saturating_sub(entry.bytes);
            if entry.has_payload {
                count = count.saturating_sub(1);
            }
        }
    }
    Ok(())
}

/// App-start and opportunistic maintenance, best effort for individual busy
/// or invalid entries. Caller must use the dedicated app-private P2P root, not
/// an arbitrary destination/download directory. Perform on a blocking thread.
pub fn prune_resume_cache(root: &Path) -> Result<()> {
    match fs::symlink_metadata(root) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
        Ok(metadata) => check_private_root(&metadata)?,
    }
    prune_with_limits(&fs::canonicalize(root)?, SystemTime::now(), RESUME_TTL, RESUME_MAX_BYTES, RESUME_MAX_ENTRIES)
}

fn check_private_root(metadata: &Metadata) -> Result<()> {
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        bail!("invalid private resume cache directory");
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            bail!("invalid private resume cache directory");
        }
    }
    Ok(())
}

impl ResumeCache {
    #[cfg(test)]
    pub fn open(root: &Path, node: &str, token: &str, path: &str) -> Result<Self> {
        Self::open_inner(root, node, token, path, None)
    }

    pub fn open_for_download(
        root: &Path,
        node: &str,
        token: &str,
        path: &str,
        destination_parent: &Path,
    ) -> Result<Self> {
        Self::open_inner(root, node, token, path, Some(destination_parent))
    }

    fn open_inner(
        root: &Path,
        node: &str,
        token: &str,
        path: &str,
        destination_parent: Option<&Path>,
    ) -> Result<Self> {
        fs::create_dir_all(root)?;
        check_private_root(&fs::symlink_metadata(root)?)?;
        let root = fs::canonicalize(root)?;
        // Reject a destination in the cache before housekeeping can touch it,
        // not only at publication. The caller has already created its parent.
        if let Some(parent) = destination_parent {
            if fs::canonicalize(parent)?.starts_with(&root) {
                bail!("destination must be outside private resume cache");
            }
        }
        // A maintenance failure must never invalidate an otherwise usable
        // cache. The downloader still takes its key lock before accessing it.
        let _ = prune_resume_cache(&root);
        let key = scope_key(node, token, path);
        let lock_path = root.join(format!("{key}.lock"));
        let _gate = gate(&root, true)?;
        let lock = private_open(&lock_path, true, true, false)?;
        lock.try_lock()
            .map_err(|_| anyhow::anyhow!("file download already active"))?;
        Ok(Self {
            part: root.join(format!("{key}.part")),
            manifest: root.join(format!("{key}.json")),
            lock: Some(lock),
            lock_path,
            root,
        })
    }

    pub fn clear(&self) -> Result<()> {
        for path in [&self.part, &self.manifest] {
            match fs::remove_file(path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    /// Actual persisted byte length determines the offset. Bad or missing
    /// metadata is never reused. A fully written body without trailer uses
    /// offset == total size to obtain only the authoritative digest.
    pub fn load(&self) -> Result<(u64, Option<ResumeManifest>)> {
        let read = || -> Result<(u64, ResumeManifest)> {
            if !regular_file(&self.part)? || !regular_file(&self.manifest)? {
                bail!("missing or invalid resume state");
            }
            let file = private_open(&self.manifest, false, false, false)?;
            let mut data = Vec::new();
            file.take(4097).read_to_end(&mut data)?;
            if data.len() > 4096 {
                bail!("oversize resume metadata");
            }
            let m: ResumeManifest = serde_json::from_slice(&data)?;
            let offset = private_open(&self.part, false, false, false)?
                .metadata()?
                .len();
            if !m.valid() || offset > m.size {
                bail!("invalid resume state");
            }
            Ok((offset, m))
        };
        match read() {
            Ok((offset, m)) => Ok((offset, Some(m))),
            Err(_) => {
                self.clear()?;
                Ok((0, None))
            }
        }
    }

    pub fn prepare(&self, manifest: &ResumeManifest, offset: u64) -> Result<File> {
        if offset == 0 {
            self.clear()?;
            let mut stage = tempfile::NamedTempFile::new_in(
                self.manifest.parent().context("cache parent missing")?,
            )?;
            serde_json::to_writer(stage.as_file_mut(), manifest)?;
            stage.as_file_mut().flush()?;
            stage.as_file().sync_all()?;
            stage.persist(&self.manifest).map_err(|e| e.error)?;
            private_open(&self.part, true, true, true)
        } else {
            let (actual, previous) = self.load()?;
            if actual != offset || previous.as_ref() != Some(manifest) {
                bail!("partial cache changed");
            }
            let file = private_open(&self.part, false, true, false)?;
            if file.metadata()?.len() != offset {
                bail!("partial length changed");
            }
            Ok(file)
        }
    }

    pub fn publish(&self, destination: &Path) -> Result<()> {
        let destination_parent = destination.parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        if fs::canonicalize(destination_parent)?.starts_with(&self.root) {
            bail!("destination must be outside private resume cache");
        }
        // Same-filesystem rename is atomic; on failure leave the verified
        // partial for retry and never overwrite with incomplete content.
        fs::rename(&self.part, destination)?;
        let _ = fs::remove_file(&self.manifest);
        Ok(())
    }
}


impl Drop for ResumeCache {
    fn drop(&mut self) {
        // Nonblocking even if Drop runs on an async executor. On contention,
        // leave the empty lock for a later sweep; never unlink without gate.
        if let Ok(_gate) = gate(&self.root, false) {
            if matches!(safe_metadata(&self.part), Ok(None))
                && matches!(safe_metadata(&self.manifest), Ok(None))
            {
                drop(self.lock.take());
                if matches!(safe_metadata(&self.lock_path), Ok(Some(_))) {
                    let _ = fs::remove_file(&self.lock_path);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn durable_cache_scopes_by_node_token_path_and_locks() {
        let dir = tempfile::tempdir().unwrap();
        let m = ResumeManifest::new("a".repeat(64), 6).unwrap();
        let cache = ResumeCache::open(dir.path(), "node", "token", "folder/a").unwrap();
        let mut f = cache.prepare(&m, 0).unwrap();
        f.write_all(b"abc").unwrap();
        f.sync_all().unwrap();
        drop(f);
        assert!(ResumeCache::open(dir.path(), "node", "token", "folder/a").is_err());
        drop(cache);
        let cache = ResumeCache::open(dir.path(), "node", "token", "folder/a").unwrap();
        assert_eq!(cache.load().unwrap(), (3, Some(m.clone())));
        for (node, token, path) in [
            ("other", "token", "folder/a"),
            ("node", "other", "folder/a"),
            ("node", "token", "folder/b"),
        ] {
            assert_eq!(
                ResumeCache::open(dir.path(), node, token, path)
                    .unwrap()
                    .load()
                    .unwrap(),
                (0, None)
            );
        }
        let changed = ResumeManifest::new("b".repeat(64), 6).unwrap();
        assert!(cache.prepare(&changed, 3).is_err());
        assert_eq!(cache.load().unwrap().0, 3);
        cache.clear().unwrap();
        assert_eq!(cache.load().unwrap(), (0, None));
    }
    #[test]
    fn malformed_cache_is_discarded_not_published() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ResumeCache::open(dir.path(), "node", "token", "a").unwrap();
        let m = ResumeManifest::new("1".repeat(64), 3).unwrap();
        let mut f = cache.prepare(&m, 0).unwrap();
        f.write_all(b"oversized").unwrap();
        drop(f);
        assert_eq!(cache.load().unwrap(), (0, None));
        assert!(!cache.part.exists());
        let f = cache.prepare(&m, 0).unwrap();
        drop(f);
        fs::write(&cache.manifest, b"invalid").unwrap();
        assert_eq!(cache.load().unwrap(), (0, None));
    }

    fn write_partial(root: &Path, path: &str, data: &[u8]) -> String {
        let cache = ResumeCache::open(root, "node", "token", path).unwrap();
        let manifest = ResumeManifest::new("b".repeat(64), 100).unwrap();
        let mut output = cache.prepare(&manifest, 0).unwrap();
        output.write_all(data).unwrap();
        output.sync_all().unwrap();
        drop(output);
        drop(cache);
        scope_key("node", "token", path)
    }

    fn set_mtime(file: &Path, time: SystemTime) {
        use std::fs::FileTimes;
        File::options().write(true).open(file).unwrap()
            .set_times(FileTimes::new().set_modified(time)).unwrap();
    }

    fn mark_old(root: &Path, key: &str, time: SystemTime) {
        for extension in ["part", "json"] {
            set_mtime(&root.join(format!("{key}.{extension}")), time);
        }
    }

    #[test]
    fn housekeeping_skips_busy_scope_reclaims_stale_idle_and_completed_lock() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let idle = write_partial(root, "idle", b"old");
        let active = write_partial(root, "active", b"kept");
        let handle = ResumeCache::open(root, "node", "token", "active").unwrap();
        let now = SystemTime::now();
        let old = now - Duration::from_secs(8 * 24 * 60 * 60);
        mark_old(root, &active, old);
        mark_old(root, &idle, old);
        let empty = scope_key("node", "token", "lock-only");
        File::create(root.join(format!("{empty}.lock"))).unwrap();
        let untouched = root.join("document.txt");
        fs::write(&untouched, b"do not delete").unwrap();
        prune_with_limits(root, now, RESUME_TTL, RESUME_MAX_BYTES, RESUME_MAX_ENTRIES).unwrap();
        assert!(!root.join(format!("{idle}.part")).exists());
        assert!(!root.join(format!("{idle}.json")).exists());
        assert!(!root.join(format!("{idle}.lock")).exists());
        assert!(!root.join(format!("{empty}.lock")).exists());
        assert!(handle.lock_path.exists());
        assert_eq!(handle.load().unwrap().0, 4);
        assert!(ResumeCache::open(root, "node", "token", "active").is_err());
        assert_eq!(fs::read(&untouched).unwrap(), b"do not delete");
        drop(handle);
        let fresh = ResumeCache::open(root, "node", "token", "idle").unwrap();
        assert_eq!(fresh.load().unwrap(), (0, None));
        fresh.clear().unwrap();
        let lock_path = fresh.lock_path.clone();
        drop(fresh);
        assert!(!lock_path.exists());
    }

    #[test]
    fn housekeeping_reclaims_oldest_for_byte_and_entry_pressure() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let old = write_partial(root, "old", b"1234");
        let newer = write_partial(root, "newer", b"abc");
        let now = SystemTime::now();
        mark_old(root, &old, now - Duration::from_secs(60));
        mark_old(root, &newer, now - Duration::from_secs(1));
        let newer_bytes = snapshot(root, &newer).unwrap().unwrap().bytes;
        prune_with_limits(root, now, RESUME_TTL, newer_bytes, 1).unwrap();
        assert!(snapshot(root, &old).unwrap().is_none());
        assert_eq!(fs::read(root.join(format!("{newer}.part"))).unwrap(), b"abc");
        let newer_only = snapshot(root, &newer).unwrap().unwrap();
        assert!(newer_only.has_payload);
        let third = write_partial(root, "third", b"xyz");
        mark_old(root, &third, now);
        prune_with_limits(root, now, RESUME_TTL, RESUME_MAX_BYTES, 1).unwrap();
        assert!(snapshot(root, &newer).unwrap().is_none());
        assert!(snapshot(root, &third).unwrap().is_some());
    }

    #[test]
    fn eviction_rechecks_stale_snapshot_and_never_unlinks_busy_gate_or_key() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let key = write_partial(root, "racy", b"abc");
        let now = SystemTime::now();
        mark_old(root, &key, now - RESUME_TTL - Duration::from_secs(1));
        let before = snapshot(root, &key).unwrap().unwrap();
        // A different operation owns the cache gate; eviction cannot proceed.
        let gate_handle = gate(root, false).unwrap();
        assert!(evict(root, &before, now, RESUME_TTL, true).is_err());
        assert!(root.join(format!("{key}.lock")).exists());
        drop(gate_handle);
        // Simulate a newer, completed append between scan and lock acquisition.
        fs::write(root.join(format!("{key}.part")), b"abcdef").unwrap();
        assert!(!evict(root, &before, now, RESUME_TTL, true).unwrap());
        assert_eq!(fs::read(root.join(format!("{key}.part"))).unwrap(), b"abcdef");
        assert!(root.join(MAINTENANCE_GATE).exists());
    }

    #[test]
    fn destination_in_cache_is_rejected_before_pruning() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let key = write_partial(root, "old", b"do not delete");
        let old = SystemTime::now() - RESUME_TTL - Duration::from_secs(10);
        mark_old(root, &key, old);
        assert!(ResumeCache::open_for_download(root, "a", "b", "c", root).is_err());
        assert_eq!(
            fs::read(root.join(format!("{key}.part"))).unwrap(),
            b"do not delete"
        );
    }

    #[cfg(unix)]
    #[test]
    fn malformed_or_symlink_cache_entries_are_never_evicted() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("p2p-resume");
        fs::create_dir(&root).unwrap();
        let outside = dir.path().join("destination");
        fs::write(&outside, b"verified").unwrap();
        let key = "a".repeat(64);
        symlink(&outside, root.join(format!("{key}.part"))).unwrap();
        fs::write(root.join(format!("{key}.json")), b"bad").unwrap();
        fs::write(root.join("unknown.part"), b"not a cache entry").unwrap();
        prune_with_limits(&root, SystemTime::now(), Duration::ZERO, 0, 0).unwrap();
        assert_eq!(fs::read(&outside).unwrap(), b"verified");
        assert!(root.join(format!("{key}.part")).is_symlink());
        assert!(root.join("unknown.part").exists());
        let alias = dir.path().join("cache-alias");
        symlink(&root, &alias).unwrap();
        assert!(prune_resume_cache(&alias).is_err());
        assert!(ResumeCache::open(&alias, "node", "token", "a").is_err());
    }
}
