//! Tray descriptions accept only booleans and aggregate counts, never
//! unrestricted queue messages, paths, URLs, labels, addresses or tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Queue {
    pub available: bool,
    pub busy: bool,
    pub pending: usize,
    pub retrying: usize,
    pub conflicts: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TrayView {
    pub status: String,
    pub pause_action: &'static str,
    pub pause_enabled: bool,
    pub open_enabled: bool,
}

pub(crate) fn view(
    archive: bool,
    has_root: bool,
    read_only: bool,
    paused: bool,
    queue: Option<Queue>,
) -> TrayView {
    let available = queue.is_some_and(|q| q.available);
    let status = if read_only {
        "配置只读 · 同步不可用".into()
    } else if !has_root {
        "尚未配置共享目录".into()
    } else if !archive {
        "纯局域网 · 存档同步未启用".into()
    } else if let Some(q) = queue.filter(|q| q.available) {
        let phase = if paused && q.busy {
            "已暂停 · 当前任务收尾"
        } else if paused {
            "已暂停"
        } else if q.busy {
            "同步处理中"
        } else {
            "等待同步"
        };
        format!(
            "{} · 待处理 {} · 待重试 {} · 冲突 {}",
            phase, q.pending, q.retrying, q.conflicts
        )
    } else {
        "同步状态暂未确认".into()
    };
    TrayView {
        status,
        pause_action: if paused {
            "恢复静默同步"
        } else {
            "暂停静默同步"
        },
        pause_enabled: archive && has_root && !read_only && available,
        open_enabled: has_root,
    }
}

/// Restart is invited only for a durable change made in this session and
/// still different from the running node's private relay configuration.
pub(crate) fn relay_restart_revision(
    revision: u64,
    saved: &str,
    active: Option<&str>,
    read_only: bool,
) -> Option<u64> {
    (revision != 0 && !read_only && saved != active.unwrap_or("")).then_some(revision)
}

pub(crate) type LifecycleGate = tokio::sync::RwLock<()>;

pub(crate) fn operation(
    gate: &LifecycleGate,
) -> Result<tokio::sync::RwLockReadGuard<'_, ()>, String> {
    gate.try_read().map_err(|_| "客户端正在重启，请稍后".into())
}

pub(crate) fn relaunch(
    gate: &LifecycleGate,
) -> Result<tokio::sync::RwLockWriteGuard<'_, ()>, String> {
    gate.try_write()
        .map_err(|_| "还有后台任务正在处理，请稍后重试；未重启".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_unknown_and_lan_states_never_claim_sync_or_enable_pause() {
        let q = Queue {
            available: false,
            busy: true,
            pending: 2,
            retrying: 1,
            conflicts: 9,
        };
        assert_eq!(
            view(false, true, false, false, Some(q)).status,
            "纯局域网 · 存档同步未启用"
        );
        assert!(!view(false, true, false, false, Some(q)).pause_enabled);
        assert!(!view(true, false, false, false, Some(q)).open_enabled);
        assert_eq!(
            view(true, true, false, false, Some(q)).status,
            "同步状态暂未确认"
        );
        assert_eq!(
            view(true, true, true, false, Some(q)).status,
            "配置只读 · 同步不可用"
        );
        assert!(!view(true, true, true, false, Some(q)).pause_enabled);
    }

    #[test]
    fn actual_queue_counts_busy_and_pause_are_distinct() {
        let q = Queue {
            available: true,
            busy: true,
            pending: 3,
            retrying: 2,
            conflicts: 1,
        };
        let running = view(true, true, false, false, Some(q));
        assert_eq!(running.status, "同步处理中 · 待处理 3 · 待重试 2 · 冲突 1");
        assert!(running.open_enabled && running.pause_enabled);
        let paused = view(true, true, false, true, Some(q));
        assert_eq!(
            paused.status,
            "已暂停 · 当前任务收尾 · 待处理 3 · 待重试 2 · 冲突 1"
        );
        assert_eq!(paused.pause_action, "恢复静默同步");
        let idle = view(true, true, false, false, Some(Queue { busy: false, ..q }));
        assert!(idle.status.starts_with("等待同步 ·"));
    }

    #[test]
    fn restart_requires_a_current_successful_change_and_never_read_only() {
        assert_eq!(
            relay_restart_revision(0, "https://private.invalid", None, false),
            None
        );
        assert_eq!(
            relay_restart_revision(1, "https://private.invalid", None, false),
            Some(1)
        );
        assert_eq!(
            relay_restart_revision(2, "", Some("https://private.invalid"), false),
            Some(2)
        );
        assert_eq!(relay_restart_revision(3, "", None, false), None);
        assert_eq!(
            relay_restart_revision(
                4,
                "https://private.invalid",
                Some("https://private.invalid"),
                false
            ),
            None
        );
        assert_eq!(
            relay_restart_revision(5, "https://private.invalid", None, true),
            None
        );
    }

    #[test]
    fn relaunch_cannot_admit_while_operation_runs_or_allow_new_work() {
        let gate = LifecycleGate::new(());
        let worker = operation(&gate).unwrap();
        let download = operation(&gate).unwrap();
        assert!(relaunch(&gate).is_err());
        drop(worker);
        assert!(relaunch(&gate).is_err());
        drop(download);
        let restart = relaunch(&gate).unwrap();
        assert!(operation(&gate).is_err());
        assert!(relaunch(&gate).is_err());
        drop(restart);
        assert!(operation(&gate).is_ok());
    }
}
