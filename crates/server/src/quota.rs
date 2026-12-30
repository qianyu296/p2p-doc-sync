use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use shared_core::{QuotaStatus, SharedSandbox};
#[cfg(test)]
use std::path::Path;

/// Computes total used bytes inside the archive directory.
#[cfg(test)]
pub fn compute_used_bytes(root: &Path) -> Result<u64> {
    compute_archive_usage(&SharedSandbox::new(root)?)
}

pub fn compute_archive_usage(sb: &SharedSandbox) -> Result<u64> {
    let mut total = 0u64;
    for (_, metadata) in sb.walk_file_metadata(100_000)? {
        total = total
            .checked_add(metadata.len())
            .ok_or_else(|| anyhow::anyhow!("archive quota overflow"))?;
    }
    Ok(total)
}

pub fn quota_status(sb: &SharedSandbox, limit_bytes: u64) -> Result<QuotaStatus> {
    Ok(QuotaStatus::from_usage(
        compute_archive_usage(sb)?,
        limit_bytes,
    ))
}

/// Acquire an individual path lease before backup, then the short mutation
/// guard only for final publication. Skip actively uploaded destinations.
pub fn cleanup_expired_files(
    sb: &SharedSandbox,
    history: &crate::history::HistoryStore,
    retention_days: i64,
    writes: &std::sync::Arc<crate::writes::ArchiveWrites>,
) -> Result<usize> {
    let cutoff = Utc::now() - Duration::days(retention_days);
    let mut removed = 0usize;
    for (path, meta) in sb.walk_file_metadata(100_000)? {
        let relative = path
            .strip_prefix(sb.root())?
            .to_string_lossy()
            .replace('\\', "/");
        let Ok(modified) = meta.modified() else {
            continue;
        };
        if DateTime::<Utc>::from(modified) < cutoff && sb.resolve_read(&relative).is_ok() {
            let Ok(lease) = writes.acquire(&relative) else {
                continue;
            };
            let file = match sb.open_read(&relative) {
                Ok(f) => f,
                Err(_) => continue,
            };
            if DateTime::<Utc>::from(file.metadata()?.modified()?) >= cutoff {
                continue;
            }
            let version = shared_core::integrity::file_snapshot_version(&relative, &file)?;
            drop(file);
            history.capture(sb, &relative, &version, "cleanup")?;
            let _commit = writes.commit.clone().blocking_lock_owned();
            let current = match sb.open_read(&relative) {
                Ok(f) => f,
                Err(_) => continue,
            };
            if shared_core::integrity::file_snapshot_version(&relative, &current)? != version {
                continue;
            }
            drop(current);
            let path = sb.resolve_read(&relative)?;
            match std::fs::remove_file(&path) {
                Ok(()) => {
                    lease.release();
                    #[cfg(unix)]
                    std::fs::File::open(
                        path.parent()
                            .ok_or_else(|| anyhow::anyhow!("invalid cleanup path"))?,
                    )?
                    .sync_all()?;
                    removed += 1;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            }
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use shared_core::protocol::DEFAULT_SERVER_QUOTA_BYTES;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn quota_status_warning_and_full_thresholds() {
        let warn = QuotaStatus::from_usage(
            (DEFAULT_SERVER_QUOTA_BYTES as f64 * 0.91) as u64,
            DEFAULT_SERVER_QUOTA_BYTES,
        );
        assert!(warn.warning_reached);
        assert!(!warn.is_full);

        let full = QuotaStatus::from_usage(DEFAULT_SERVER_QUOTA_BYTES, DEFAULT_SERVER_QUOTA_BYTES);
        assert!(full.warning_reached);
        assert!(full.is_full);
    }

    #[test]
    fn periodic_cleanup_skips_active_upload_destinations() {
        let root = tempfile::tempdir().unwrap();
        let archive = root.path().join("archive");
        let private = root.path().join("state");
        std::fs::create_dir(&archive).unwrap();
        std::fs::create_dir(&private).unwrap();
        let history =
            crate::history::HistoryStore::open(private.join("history"), &archive, 1024).unwrap();
        let old = SystemTime::now() - std::time::Duration::from_secs(7 * 24 * 3600);
        for name in ["active.txt", "expire.txt"] {
            let f = std::fs::File::create(archive.join(name)).unwrap();
            f.set_times(std::fs::FileTimes::new().set_modified(old))
                .unwrap();
        }
        let sb = SharedSandbox::new(&archive).unwrap();
        let writes = std::sync::Arc::new(crate::writes::ArchiveWrites::default());
        let _active = writes.acquire("active.txt").unwrap();
        assert_eq!(cleanup_expired_files(&sb, &history, 3, &writes).unwrap(), 1);
        assert!(archive.join("active.txt").exists());
        assert!(!archive.join("expire.txt").exists());
    }

    #[test]
    fn cleanup_history_full_keeps_expired_file() {
        let root = tempfile::tempdir().unwrap();
        let archive = root.path().join("archive");
        let private = root.path().join("state");
        std::fs::create_dir(&archive).unwrap();
        std::fs::create_dir(&private).unwrap();
        let p = archive.join("expired.txt");
        std::fs::write(&p, b"old data").unwrap();
        // set_times requires a writable handle on Windows.
        let f = std::fs::File::options().write(true).open(&p).unwrap();
        f.set_times(
            std::fs::FileTimes::new()
                .set_modified(SystemTime::now() - std::time::Duration::from_secs(7 * 86400)),
        )
        .unwrap();
        drop(f);
        let sb = SharedSandbox::new(&archive).unwrap();
        let history =
            crate::history::HistoryStore::open(private.join("history"), sb.root(), 1).unwrap();
        let writes = std::sync::Arc::new(crate::writes::ArchiveWrites::default());
        assert!(cleanup_expired_files(&sb, &history, 3, &writes)
            .unwrap_err()
            .is::<crate::history::HistoryFull>());
        assert_eq!(std::fs::read(p).unwrap(), b"old data");
    }

    #[test]
    fn explicit_history_purge_unblocks_periodic_cleanup() {
        let root = tempfile::tempdir().unwrap();
        let archive = root.path().join("archive");
        let private = root.path().join("state");
        std::fs::create_dir_all(&archive).unwrap();
        std::fs::create_dir_all(&private).unwrap();
        std::fs::write(archive.join("fresh.txt"), b"stay").unwrap();
        std::fs::write(archive.join("expired.txt"), b"gone").unwrap();
        let sb = SharedSandbox::new(&archive).unwrap();
        let history = crate::history::HistoryStore::open(private.join("history"), sb.root(), 4).unwrap();
        let writes = std::sync::Arc::new(crate::writes::ArchiveWrites::default());
        let v = shared_core::integrity::file_snapshot_version("fresh.txt", &sb.open_read("fresh.txt").unwrap()).unwrap();
        history.capture(&sb, "fresh.txt", &v, "replace").unwrap();
        let f = std::fs::File::options()
            .write(true)
            .open(archive.join("expired.txt"))
            .unwrap();
        f.set_times(std::fs::FileTimes::new().set_modified(SystemTime::now() - std::time::Duration::from_secs(7 * 86400))).unwrap();
        drop(f);
        assert!(cleanup_expired_files(&sb, &history, 3, &writes).unwrap_err().is::<crate::history::HistoryFull>());
        assert!(archive.join("expired.txt").exists());
        let page = history.list(None, 1, None).unwrap();
        let id = &page.versions[0].id;
        let confirmation = history.purge_preview(id).unwrap().unwrap().confirmation;
        // The real purge handler takes the path lease too.
        {
            let _lease = writes.acquire("fresh.txt").unwrap();
            history.purge(id, &confirmation).unwrap();
        }
        assert_eq!(cleanup_expired_files(&sb, &history, 3, &writes).unwrap(), 1);
        assert!(!archive.join("expired.txt").exists());
        assert_eq!(std::fs::read(archive.join("fresh.txt")).unwrap(), b"stay");
        let page = history.list(None, 1, None).unwrap();
        assert_eq!((page.total_records, page.history_used_bytes), (1, 4));
        assert_eq!(page.versions[0].reason, "cleanup");
    }

    #[test]
    fn walk_and_usage_count_files() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("p2p_quota_{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.bin"), vec![0u8; 1024]).unwrap();
        std::fs::write(dir.join("b.bin"), vec![0u8; 2048]).unwrap();

        assert_eq!(compute_used_bytes(&dir).unwrap(), 3072);
        let private = tempfile::tempdir().unwrap();
        let history =
            crate::history::HistoryStore::open(private.path().join("history"), &dir, 4096).unwrap();
        assert_eq!(
            cleanup_expired_files(
                &SharedSandbox::new(&dir).unwrap(),
                &history,
                3,
                &std::sync::Arc::new(crate::writes::ArchiveWrites::default())
            )
            .unwrap(),
            0
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}

