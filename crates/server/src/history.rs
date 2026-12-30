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
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};
const MAX_RECORDS: usize = 10_000;
const MAX_META: u64 = 16 * 1024;
const STAGE_PREFIX: &str = ".history-stage-";
const PURGE_PREFIX: &str = ".history-purge-";
const PURGE_PREVIEW_TTL: Duration = Duration::from_secs(120);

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Debug, Serialize)]
pub struct HistoryPage {
    pub versions: Vec<Version>,
    pub next_after: Option<String>,
    pub history_used_bytes: u64,
    pub history_limit_bytes: u64,
    pub total_records: usize,
}

#[derive(Serialize)]
pub struct PurgePreview {
    pub version: Version,
    pub confirmation: String,
}
#[derive(Debug, Serialize)]
pub struct PurgeStatus {
    pub history_used_bytes: u64,
    pub history_limit_bytes: u64,
    pub total_records: usize,
}

#[derive(Debug)]
pub struct HistoryCursorMissing;
impl std::fmt::Display for HistoryCursorMissing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("history cursor no longer exists")
    }
}
impl std::error::Error for HistoryCursorMissing {}

struct IndexedVersion {
    version: Version,
    // A server restart, a replacement preview, expiry, or re-capture of the
    // same ID invalidates old previews.
    confirmation: Option<(String, Instant)>,
}

#[derive(Default)]
struct HistoryIndex {
    entries: BTreeMap<String, IndexedVersion>,
    // Reverse time, ascending ID, exactly the prior pagination ordering.
    order: BTreeSet<(Reverse<i64>, String)>,
    used: u64,
    unavailable: bool,
}
impl HistoryIndex {
    fn ensure_available(&self) -> Result<()> {
        if self.unavailable {
            bail!("history store requires restart after uncertain disk operation");
        }
        Ok(())
    }
    fn insert(&mut self, v: Version) -> Result<()> {
        if self.entries.len() >= MAX_RECORDS || self.entries.contains_key(&v.id) {
            bail!("invalid history index insertion");
        }
        let used = self.used.checked_add(v.size_bytes)
            .ok_or_else(|| anyhow!("history size overflow"))?;
        self.order.insert((Reverse(v.saved_at), v.id.clone()));
        self.entries.insert(v.id.clone(), IndexedVersion {
            version: v,
            confirmation: None,
        });
        self.used = used;
        Ok(())
    }
    fn remove(&mut self, id: &str) -> Result<()> {
        let entry = self.entries.remove(id).context("history index entry missing")?;
        if !self.order.remove(&(Reverse(entry.version.saved_at), id.to_owned())) {
            bail!("history ordering index entry missing");
        }
        self.used = self.used.checked_sub(entry.version.size_bytes)
            .context("history size accounting mismatch")?;
        Ok(())
    }
}

