//! Bounded per-path mutation leases and logical-quota reservations.
//! No mutex is held across upload network I/O. The short commit mutex orders
//! filesystem snapshots, reservation calculation and atomic publication.
use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteError {
    Busy,
    Quota,
    Unavailable,
}

#[derive(Default)]
pub struct ArchiveWrites {
    paths: Mutex<HashMap<String, u64>>,
    pub commit: Arc<tokio::sync::Mutex<()>>,
}

fn key(path: &str) -> String {
    // Conservatively treat case aliases as conflicting even on case-sensitive
    // hosts; the sandbox separately verifies actual canonical filesystem paths.
    path.to_lowercase()
}
fn overlaps(a: &str, b: &str) -> bool {
    a == b
        || a.strip_prefix(b).is_some_and(|s| s.starts_with('/'))
        || b.strip_prefix(a).is_some_and(|s| s.starts_with('/'))
}

impl ArchiveWrites {
    pub fn acquire(self: &Arc<Self>, relative: &str) -> Result<PathLease, WriteError> {
        let key = key(relative);
        let mut paths = self.paths.lock().map_err(|_| WriteError::Unavailable)?;
        if paths.keys().any(|active| overlaps(active, &key)) {
            return Err(WriteError::Busy);
        }
        // The HTTP admission semaphore is also bounded, this protects the
        // coordinator should another caller use the lease API in the future.
        if paths.len() >= 32 {
            return Err(WriteError::Busy);
        }
        paths.insert(key.clone(), 0);
        Ok(PathLease(Arc::new(LeaseInner {
            owner: self.clone(),
            key,
            released: AtomicBool::new(false),
        })))
    }

    #[cfg(test)]
    pub fn path_active(&self, relative: &str) -> bool {
        let key = key(relative);
        self.paths
            .lock()
            .map(|paths| paths.keys().any(|active| overlaps(active, &key)))
            .unwrap_or(true)
    }
}

struct LeaseInner {
    owner: Arc<ArchiveWrites>,
    key: String,
    released: AtomicBool,
}
impl LeaseInner {
    fn release(&self) {
        if !self.released.swap(true, Ordering::AcqRel) {
            if let Ok(mut paths) = self.owner.paths.lock() {
                paths.remove(&self.key);
            }
        }
    }
}
impl Drop for LeaseInner {
    fn drop(&mut self) {
        self.release();
    }
}

#[derive(Clone)]
pub struct PathLease(Arc<LeaseInner>);
impl PathLease {
    /// Call only while holding the commit mutex and using a committed archive
    /// usage snapshot. A replacement cannot borrow another upload's future shrink.
    pub fn reserve(
        &self,
        used: u64,
        existing: u64,
        declared: u64,
        limit: u64,
    ) -> Result<(), WriteError> {
        if self.0.released.load(Ordering::Acquire) {
            return Err(WriteError::Unavailable);
        }
        let mut paths = self
            .0
            .owner
            .paths
            .lock()
            .map_err(|_| WriteError::Unavailable)?;
        let others = paths
            .iter()
            .filter(|(key, _)| *key != &self.0.key)
            .try_fold(0u64, |total, (_, growth)| total.checked_add(*growth))
            .ok_or(WriteError::Quota)?;
        let projected = used
            .checked_sub(existing)
            .and_then(|n| n.checked_add(declared))
            .and_then(|n| n.checked_add(others))
            .ok_or(WriteError::Quota)?;
        if projected > limit {
            return Err(WriteError::Quota);
        }
        *paths.get_mut(&self.0.key).ok_or(WriteError::Unavailable)? =
            declared.saturating_sub(existing);
        Ok(())
    }

    /// After successful publication while the commit mutex is held, the
    /// growth is now counted in committed usage, so do not count it twice.
    pub fn release(&self) {
        self.0.release();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn competing_growth_is_reserved_and_released_on_cancel() {
        let writes = Arc::new(ArchiveWrites::default());
        let a = writes.acquire("folder/a").unwrap();
        assert!(matches!(writes.acquire("FOLDER/A"), Err(WriteError::Busy)));
        assert!(matches!(writes.acquire("folder"), Err(WriteError::Busy)));
        let b = writes.acquire("folder/b").unwrap();
        assert!(a.reserve(80, 0, 15, 100).is_ok());
        assert_eq!(b.reserve(80, 0, 6, 100), Err(WriteError::Quota));
        assert!(b.reserve(80, 0, 5, 100).is_ok());
        let retained = a.clone();
        drop(a);
        assert!(writes.path_active("folder/a"));
        drop(retained);
        assert!(!writes.path_active("folder/a"));
        assert!(b.reserve(80, 0, 20, 100).is_ok());
        b.release();
        assert!(!writes.path_active("folder/b"));
        let next = writes.acquire("folder/b").unwrap();
        drop(b);
        assert!(writes.path_active("folder/b"));
        drop(next);
    }
    #[test]
    fn future_shrink_is_not_lent_and_overflow_fails_closed() {
        let writes = Arc::new(ArchiveWrites::default());
        let a = writes.acquire("a").unwrap();
        let b = writes.acquire("b").unwrap();
        assert!(a.reserve(100, 20, 10, 100).is_ok());
        assert_eq!(b.reserve(100, 0, 1, 100), Err(WriteError::Quota));
        assert_eq!(b.reserve(u64::MAX, 0, 1, u64::MAX), Err(WriteError::Quota));
        a.release();
        assert!(b.reserve(90, 0, 10, 100).is_ok());
    }
}
