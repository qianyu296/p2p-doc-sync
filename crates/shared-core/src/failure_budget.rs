//! Bounded, in-memory failure windows. Keys are authenticated peer IDs or
//! actual transport addresses, never untrusted request headers.
use std::{
    collections::HashMap,
    hash::Hash,
    time::{Duration, Instant},
};

struct Window {
    started: Instant,
    failures: u32,
}
impl Window {
    fn new(now: Instant) -> Self {
        Self {
            started: now,
            failures: 0,
        }
    }
    fn expired(&self, now: Instant, span: Duration) -> bool {
        now.saturating_duration_since(self.started) >= span
    }
}

pub struct FailureBudget<K> {
    windows: HashMap<K, Window>,
    overflow: Window,
    global: Window,
    capacity: usize,
    per_key: u32,
    global_limit: u32,
    span: Duration,
    next_prune: Instant,
}
impl<K: Hash + Eq + Clone> FailureBudget<K> {
    pub fn new(capacity: usize, per_key: u32, global_limit: u32, span: Duration) -> Self {
        let now = Instant::now();
        Self {
            windows: HashMap::new(),
            overflow: Window::new(now),
            global: Window::new(now),
            capacity,
            per_key,
            global_limit,
            span,
            next_prune: now,
        }
    }

    fn expire(&mut self, now: Instant) {
        if self.global.expired(now, self.span) {
            self.global = Window::new(now);
        }
        if self.overflow.expired(now, self.span) {
            self.overflow = Window::new(now);
        }
        // Periodic bounded pruning, not an O(capacity) scan for every failure.
        if now >= self.next_prune {
            self.next_prune = now + self.span;
            self.windows
                .retain(|_, window| !window.expired(now, self.span));
        }
    }
    /// A proven valid one-time invite is not blocked by unrelated global or
    /// overflow failures. Still rate-limit a known authenticated peer.
    pub fn limited_known_key(&mut self, key: &K, now: Instant) -> bool {
        self.expire(now);
        self.windows.get(key).is_some_and(|window| {
            !window.expired(now, self.span) && window.failures >= self.per_key
        })
    }
    pub fn limited(&mut self, key: &K, now: Instant) -> bool {
        self.expire(now);
        if self.global.failures >= self.global_limit {
            return true;
        }
        if let Some(window) = self.windows.get(key) {
            !window.expired(now, self.span) && window.failures >= self.per_key
        } else {
            self.windows.len() == self.capacity && self.overflow.failures >= self.per_key
        }
    }
    /// Record only failures. Successful requests must not replenish another
    /// source's budget or become blocked merely because failures are high.
    pub fn window_failures(&self) -> u32 {
        self.global.failures
    }

    pub fn record_failure(&mut self, key: K, now: Instant) -> bool {
        self.expire(now);
        self.global.failures = self.global.failures.saturating_add(1);
        let window = if self.windows.contains_key(&key) || self.windows.len() < self.capacity {
            self.windows
                .entry(key.clone())
                .or_insert_with(|| Window::new(now))
        } else {
            &mut self.overflow
        };
        if window.expired(now, self.span) {
            *window = Window::new(now);
        }
        window.failures = window.failures.saturating_add(1);
        self.limited(&key, now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn per_source_limit_expires_and_unrelated_sources_stay_available() {
        let mut b = FailureBudget::new(4, 3, 100, Duration::from_secs(10));
        let now = Instant::now();
        assert!(!b.record_failure(1, now));
        assert!(!b.record_failure(1, now));
        assert!(b.record_failure(1, now));
        assert!(b.limited(&1, now));
        assert!(!b.limited(&2, now));
        assert!(!b.limited(&1, now + Duration::from_secs(10)));
    }
    #[test]
    fn rotating_sources_cannot_grow_the_table_or_reset_global_budget() {
        let mut b = FailureBudget::new(4, 3, 10, Duration::from_secs(30));
        let now = Instant::now();
        for key in 0..9 {
            b.record_failure(key, now);
        }
        assert_eq!(b.windows.len(), 4);
        assert!(b.limited(&99, now));
        b.record_failure(9, now);
        assert!(b.limited(&0, now));
        assert!(!b.limited(&99, now + Duration::from_secs(30)));
        assert!(b.windows.is_empty());
    }
}
