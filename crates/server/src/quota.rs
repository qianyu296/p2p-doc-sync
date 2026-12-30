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

/// Caller holds the mutation commit guard. Do not remove an active upload's
/// old version; unpublished stages are excluded by the sandbox itself.
pub fn cleanup_expired_files(
    sb: &SharedSandbox,
    retention_days: i64,
    active: impl Fn(&str) -> bool,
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
        if DateTime::<Utc>::from(modified) < cutoff
            && !active(&relative)
            && sb.resolve_read(&relative).is_ok()
        {
            match std::fs::remove_file(&path) {
                Ok(()) => removed += 1,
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
        let dir = tempfile::tempdir().unwrap();
        let old = SystemTime::now() - std::time::Duration::from_secs(7 * 24 * 3600);
        for name in ["active.txt", "expire.txt"] {
            let f = std::fs::File::create(dir.path().join(name)).unwrap();
            f.set_times(std::fs::FileTimes::new().set_modified(old))
                .unwrap();
        }
        let sb = SharedSandbox::new(dir.path()).unwrap();
        assert_eq!(
            cleanup_expired_files(&sb, 3, |path| path == "active.txt").unwrap(),
            1
        );
        assert!(dir.path().join("active.txt").exists());
        assert!(!dir.path().join("expire.txt").exists());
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
        assert_eq!(
            cleanup_expired_files(&SharedSandbox::new(&dir).unwrap(), 3, |_| false).unwrap(),
            0
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
