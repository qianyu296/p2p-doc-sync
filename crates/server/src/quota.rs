use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use shared_core::QuotaStatus;
use std::path::{Path, PathBuf};

/// Computes total used bytes inside the archive directory.
pub fn compute_used_bytes(root: &Path) -> Result<u64> {
    let mut total = 0u64;
    for entry in walk_files(root)? {
        if let Ok(meta) = std::fs::metadata(&entry) {
            total = total.saturating_add(meta.len());
        }
    }
    Ok(total)
}

pub fn quota_status(root: &Path, limit_bytes: u64) -> Result<QuotaStatus> {
    let used = compute_used_bytes(root)?;
    Ok(QuotaStatus::from_usage(used, limit_bytes))
}

/// Removes files whose `mtime` is older than `retention_days`.
pub fn cleanup_expired_files(root: &Path, retention_days: i64) -> Result<usize> {
    let cutoff = Utc::now() - Duration::days(retention_days);
    let mut removed = 0usize;

    for path in walk_files(root)? {
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        let Ok(modified) = meta.modified() else {
            continue;
        };
        let modified_dt: DateTime<Utc> = modified.into();
        if modified_dt < cutoff && std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    Ok(removed)
}

pub fn walk_files(root: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    if !root.exists() {
        return Ok(files);
    }
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.is_file() {
                files.push(path);
            }
        }
    }
    Ok(files)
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
        assert_eq!(cleanup_expired_files(&dir, 3).unwrap(), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
