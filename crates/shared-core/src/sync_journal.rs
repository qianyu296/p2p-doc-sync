//! Durable, bounded desktop synchronization journal. The journal is scoped to
//! one canonical source folder and archive URL; credentials are never stored.
use crate::integrity::{is_valid_sha256, sha256_hex};
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File, Metadata, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_ENTRIES: usize = 10_000;
const MAX_JOURNAL_BYTES: u64 = 32 * 1024 * 1024;
const DEBOUNCE_MS: u64 = 800;
const MAX_RETRY_MS: u64 = 120_000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct JournalScope {
    pub root: String,
    pub archive_url: String,
}
impl JournalScope {
    pub fn new(root: String, archive_url: String) -> Result<Self> {
        if root.is_empty()
            || root.len() > 4096
            || archive_url.is_empty()
            || archive_url.len() > 2048
        {
            bail!("invalid synchronization scope");
        }
        Ok(Self { root, archive_url })
    }

    fn file_name(&self) -> Result<String> {
        let serialized = serde_json::to_vec(self)?;
        Ok(format!(
            "{}.json",
            sha256_hex(&Sha256::digest(serialized).into())
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileStamp {
    pub size: u64,
    pub modified_ns: u64,
}
impl FileStamp {
    pub fn from_metadata(meta: &Metadata) -> Result<Self> {
        if !meta.is_file() {
            bail!("not a regular file");
        }
        let modified = meta
            .modified()?
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos().min(u64::MAX as u128) as u64)
            .unwrap_or(0);
        Ok(Self {
            size: meta.len(),
            modified_ns: modified,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
enum TaskState {
    Pending {
        failures: u32,
        due_ms: u64,
    },
    Complete {
        sha256: String,
    },
    Conflict,
    Deferred {
        sha256: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        copy_path: Option<String>,
    },
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Entry {
    stamp: FileStamp,
    status: TaskState,
    // Optional for existing version-1 journals; derive from old Complete
    // entries during transition. This is the last known remote content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_confirmed_sha256: Option<String>,
}
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct JournalData {
    version: u8,
    scope: JournalScope,
    entries: BTreeMap<String, Entry>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct QueueSummary {
    pub pending: usize,
    pub retrying: usize,
    pub completed: usize,
    pub conflicts: usize,
    pub deferred: usize,
}
#[derive(Debug, Clone, Serialize)]
pub struct ConflictInfo {
    pub relative_path: String,
    pub action_id: String,
    pub copy_path: Option<String>,
}
#[derive(Debug, Clone)]
pub struct PendingTask {
    pub relative_path: String,
    pub stamp: FileStamp,
    pub failures: u32,
}

pub struct SyncJournal {
    file: PathBuf,
    data: JournalData,
    healthy: bool,
    _lock: File,
}

pub fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(u64::MAX as u128) as u64)
        .unwrap_or(0)
}

fn valid_relative(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 4096
        && path.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && !part
                    .chars()
                    .any(|c| c.is_control() || c == '\\' || c == ':')
        })
}
/// Deterministic new server name for this conflict revision. No random retries
/// that create duplicates, and never target the original path.
pub fn conflict_copy_destination(path: &str, action_id: &str) -> Option<String> {
    if !valid_relative(path) || !is_valid_sha256(action_id) {
        return None;
    }
    let (parent, name) = path
        .rsplit_once('/')
        .map(|(a, b)| (format!("{a}/"), b))
        .unwrap_or((String::new(), path));
    let (stem, extension) = name
        .rsplit_once('.')
        .filter(|(a, b)| !a.is_empty() && !b.is_empty() && b.len() <= 32)
        .map(|(a, b)| (a, format!(".{b}")))
        .unwrap_or((name, String::new()));
    let mut prefix = String::new();
    for c in stem.chars() {
        if prefix.len() + c.len_utf8() > 120 {
            break;
        }
        prefix.push(c);
    }
    // Trim characters that are disallowed at the end of portable basenames.
    let prefix = prefix.trim_end_matches([' ', '.']);
    let prefix = if prefix.is_empty() { "file" } else { prefix };
    let copy = format!(
        "{parent}{prefix} (冲突副本-{}){extension}",
        &action_id[..16]
    );
    (copy != path && valid_relative(&copy)).then_some(copy)
}

fn pending(stamp: FileStamp, now: u64) -> Entry {
    Entry {
        stamp,
        status: TaskState::Pending {
            failures: 0,
            due_ms: now.saturating_add(DEBOUNCE_MS),
        },
        last_confirmed_sha256: None,
    }
}
fn entry_baseline(entry: &Entry) -> Option<&str> {
    match &entry.status {
        TaskState::Complete { sha256 } => Some(sha256),
        _ => entry.last_confirmed_sha256.as_deref(),
    }
}
fn pending_from(stamp: FileStamp, now: u64, previous: Option<&Entry>) -> Entry {
    let mut entry = pending(stamp, now);
    entry.last_confirmed_sha256 = previous.and_then(entry_baseline).map(str::to_owned);
    entry
}
fn validate(data: &JournalData, scope: &JournalScope) -> Result<()> {
    if data.version != 1 || &data.scope != scope || data.entries.len() > MAX_ENTRIES {
        bail!("invalid or mismatched synchronization journal");
    }
    for (path, entry) in &data.entries {
        if !valid_relative(path) {
            bail!("invalid journal path");
        }
        if entry
            .last_confirmed_sha256
            .as_ref()
            .is_some_and(|digest| !is_valid_sha256(digest))
        {
            bail!("invalid remote baseline digest");
        }
        if let TaskState::Deferred {
            copy_path: Some(copy),
            ..
        } = &entry.status
        {
            if !valid_relative(copy) || copy == path {
                bail!("invalid deferred copy path");
            }
        }
        if let TaskState::Complete { sha256 } | TaskState::Deferred { sha256, .. } = &entry.status {
            if !is_valid_sha256(sha256) {
                bail!("invalid confirmed digest");
            }
        }
    }
    Ok(())
}

impl SyncJournal {
    pub fn open(directory: &Path, scope: JournalScope, now_ms: u64) -> Result<Self> {
        fs::create_dir_all(directory)?;
        let file = directory.join(scope.file_name()?);
        // OS-level advisory lock (released automatically on process crash).
        // Separate from the atomically replaced JSON file itself.
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(file.with_extension("lock"))?;
        lock.try_lock()
            .map_err(|_| anyhow!("synchronization scope is already active in another process"))?;
        let mut data = match File::open(&file) {
            Ok(existing) => {
                if existing.metadata()?.len() > MAX_JOURNAL_BYTES {
                    bail!("oversized synchronization journal");
                }
                let mut bytes = Vec::new();
                existing
                    .take(MAX_JOURNAL_BYTES + 1)
                    .read_to_end(&mut bytes)?;
                if bytes.len() as u64 > MAX_JOURNAL_BYTES {
                    bail!("oversized synchronization journal");
                }
                serde_json::from_slice::<JournalData>(&bytes)
                    .context("corrupted synchronization journal")?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => JournalData {
                version: 1,
                scope: scope.clone(),
                entries: BTreeMap::new(),
            },
            Err(e) => return Err(e.into()),
        };
        validate(&data, &scope)?;
        // A clock adjustment or a long offline interval must never prevent
        // recovery for an unbounded duration.
        for entry in data.entries.values_mut() {
            if let TaskState::Pending { due_ms, .. } = &mut entry.status {
                *due_ms = (*due_ms).min(now_ms.saturating_add(MAX_RETRY_MS));
            }
        }
        persist(&file, &data)?;
        Ok(Self {
            file,
            data,
            healthy: true,
            _lock: lock,
        })
    }

    pub fn confirmed_digest(&self, path: &str, stamp: FileStamp) -> Option<&str> {
        let entry = self.data.entries.get(path)?;
        if entry.stamp != stamp {
            return None;
        }
        match &entry.status {
            TaskState::Complete { sha256 } => Some(sha256),
            _ => None,
        }
    }

    /// Local baseline for checking a deferred revision, never a remote confirmation.
    pub fn deferred_digest(&self, path: &str, stamp: FileStamp) -> Option<&str> {
        let entry = self.data.entries.get(path)?;
        if entry.stamp != stamp {
            return None;
        }
        match &entry.status {
            TaskState::Deferred { sha256, .. } => Some(sha256),
            _ => None,
        }
    }

    pub fn last_confirmed_digest(&self, path: &str) -> Option<&str> {
        self.data.entries.get(path).and_then(entry_baseline)
    }

    pub fn clamp_deadlines(&mut self, now: u64) -> Result<()> {
        let bound = now.saturating_add(MAX_RETRY_MS);
        if !self
            .data
            .entries
            .values()
            .any(|e| matches!(e.status,TaskState::Pending{due_ms,..} if due_ms>bound))
        {
            return Ok(());
        }
        let mut next = self.data.clone();
        for e in next.entries.values_mut() {
            if let TaskState::Pending { due_ms, .. } = &mut e.status {
                *due_ms = (*due_ms).min(bound);
            }
        }
        self.commit(next)
    }

    pub fn is_healthy(&self) -> bool {
        self.healthy
    }
    pub fn scope(&self) -> &JournalScope {
        &self.data.scope
    }

    fn commit(&mut self, next: JournalData) -> Result<()> {
        if !self.healthy {
            bail!("synchronization journal unavailable");
        }
        validate(&next, &self.data.scope)?;
        if next == self.data {
            return Ok(());
        }
        if let Err(error) = persist(&self.file, &next) {
            self.healthy = false;
            return Err(error);
        }
        self.data = next;
        Ok(())
    }

    /// Reconcile a complete bounded directory snapshot. Files no longer in the
    /// source directory are removed from the local queue only; no remote delete.
    pub fn reconcile(
        &mut self,
        files: Vec<(String, FileStamp)>,
        force: bool,
        now: u64,
    ) -> Result<()> {
        if files.len() > MAX_ENTRIES {
            bail!("synchronization entry limit reached");
        }
        let mut next = self.data.clone();
        next.entries.clear();
        for (path, stamp) in files {
            if !valid_relative(&path) || next.entries.contains_key(&path) {
                bail!("invalid directory snapshot");
            }
            let current = self.data.entries.get(&path);
            let entry = if !force && current.is_some_and(|e| e.stamp == stamp) {
                current.unwrap().clone()
            } else {
                pending_from(stamp, now, current)
            };
            next.entries.insert(path, entry);
        }
        self.commit(next)
    }

    /// Watch notifications are explicit edit signals even if the OS metadata
    /// has coarse timestamp precision. Keep this change durable before sending.
    pub fn observe_edits(&mut self, files: Vec<(String, FileStamp)>, now: u64) -> Result<()> {
        let mut next = self.data.clone();
        for (path, stamp) in files {
            if !valid_relative(&path) {
                bail!("invalid edited relative path");
            }
            let entry = pending_from(stamp, now, next.entries.get(&path));
            next.entries.insert(path, entry);
        }
        self.commit(next)
    }

    pub fn remove_local(&mut self, path: &str) -> Result<()> {
        let mut next = self.data.clone();
        next.entries.remove(path);
        self.commit(next)
    }

    /// Job remains pending on disk throughout hashing and upload (at least
    /// once delivery after a process crash). Commit completion only after
    /// verified upload success and a matching source stamp.
    pub fn complete(&mut self, task: &PendingTask, digest: String) -> Result<bool> {
        if !is_valid_sha256(&digest) {
            bail!("invalid completed digest");
        }
        let mut next = self.data.clone();
        let Some(e) = next.entries.get_mut(&task.relative_path) else {
            return Ok(false);
        };
        if e.stamp != task.stamp || !matches!(e.status, TaskState::Pending { .. }) {
            return Ok(false);
        }
        e.last_confirmed_sha256 = Some(digest.clone());
        e.status = TaskState::Complete { sha256: digest };
        self.commit(next)?;
        Ok(true)
    }

    /// Server committed the uploaded bytes but the local file changed again
    /// during I/O. Record the actual new remote baseline for the next task.
    pub fn observe_after_commit(
        &mut self,
        task: &PendingTask,
        new_stamp: FileStamp,
        digest: String,
        now: u64,
    ) -> Result<bool> {
        if !is_valid_sha256(&digest) {
            bail!("invalid remote baseline digest");
        }
        let mut next = self.data.clone();
        let Some(entry) = next.entries.get_mut(&task.relative_path) else {
            return Ok(false);
        };
        if entry.stamp != task.stamp || !matches!(entry.status, TaskState::Pending { .. }) {
            return Ok(false);
        }
        *entry = pending(new_stamp, now);
        entry.last_confirmed_sha256 = Some(digest);
        self.commit(next)?;
        Ok(true)
    }
    pub fn mark_conflict(&mut self, task: &PendingTask) -> Result<bool> {
        let mut next = self.data.clone();
        let Some(entry) = next.entries.get_mut(&task.relative_path) else {
            return Ok(false);
        };
        if entry.stamp != task.stamp || !matches!(entry.status, TaskState::Pending { .. }) {
            return Ok(false);
        }
        entry.status = TaskState::Conflict;
        self.commit(next)?;
        Ok(true)
    }

    pub fn retry(&mut self, task: &PendingTask, now: u64, minimum_ms: u64) -> Result<(u32, u64)> {
        let mut next = self.data.clone();
        let e = next
            .entries
            .get_mut(&task.relative_path)
            .ok_or_else(|| anyhow!("task no longer present"))?;
        if e.stamp != task.stamp {
            bail!("task changed while processing");
        }
        let TaskState::Pending { failures, due_ms } = &mut e.status else {
            bail!("task already completed");
        };
        *failures = failures.saturating_add(1);
        let delay = (5000 * (1u64 << (failures.saturating_sub(1)).min(5)))
            .max(minimum_ms)
            .min(MAX_RETRY_MS);
        *due_ms = now.saturating_add(delay);
        let count = *failures;
        self.commit(next)?;
        Ok((count, delay))
    }

    pub fn retry_pending_now(&mut self, now: u64) -> Result<()> {
        let mut next = self.data.clone();
        for e in next.entries.values_mut() {
            match &mut e.status {
                TaskState::Pending { due_ms, .. } => *due_ms = now,
                TaskState::Conflict => {
                    e.status = TaskState::Pending {
                        failures: 0,
                        due_ms: now,
                    }
                }
                TaskState::Complete { .. } | TaskState::Deferred { .. } => {}
            }
        }
        self.commit(next)
    }

    pub fn next_due(&self, now: u64) -> Option<PendingTask> {
        if !self.healthy {
            return None;
        }
        self.data
            .entries
            .iter()
            .filter_map(|(path, entry)| {
                if let TaskState::Pending { failures, due_ms } = entry.status {
                    if due_ms <= now {
                        return Some((
                            due_ms,
                            PendingTask {
                                relative_path: path.clone(),
                                stamp: entry.stamp,
                                failures,
                            },
                        ));
                    }
                }
                None
            })
            .min_by_key(|(due, _)| *due)
            .map(|(_, task)| task)
    }

    fn conflict_action_id(&self, path: &str, entry: &Entry) -> Result<String> {
        // Bind the action to the exact scope, relative path and journal revision.
        let encoded = serde_json::to_vec(&(&self.data.scope, path, entry))?;
        Ok(sha256_hex(&Sha256::digest(encoded).into()))
    }
    pub fn conflicts(&self, limit: usize) -> Vec<ConflictInfo> {
        self.data
            .entries
            .iter()
            .filter(|(_, e)| matches!(e.status, TaskState::Conflict))
            .take(limit)
            .filter_map(|(path, e)| {
                let action_id = self.conflict_action_id(path, e).ok()?;
                Some(ConflictInfo {
                    relative_path: path.clone(),
                    copy_path: conflict_copy_destination(path, &action_id),
                    action_id,
                })
            })
            .collect()
    }
    pub fn conflict_stamp(&self, path: &str, action_id: &str) -> Option<FileStamp> {
        let e = self.data.entries.get(path)?;
        (matches!(e.status, TaskState::Conflict)
            && self.conflict_action_id(path, e).ok()?.as_str() == action_id)
            .then_some(e.stamp)
    }
    /// Respect a deliberate decision not to upload this revision; neither local
    /// nor remote bytes are modified. Never record a new remote baseline.
    pub fn defer_conflict(
        &mut self,
        path: &str,
        action_id: &str,
        local_sha256: String,
    ) -> Result<bool> {
        if !is_valid_sha256(&local_sha256) {
            bail!("invalid deferred digest");
        }
        if self.conflict_stamp(path, action_id).is_none() {
            return Ok(false);
        }
        let mut next = self.data.clone();
        next.entries.get_mut(path).unwrap().status = TaskState::Deferred {
            sha256: local_sha256,
            copy_path: None,
        };
        self.commit(next)?;
        Ok(true)
    }

    pub fn defer_conflict_copy(
        &mut self,
        path: &str,
        action_id: &str,
        local_sha256: String,
        destination: String,
    ) -> Result<bool> {
        if !is_valid_sha256(&local_sha256)
            || conflict_copy_destination(path, action_id).as_deref() != Some(destination.as_str())
        {
            bail!("invalid conflict copy");
        }
        if self.conflict_stamp(path, action_id).is_none() {
            return Ok(false);
        }
        let mut next = self.data.clone();
        next.entries.get_mut(path).unwrap().status = TaskState::Deferred {
            sha256: local_sha256,
            copy_path: Some(destination),
        };
        self.commit(next)?;
        Ok(true)
    }

    /// Only a verified explicit overwrite receipt updates the remote baseline.
    /// If the source changed during transmission, keep its new revision queued.
    pub fn complete_conflict_overwrite(
        &mut self,
        path: &str,
        action_id: &str,
        digest: String,
        current: Option<FileStamp>,
        now: u64,
    ) -> Result<bool> {
        if !is_valid_sha256(&digest) {
            bail!("invalid committed overwrite digest");
        }
        let Some(previous) = self.conflict_stamp(path, action_id) else {
            return Ok(false);
        };
        let mut next = self.data.clone();
        match current {
            None => { next.entries.remove(path); }
            Some(stamp) if stamp == previous => {
                let entry = next.entries.get_mut(path).unwrap();
                entry.last_confirmed_sha256 = Some(digest.clone());
                entry.status = TaskState::Complete { sha256: digest };
            }
            Some(stamp) => {
                let mut entry = pending(stamp, now);
                entry.last_confirmed_sha256 = Some(digest);
                next.entries.insert(path.into(), entry);
            }
        }
        self.commit(next)?;
        Ok(true)
    }

    pub fn conflict_paths(&self, limit: usize) -> Vec<String> {
        self.data
            .entries
            .iter()
            .filter(|(_, entry)| matches!(entry.status, TaskState::Conflict))
            .take(limit)
            .map(|(path, _)| path.clone())
            .collect()
    }

    pub fn summary(&self) -> QueueSummary {
        let mut summary = QueueSummary::default();
        for e in self.data.entries.values() {
            match e.status {
                TaskState::Pending { failures, .. } => {
                    summary.pending += 1;
                    if failures > 0 {
                        summary.retrying += 1;
                    }
                }
                TaskState::Complete { .. } => summary.completed += 1,
                TaskState::Conflict => summary.conflicts += 1,
                TaskState::Deferred { .. } => summary.deferred += 1,
            }
        }
        summary
    }
}

fn persist(path: &Path, data: &JournalData) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow!("missing synchronization journal directory"))?;
    let bytes = serde_json::to_vec(data)?;
    if bytes.len() as u64 > MAX_JOURNAL_BYTES {
        bail!("synchronization journal exceeds storage limit");
    }
    let mut stage = tempfile::NamedTempFile::new_in(parent)?;
    stage.write_all(&bytes)?;
    stage.as_file().sync_all()?;
    stage.persist(path).map_err(|e| e.error)?;
    #[cfg(unix)]
    File::open(parent)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    const DIGEST: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    fn scope(url: &str) -> JournalScope {
        JournalScope::new("fixture/root".into(), url.into()).unwrap()
    }
    fn stamp(n: u64) -> FileStamp {
        FileStamp {
            size: n,
            modified_ns: n,
        }
    }
    #[test]
    fn crash_before_confirmed_success_keeps_pending_job_and_retry() {
        let temp = tempfile::tempdir().unwrap();
        let mut j = SyncJournal::open(temp.path(), scope("https://a.test"), 1000).unwrap();
        j.observe_edits(vec![("a.txt".into(), stamp(3))], 1000)
            .unwrap();
        let job = j.next_due(1800).unwrap();
        assert_eq!(job.failures, 0);
        drop(j); // simulate process loss during upload
        let mut j = SyncJournal::open(temp.path(), scope("https://a.test"), 2000).unwrap();
        let job = j.next_due(2000).unwrap();
        assert_eq!(j.retry(&job, 2000, 0).unwrap(), (1, 5000));
        drop(j);
        let mut j = SyncJournal::open(temp.path(), scope("https://a.test"), 2500).unwrap();
        assert!(j.next_due(6999).is_none());
        let task = j.next_due(7000).unwrap();
        assert_eq!(task.failures, 1);
        assert!(j.complete(&task, DIGEST.into()).unwrap());
        drop(j);
        let mut j = SyncJournal::open(temp.path(), scope("https://a.test"), 8000).unwrap();
        j.reconcile(vec![("a.txt".into(), stamp(3))], false, 8000)
            .unwrap();
        assert_eq!(j.summary().completed, 1);
        assert!(j.next_due(10000).is_none());
        j.reconcile(vec![("a.txt".into(), stamp(4))], false, 10000)
            .unwrap();
        assert_eq!(j.next_due(10800).unwrap().stamp, stamp(4));
    }
    #[test]
    fn confirmed_baseline_survives_edits_conflict_and_restart() {
        let temp = tempfile::tempdir().unwrap();
        let s = scope("https://a.test");
        let mut j = SyncJournal::open(temp.path(), s.clone(), 100).unwrap();
        j.observe_edits(vec![("doc".into(), stamp(1))], 100)
            .unwrap();
        let first = j.next_due(1000).unwrap();
        j.complete(&first, DIGEST.into()).unwrap();
        j.observe_edits(vec![("doc".into(), stamp(2))], 1200)
            .unwrap();
        assert_eq!(j.last_confirmed_digest("doc"), Some(DIGEST));
        drop(j);
        let mut j = SyncJournal::open(temp.path(), s, 2000).unwrap();
        assert_eq!(j.last_confirmed_digest("doc"), Some(DIGEST));
        let task = j.next_due(2200).unwrap();
        j.mark_conflict(&task).unwrap();
        assert_eq!(j.summary().conflicts, 1);
        assert_eq!(j.conflict_paths(5), vec!["doc".to_string()]);
        assert!(j.next_due(u64::MAX).is_none());
        drop(j);
        let mut j = SyncJournal::open(temp.path(), scope("https://a.test"), 2250).unwrap();
        assert_eq!(j.summary().conflicts, 1);
        assert_eq!(j.last_confirmed_digest("doc"), Some(DIGEST));
        assert!(j.next_due(u64::MAX).is_none());
        j.retry_pending_now(2300).unwrap();
        let task = j.next_due(2300).unwrap();
        let newer = "b".repeat(64);
        j.observe_after_commit(&task, stamp(3), newer.clone(), 2400)
            .unwrap();
        assert_eq!(j.last_confirmed_digest("doc"), Some(newer.as_str()));
        assert_eq!(j.summary().pending, 1);
    }

    #[test]
    fn deferring_conflict_is_durable_and_never_confirms_remote() {
        let temp = tempfile::tempdir().unwrap();
        let scope = scope("https://a.test");
        let mut j = SyncJournal::open(temp.path(), scope.clone(), 0).unwrap();
        j.observe_edits(vec![("doc".into(), stamp(1))], 0).unwrap();
        let task = j.next_due(800).unwrap();
        j.complete(&task, DIGEST.into()).unwrap();
        j.observe_edits(vec![("doc".into(), stamp(2))], 1000)
            .unwrap();
        let task = j.next_due(1800).unwrap();
        j.mark_conflict(&task).unwrap();
        let action = j.conflicts(1).pop().unwrap();
        assert!(!j.defer_conflict("doc", "wrong", "b".repeat(64)).unwrap());
        assert!(j
            .defer_conflict("doc", &action.action_id, "b".repeat(64))
            .unwrap());
        assert_eq!(j.summary().deferred, 1);
        assert_eq!(j.summary().completed, 0);
        assert_eq!(j.last_confirmed_digest("doc"), Some(DIGEST));
        drop(j);
        let mut j = SyncJournal::open(temp.path(), scope, 2000).unwrap();
        j.retry_pending_now(2000).unwrap();
        assert!(j.next_due(u64::MAX).is_none());
        assert_eq!(
            j.deferred_digest("doc", stamp(2)),
            Some("b".repeat(64).as_str())
        );
        j.observe_edits(vec![("doc".into(), stamp(3))], 2001)
            .unwrap();
        assert!(j.conflict_stamp("doc", &action.action_id).is_none());
        assert_eq!(j.last_confirmed_digest("doc"), Some(DIGEST));
        assert!(j.next_due(3000).is_some());
    }

    #[test]
    fn copy_name_is_deterministic_new_and_bound_to_conflict_revision() {
        let dir = tempfile::tempdir().unwrap();
        let mut j = SyncJournal::open(dir.path(), scope("https://a.test"), 0).unwrap();
        let p = "资料/报告.txt";
        j.observe_edits(vec![(p.into(), stamp(1))], 0).unwrap();
        let task = j.next_due(900).unwrap();
        j.mark_conflict(&task).unwrap();
        let a = j.conflicts(1).pop().unwrap();
        let dest = a.copy_path.unwrap();
        assert!(dest.starts_with("资料/报告 (冲突副本-") && dest.ends_with(".txt"));
        assert_eq!(
            conflict_copy_destination(p, &a.action_id).as_deref(),
            Some(dest.as_str())
        );
        assert_ne!(dest, p);
        assert!(j
            .defer_conflict_copy(p, &a.action_id, DIGEST.into(), p.into())
            .is_err());
        assert!(j
            .defer_conflict_copy(p, &a.action_id, DIGEST.into(), dest.clone())
            .unwrap());
        assert_eq!(j.summary().deferred, 1);
        assert_eq!(j.summary().completed, 0);
        assert_eq!(j.last_confirmed_digest(p), None);
        assert!(!j
            .defer_conflict_copy(p, &a.action_id, DIGEST.into(), dest.clone())
            .unwrap());
        drop(j);
        let mut j = SyncJournal::open(dir.path(), scope("https://a.test"), 2000).unwrap();
        j.retry_pending_now(2000).unwrap();
        assert!(j.next_due(u64::MAX).is_none());
        assert_eq!(j.deferred_digest(p, stamp(1)), Some(DIGEST));
        assert!(
            matches!(&j.data.entries[p].status,TaskState::Deferred{copy_path:Some(saved),..} if saved==&dest)
        );
        assert!(conflict_copy_destination("../x", &a.action_id).is_none());
        assert!(
            conflict_copy_destination(&format!("{}.pdf", "字".repeat(200)), &a.action_id)
                .unwrap()
                .len()
                < 200
        );
    }

    #[test]
    fn explicit_overwrite_receipt_preserves_new_local_revision() {
        let dir = tempfile::tempdir().unwrap();
        let mut j = SyncJournal::open(dir.path(), scope("https://a.test"), 0).unwrap();
        j.observe_edits(vec![("doc".into(), stamp(1))], 0).unwrap();
        let task = j.next_due(900).unwrap();
        j.mark_conflict(&task).unwrap();
        let action = j.conflicts(1).pop().unwrap();
        assert!(!j.complete_conflict_overwrite("doc", "invalid", DIGEST.into(), Some(stamp(1)), 1000).unwrap());
        assert_eq!(j.last_confirmed_digest("doc"), None);
        assert!(j.complete_conflict_overwrite("doc", &action.action_id, DIGEST.into(), Some(stamp(2)), 1000).unwrap());
        assert_eq!(j.last_confirmed_digest("doc"), Some(DIGEST));
        assert_eq!(j.summary().pending, 1);
        assert_eq!(j.next_due(1800).unwrap().stamp, stamp(2));
        assert!(!j.complete_conflict_overwrite("doc", &action.action_id, DIGEST.into(), Some(stamp(2)), 2000).unwrap());
    }

    #[test]
    fn changing_scope_never_replays_previous_pending_files() {
        let temp = tempfile::tempdir().unwrap();
        let mut a = SyncJournal::open(temp.path(), scope("https://a.test"), 100).unwrap();
        a.observe_edits(vec![("old.txt".into(), stamp(1))], 100)
            .unwrap();
        let b = SyncJournal::open(temp.path(), scope("https://b.test"), 200).unwrap();
        assert_eq!(b.summary().pending, 0);
        assert!(SyncJournal::open(temp.path(), scope("https://a.test"), 1000).is_err());
        drop(a);
        assert_eq!(
            SyncJournal::open(temp.path(), scope("https://a.test"), 1000)
                .unwrap()
                .summary()
                .pending,
            1
        );
    }
    #[test]
    fn corrupt_journal_fails_closed_and_is_not_overwritten() {
        let temp = tempfile::tempdir().unwrap();
        let s = scope("https://a.test");
        let j = SyncJournal::open(temp.path(), s.clone(), 100).unwrap();
        let file = j.file.clone();
        drop(j);
        fs::write(&file, b"corrupt").unwrap();
        assert!(SyncJournal::open(temp.path(), s, 100).is_err());
        assert_eq!(fs::read(file).unwrap(), b"corrupt");
    }
    #[test]
    fn changes_during_upload_are_not_marked_complete_and_removal_is_local() {
        let temp = tempfile::tempdir().unwrap();
        let mut j = SyncJournal::open(temp.path(), scope("https://a.test"), 0).unwrap();
        j.observe_edits(vec![("a.txt".into(), stamp(3))], 0)
            .unwrap();
        let older = j.next_due(800).unwrap();
        j.observe_edits(vec![("a.txt".into(), stamp(5))], 1000)
            .unwrap();
        assert!(!j.complete(&older, DIGEST.into()).unwrap());
        assert_eq!(j.next_due(1800).unwrap().stamp, stamp(5));
        j.reconcile(vec![], false, 2000).unwrap();
        assert_eq!(j.summary().pending, 0);
        assert!(j
            .observe_edits(vec![("../escape".into(), stamp(3))], 0)
            .is_err());
    }
    #[test]
    fn retry_delay_capped_and_clock_rollback_bounded() {
        let temp = tempfile::tempdir().unwrap();
        let s = scope("https://a.test");
        let mut j = SyncJournal::open(temp.path(), s.clone(), 1_000_000).unwrap();
        j.observe_edits(vec![("a.txt".into(), stamp(2))], 1_000_000)
            .unwrap();
        let mut now = 1_000_800;
        for expected in [5000, 10000, 20000, 40000, 80000, 120000, 120000] {
            let task = j.next_due(now).unwrap();
            let (_, delay) = j.retry(&task, now, 0).unwrap();
            assert_eq!(delay, expected);
            now += delay;
        }
        drop(j);
        let j = SyncJournal::open(temp.path(), s, 0).unwrap();
        assert!(j.next_due(MAX_RETRY_MS).is_some());
    }
    #[test]
    fn failed_persist_disables_new_work_and_preserves_last_state() {
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path().join("journal");
        let mut j = SyncJournal::open(&directory, scope("https://a.test"), 0).unwrap();
        j.observe_edits(vec![("a.txt".into(), stamp(3))], 0)
            .unwrap();
        fs::remove_file(&j.file).unwrap();
        fs::create_dir(&j.file).unwrap();
        assert!(j
            .observe_edits(vec![("b.txt".into(), stamp(4))], 1)
            .is_err());
        assert!(!j.is_healthy());
        assert!(j.next_due(1000).is_none());
        assert_eq!(j.summary().pending, 1);
    }
}