pub struct HistoryStore {
    root: PathBuf,
    limit: u64,
    gate: Mutex<HistoryIndex>,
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
fn validate_reclaim(path: &Path) -> Result<()> {
    directory(path)?;
    for file in fs::read_dir(path)? {
        let file = file?;
        if !matches!(file.file_name().to_str(), Some("content" | "version.json")) {
            bail!("unknown history staging or purge content");
        }
        regular(&file.path())?;
    }
    Ok(())
}
fn reclaim_known(path: &Path) -> Result<()> {
    validate_reclaim(path)?;
    // Never recursively delete arbitrary contents, even if an unexpected file
    // were to appear after validation. An interrupted prior purge may have
    // already removed either of these files.
    for name in ["content", "version.json"] {
        let file = path.join(name);
        match fs::symlink_metadata(&file) {
            Ok(_) => {
                regular(&file)?;
                fs::remove_file(&file)?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    sync_dir(path)?;
    fs::remove_dir(path)?;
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
            let builder = fs::DirBuilder::new();
            #[cfg(unix)]
            let builder = {
                use std::os::unix::fs::DirBuilderExt;
                let mut builder = builder;
                builder.mode(0o700);
                builder
            };
            builder.create(&root)?;
        }
        directory(&root)?;
        let root = fs::canonicalize(root)?;
        if root.starts_with(&archive_root) || archive_root.starts_with(&root) {
            bail!("invalid history root");
        }
        // Startup is the only complete directory/manifest scan. Startup is
        // protected by the process archive instance lock. Reclaim only known
        // interrupted unpublished stages or already-confirmed purge markers.
        let mut index = HistoryIndex::default();
        let mut reclaim = Vec::new();
        for (i, entry) in fs::read_dir(&root)?.enumerate() {
            if i >= MAX_RECORDS + 2 {
                bail!("too many history entries");
            }
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_str().context("invalid history filename")?;
            let staged = name.strip_prefix(STAGE_PREFIX);
            let purged = name.strip_prefix(PURGE_PREFIX);
            if let Some(suffix) = staged {
                if suffix.len() != 16 || !suffix.bytes().all(|c| c.is_ascii_alphanumeric()) {
                    bail!("invalid history stage");
                }
            } else if let Some(id) = purged {
                if !is_valid_sha256(id) {
                    bail!("invalid history purge marker");
                }
            } else {
                index.insert(record(&root, name)?)?;
                continue;
            }
            validate_reclaim(&entry.path())?;
            reclaim.push(entry.path());
        }
        sync_dir(&root)?;
        for path in reclaim {
            reclaim_known(&path)?;
        }
        sync_dir(&root)?;
        Ok(Self {
            root,
            limit,
            gate: Mutex::new(index),
        })
    }
    #[cfg(test)]
    fn usage(&self) -> Result<(usize, u64)> {
        let index = self.gate.lock().map_err(|_| anyhow!("history store unavailable"))?;
        index.ensure_available()?;
        Ok((index.entries.len(), index.used))
    }

    fn validated_record(&self, index: &HistoryIndex, id: &str) -> Result<Option<Version>> {
        index.ensure_available()?;
        let Some(entry) = index.entries.get(id) else {
            // Unexpected out-of-band disk publication must not be silently
            // counted as an absent indexed row.
            match fs::symlink_metadata(self.root.join(id)) {
                Ok(_) => bail!("unindexed history record"),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(e) => return Err(e.into()),
            }
        };
        let actual = record(&self.root, id)?;
        if actual != entry.version {
            bail!("history metadata changed outside the store");
        }
        Ok(Some(actual))
    }

    pub fn get(&self, id: &str) -> Result<Option<Version>> {
        if !is_valid_sha256(id) {
            return Ok(None);
        }
        let index = self.gate.lock().map_err(|_| anyhow!("history store unavailable"))?;
        self.validated_record(&index, id)
    }

    /// Preview is tied to the exact indexed incarnation, not just the ID. A
    /// repeat capture or process restart cannot reuse an old confirmation.
    pub fn purge_preview(&self, id: &str) -> Result<Option<PurgePreview>> {
        if !is_valid_sha256(id) {
            return Ok(None);
        }
        let mut index = self.gate.lock().map_err(|_| anyhow!("history store unavailable"))?;
        let Some(version) = self.validated_record(&index, id)? else {
            return Ok(None);
        };
        let confirmation = sha256_hex(&rand::random::<[u8; 32]>());
        index.entries.get_mut(id).context("history index entry missing")?
            .confirmation = Some((confirmation.clone(), Instant::now() + PURGE_PREVIEW_TTL));
        Ok(Some(PurgePreview { version, confirmation }))
    }

    /// Explicit administrator-only callers must hold the corresponding archive
    /// path lease. Never touch the current archive file. Rename is the logical
    /// deletion commit; a durable tombstone lets restart resume reclamation.
    pub fn purge(&self, id: &str, confirmation: &str) -> Result<PurgeStatus> {
        if !is_valid_sha256(id) || !is_valid_sha256(confirmation) {
            bail!("invalid history purge request");
        }
        let mut index = self.gate.lock().map_err(|_| anyhow!("history store unavailable"))?;
        index.ensure_available()?;
        let entry = index.entries.get(id).ok_or(HistoryChanged)?;
        if !entry.confirmation.as_ref().is_some_and(|(token, expires)| {
            token.as_str() == confirmation && Instant::now() < *expires
        }) {
            return Err(HistoryChanged.into());
        }
        self.validated_record(&index, id)?.context("history record missing")?;
        let source = self.root.join(id);
        let marker = self.root.join(format!("{PURGE_PREFIX}{id}"));
        match fs::symlink_metadata(&marker) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
            Ok(_) => bail!("history purge marker already exists"),
        }
        fs::rename(&source, &marker)?;
        // Fail closed if the durable commit or physical reclamation fails.
        // Startup can safely reclaim the marker because rename was deliberate.
        let result = (|| -> Result<()> {
            sync_dir(&self.root)?;
            reclaim_known(&marker)?;
            sync_dir(&self.root)?;
            index.remove(id)?;
            Ok(())
        })();
        if let Err(error) = result {
            index.unavailable = true;
            return Err(error);
        }
        Ok(PurgeStatus {
            history_used_bytes: index.used,
            history_limit_bytes: self.limit,
            total_records: index.entries.len(),
        })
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
        let index = self.gate.lock().map_err(|_| anyhow!("history store unavailable"))?;
        index.ensure_available()?;
        let cursor = after.map(|id| {
            index.entries.get(id)
                .map(|entry| (Reverse(entry.version.saved_at), id.to_owned()))
                .ok_or(HistoryCursorMissing)
        }).transpose()?;
        // Use the ordered in-memory index rather than reparsing every
        // version.json and sorting once per row. Clone at most limit+1.
        use std::ops::Bound::{Excluded, Unbounded};
        let bounds = match cursor {
            Some(key) => (Excluded(key), Unbounded),
            None => (Unbounded, Unbounded),
        };
        let mut page = Vec::with_capacity(limit + 1);
        for (_, id) in index.order.range(bounds) {
            let v = &index.entries.get(id).context("history index entry missing")?.version;
            if path.is_some_and(|p| v.relative_path != p) {
                continue;
            }
            page.push(v.clone());
            if page.len() > limit {
                break;
            }
        }
        let more = page.len() > limit;
        page.truncate(limit);
        let next_after = if more { page.last().map(|v| v.id.clone()) } else { None };
        Ok(HistoryPage {
            versions: page,
            next_after,
            history_used_bytes: index.used,
            history_limit_bytes: self.limit,
            total_records: index.entries.len(),
        })
    }

    /// Copy only verified immutable saved bytes into the archive's private
    /// stage; the caller publishes after rechecking the target precondition.
    pub fn copy_version(&self, id: &str, output: &mut File) -> Result<Version> {
        if !is_valid_sha256(id) {
            bail!("invalid history ID");
        }
        // The caller holds the archive path lease for this version, which
        // prevents the purge handler acquiring it until restore finishes.
        // Open under the index lock, then release it before streaming so
        // unrelated history listings do not wait on a large restore read.
        let (v, input) = {
            let index = self.gate.lock().map_err(|_| anyhow!("history store unavailable"))?;
            let v = self.validated_record(&index, id)?
                .ok_or_else(|| anyhow!("history record missing"))?;
            let input = File::open(self.root.join(id).join("content"))?;
            (v, input)
        };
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
        let mut index = self.gate.lock().map_err(|_| anyhow!("history store unavailable"))?;
        index.ensure_available()?;
        let file = open_source(sb, path)?;
        if file_snapshot_version(path, &file)? != expected_version {
            return Err(HistoryChanged.into());
        }
        let size = file.metadata()?.len();
        let id = id_for(path, expected_version, reason)?;
        let target = self.root.join(&id);
        if let Some(prior) = self.validated_record(&index, &id)? {
            // A crash may occur after preservation but before mutation. Reuse
            // only a fully verified existing record; never overwrite it.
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
        if index.entries.len() >= MAX_RECORDS
            || index.used.checked_add(size).is_none_or(|n| n > self.limit)
        {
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
        // The old stage pathname no longer exists. Do not let TempDir::drop
        // attempt cleanup; ownership now belongs to the committed record.
        let _ = stage.keep();
        if let Err(error) = sync_dir(&self.root).and_then(|()| index.insert(v)) {
            index.unavailable = true;
            return Err(error);
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn explicit_purge_frees_full_history_and_invalidates_old_preview() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("archive");
        let private = dir.path().join("state");
        fs::create_dir(&archive).unwrap();
        fs::create_dir(&private).unwrap();
        let sb = SharedSandbox::new(&archive).unwrap();
        fs::write(archive.join("a"), b"1234").unwrap();
        fs::write(archive.join("b"), b"5678").unwrap();
        let av = file_snapshot_version("a", &sb.open_read("a").unwrap()).unwrap();
        let bv = file_snapshot_version("b", &sb.open_read("b").unwrap()).unwrap();
        let root = private.join("history");
        let history = HistoryStore::open(root.clone(), sb.root(), 4).unwrap();
        history.capture(&sb, "a", &av, "replace").unwrap();
        let id = id_for("a", &av, "replace").unwrap();
        assert!(history.capture(&sb, "b", &bv, "cleanup").unwrap_err().is::<HistoryFull>());
        let expired = history.purge_preview(&id).unwrap().unwrap();
        {
            let mut index = history.gate.lock().unwrap();
            index.entries.get_mut(&id).unwrap().confirmation.as_mut().unwrap().1 =
                Instant::now();
        }
        assert!(history.purge(&id, &expired.confirmation).unwrap_err().is::<HistoryChanged>());
        let superseded = history.purge_preview(&id).unwrap().unwrap();
        let preview = history.purge_preview(&id).unwrap().unwrap();
        assert!(history.purge(&id, &superseded.confirmation).unwrap_err().is::<HistoryChanged>());
        assert!(history.purge(&id, &"0".repeat(64)).unwrap_err().is::<HistoryChanged>());
        assert_eq!(history.usage().unwrap(), (1, 4));
        let freed = history.purge(&id, &preview.confirmation).unwrap();
        assert_eq!((freed.total_records, freed.history_used_bytes), (0, 0));
        assert_eq!(fs::read(archive.join("a")).unwrap(), b"1234");
        assert_eq!(fs::read(archive.join("b")).unwrap(), b"5678");
        assert!(!root.join(&id).exists());
        assert!(history.get(&id).unwrap().is_none());
        assert!(history.list(Some(&id), 1, None).unwrap_err().is::<HistoryCursorMissing>());
        // Re-capturing even the exact same ID/bytes invalidates the first
        // confirmation, and capacity can again be freed explicitly.
        history.capture(&sb, "a", &av, "replace").unwrap();
        assert!(history.purge(&id, &preview.confirmation).unwrap_err().is::<HistoryChanged>());
        let fresh = history.purge_preview(&id).unwrap().unwrap();
        drop(history);
        let history = HistoryStore::open(root.clone(), sb.root(), 4).unwrap();
        assert!(history.purge(&id, &fresh.confirmation).unwrap_err().is::<HistoryChanged>());
        let fresh = history.purge_preview(&id).unwrap().unwrap();
        history.purge(&id, &fresh.confirmation).unwrap();
        history.capture(&sb, "b", &bv, "cleanup").unwrap();
        assert_eq!(history.usage().unwrap(), (1, 4));
        let new_id = id_for("b", &bv, "cleanup").unwrap();
        drop(history);
        // Simulate crash after durable rename and midway through unlink.
        let marker = root.join(format!("{PURGE_PREFIX}{new_id}"));
        fs::rename(root.join(&new_id), &marker).unwrap();
        fs::remove_file(marker.join("content")).unwrap();
        let history = HistoryStore::open(root.clone(), sb.root(), 4).unwrap();
        assert_eq!(history.usage().unwrap(), (0, 0));
        assert!(!marker.exists());
        assert_eq!(fs::read(archive.join("b")).unwrap(), b"5678");
        drop(history);
        // Unknown files inside a purported purge marker are never removed.
        fs::create_dir(&marker).unwrap();
        fs::write(marker.join("unknown"), b"do not delete").unwrap();
        assert!(HistoryStore::open(root, sb.root(), 4).is_err());
        assert_eq!(fs::read(marker.join("unknown")).unwrap(), b"do not delete");
    }

    #[test]
    fn index_pages_filter_and_account_across_restart() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("archive");
        let private = dir.path().join("state");
        fs::create_dir(&archive).unwrap();
        fs::create_dir(&private).unwrap();
        let sb = SharedSandbox::new(&archive).unwrap();
        let root = private.join("history");
        let history = HistoryStore::open(root.clone(), sb.root(), 16).unwrap();
        for (name, bytes) in [("x", b"123".as_slice()), ("y", b"4567".as_slice()), ("z", b"8".as_slice())] {
            fs::write(archive.join(name), bytes).unwrap();
            let v = file_snapshot_version(name, &sb.open_read(name).unwrap()).unwrap();
            history.capture(&sb, name, &v, "replace").unwrap();
        }
        let all = history.list(None, 50, None).unwrap();
        assert_eq!((all.total_records, all.history_used_bytes), (3, 8));
        let order = all.versions.iter().map(|v| v.id.clone()).collect::<Vec<_>>();
        let mut paged = Vec::new();
        let mut after = None;
        loop {
            let page = history.list(after.as_deref(), 1, None).unwrap();
            paged.extend(page.versions.into_iter().map(|v| v.id));
            after = page.next_after;
            if after.is_none() { break; }
        }
        assert_eq!(paged, order);
        let filtered = history.list(None, 1, Some("y")).unwrap();
        assert_eq!(filtered.versions.len(), 1);
        assert_eq!(filtered.versions[0].relative_path, "y");
        assert!(filtered.next_after.is_none());
        assert_eq!((filtered.total_records, filtered.history_used_bytes), (3, 8));
        drop(history);
        let history = HistoryStore::open(root, sb.root(), 16).unwrap();
        let restarted = history.list(None, 50, None).unwrap();
        assert_eq!((restarted.total_records, restarted.history_used_bytes), (3, 8));
        assert_eq!(restarted.versions.into_iter().map(|v| v.id).collect::<Vec<_>>(), order);
    }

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

