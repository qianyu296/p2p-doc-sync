//! Process-local opaque IDs for cooperative native download cancellation.
//! The registry stores no path, address, token or file data.
use shared_core::download_cancel::DownloadCancellation;
use std::{
    collections::HashMap,
    sync::{Mutex, MutexGuard, OnceLock},
};

const MAX_JOBS: usize = 64;
const MAX_ID: u64 = i64::MAX as u64;

struct Entry {
    control: DownloadCancellation,
    claimed: bool,
}

struct Registry {
    next: u64,
    entries: HashMap<u64, Entry>,
}

fn registry() -> MutexGuard<'static, Registry> {
    static JOBS: OnceLock<Mutex<Registry>> = OnceLock::new();
    JOBS.get_or_init(|| {
        Mutex::new(Registry {
            next: 1,
            entries: HashMap::new(),
        })
    })
    .lock()
    .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(crate) fn create() -> u64 {
    let mut registry = registry();
    if registry.entries.len() >= MAX_JOBS || registry.next > MAX_ID {
        return 0;
    }
    let id = registry.next;
    registry.next += 1; // ID never wraps or reuses a stale handle.
    registry.entries.insert(
        id,
        Entry {
            control: DownloadCancellation::new(),
            claimed: false,
        },
    );
    id
}

pub(crate) fn cancel(id: u64) -> bool {
    registry()
        .entries
        .get(&id)
        .is_some_and(|entry| entry.control.request_cancel())
}

/// Release only an unstarted registration. A running worker owns its
/// lifetime, so caller release cannot interrupt cleanup or make an active
/// job unreachable for cancellation.
pub(crate) fn release(id: u64) -> bool {
    let mut registry = registry();
    if registry
        .entries
        .get(&id)
        .is_some_and(|entry| !entry.claimed)
    {
        registry.entries.remove(&id);
        true
    } else {
        false
    }
}

pub(crate) struct ClaimedJob {
    id: u64,
    control: DownloadCancellation,
}

impl ClaimedJob {
    pub(crate) fn control(&self) -> &DownloadCancellation {
        &self.control
    }
}

pub(crate) fn claim(id: u64) -> Option<ClaimedJob> {
    let mut registry = registry();
    let entry = registry.entries.get_mut(&id)?;
    if entry.claimed {
        return None;
    }
    entry.claimed = true;
    Some(ClaimedJob {
        id,
        control: entry.control.clone(),
    })
}

impl Drop for ClaimedJob {
    fn drop(&mut self) {
        self.control.finish();
        registry().entries.remove(&self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unstarted_cancel_then_claim_and_duplicate_release_are_safe() {
        let abandoned = create();
        assert_ne!(abandoned, 0);
        assert!(release(abandoned));
        assert!(!release(abandoned));
        assert!(!cancel(abandoned));
        let id = create();
        assert!(id > abandoned);
        assert!(cancel(id));
        assert!(cancel(id));
        let job = claim(id).unwrap();
        assert!(job.control().is_cancelled());
        assert!(claim(id).is_none());
        assert!(!release(id));
        drop(job);
        assert!(!cancel(id));
        assert!(!release(id));
        assert!(claim(id).is_none());
    }
}
