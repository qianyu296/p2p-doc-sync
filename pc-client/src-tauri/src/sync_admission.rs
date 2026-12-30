//! Admission handshake for an explicitly confirmed conflict command.
//! A command may wait briefly for the single durable-journal worker, but
//! must never execute after its caller was told that it was not admitted.
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::Duration;
use tokio::sync::oneshot;

const PENDING: u8 = 0;
const STARTED: u8 = 1;
const CANCELLED: u8 = 2;

pub(crate) const BUSY_MESSAGE: &str =
    "同步任务正在处理文件，请等待当前操作结束或暂停自动同步后再试";

#[derive(Default)]
pub(crate) struct Admission(AtomicU8);

impl Admission {
    /// Worker and waiter compete for the same transition. Once the waiter
    /// cancels it, a late worker cannot claim the command.
    pub(crate) fn try_start(&self) -> bool {
        self.0
            .compare_exchange(PENDING, STARTED, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    fn cancel_if_pending(&self) -> bool {
        self.0
            .compare_exchange(PENDING, CANCELLED, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }
}

/// Bound only admission. Once the worker owns the command, wait for its
/// actual result rather than showing a false timeout while it is hashing,
/// uploading, or committing a durable conflict resolution.
pub(crate) async fn wait_for_result<T>(
    admission: &Admission,
    started: oneshot::Receiver<()>,
    reply: oneshot::Receiver<Result<T, String>>,
    admission_timeout: Duration,
) -> Result<T, String> {
    if tokio::time::timeout(admission_timeout, started).await.is_err()
        && admission.cancel_if_pending()
    {
        return Err(BUSY_MESSAGE.into());
    }
    // A cancelled/closed started signal may also mean the worker rejected
    // the command with a precise error; preserve that reply.
    reply
        .await
        .map_err(|_| "同步任务暂不可用".to_string())?
}

/// Only the journal worker writes this flag; reading it never needs the
/// journal's lock. RAII clears it on every early return or cancellation.
pub(crate) struct WorkerBusy<'a>(&'a AtomicBool);
impl<'a> WorkerBusy<'a> {
    pub(crate) fn enter(flag: &'a AtomicBool) -> Self {
        flag.store(true, Ordering::Release);
        Self(flag)
    }
}
impl Drop for WorkerBusy<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[tokio::test]
    async fn admission_timeout_rejects_late_worker_without_mutation() {
        let admission = Admission::default();
        let (started, waiting) = oneshot::channel();
        let (reply, result) = oneshot::channel::<Result<(), String>>();
        let err = wait_for_result(&admission, waiting, result, Duration::from_millis(5))
            .await
            .unwrap_err();
        assert_eq!(err, BUSY_MESSAGE);
        // A worker becoming available only after the UI reported failure
        // cannot claim or mutate state.
        assert!(!admission.try_start());
        assert!(started.send(()).is_err());
        assert!(reply.send(Ok(())).is_err());
    }

    #[tokio::test]
    async fn accepted_action_reports_real_outcome_even_after_admission_deadline() {
        let admission = Arc::new(Admission::default());
        let (started, waiting) = oneshot::channel();
        let (reply, result) = oneshot::channel();
        // Simulate a worker that won the CAS but whose acknowledgement has
        // not yet been delivered to the caller.
        assert!(admission.try_start());
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(40)).await;
            let _ = started.send(());
            let _ = reply.send(Ok("durably completed"));
        });
        assert_eq!(
            wait_for_result(&admission, waiting, result, Duration::from_millis(5))
                .await
                .unwrap(),
            "durably completed"
        );
        assert!(!admission.try_start());
    }

    #[tokio::test]
    async fn immediate_worker_rejection_preserves_precise_error() {
        let admission = Admission::default();
        let (started, waiting) = oneshot::channel();
        let (reply, result) = oneshot::channel::<Result<(), String>>();
        drop(started);
        reply.send(Err("scope changed".into())).unwrap();
        assert_eq!(
            wait_for_result(&admission, waiting, result, Duration::from_millis(5))
                .await
                .unwrap_err(),
            "scope changed"
        );
    }

    #[test]
    fn busy_flag_is_cleared_on_scope_exit() {
        let busy = AtomicBool::new(false);
        {
            let _guard = WorkerBusy::enter(&busy);
            assert!(busy.load(Ordering::Acquire));
        }
        assert!(!busy.load(Ordering::Acquire));
    }
}
