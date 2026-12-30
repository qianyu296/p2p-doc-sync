//! Local-only cooperative cancellation for a verified mobile download.
//! It is not a wire protocol field or credential.
use std::{
    future::Future,
    sync::{
        atomic::{AtomicU8, Ordering},
        Arc,
    },
};
use tokio::sync::watch;

const ACTIVE: u8 = 0;
const CANCEL_REQUESTED: u8 = 1;
const PUBLISHING: u8 = 2;
const FINISHED: u8 = 3;

/// The caller requested cancellation before the atomic publication gate.
/// A cancelled result is returned only after owned staging is cleaned.
#[derive(Debug, thiserror::Error)]
#[error("download cancelled")]
pub struct DownloadCancelled;

/// Cancellation won, but the private staging cleanup could not be confirmed.
/// This is terminal too; callers must not turn it into another route attempt.
#[derive(Debug, thiserror::Error)]
#[error("download cancellation cleanup failed")]
pub struct DownloadCancelCleanupFailed;

/// One local download job. The receiver can cancel a blocked network read or
/// dial without dropping filesystem I/O futures. A successful CAS to
/// PUBLISHING is the linearization point: subsequent cancellation is too
/// late, even if the atomic rename is still in progress.
#[derive(Clone)]
pub struct DownloadCancellation {
    inner: Arc<DownloadCancellationState>,
}

struct DownloadCancellationState {
    state: AtomicU8,
    wake: watch::Sender<bool>,
}

impl Default for DownloadCancellation {
    fn default() -> Self {
        Self::new()
    }
}

impl DownloadCancellation {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(DownloadCancellationState {
                state: AtomicU8::new(ACTIVE),
                wake: watch::channel(false).0,
            }),
        }
    }

    /// Nonblocking and idempotent. No transfer or file cleanup is performed
    /// by the caller thread. Returns false once publication or failure won.
    pub fn request_cancel(&self) -> bool {
        match self.inner.state.compare_exchange(
            ACTIVE,
            CANCEL_REQUESTED,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => {
                // send_replace retains the signal even before a network wait
                // subscribes, closing both check/subscribe and wakeup races.
                self.inner.wake.send_replace(true);
                true
            }
            Err(CANCEL_REQUESTED) => true,
            Err(_) => false,
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.inner.state.load(Ordering::Acquire) == CANCEL_REQUESTED
    }

    pub fn check(&self) -> Result<(), DownloadCancelled> {
        if self.is_cancelled() {
            Err(DownloadCancelled)
        } else {
            Ok(())
        }
    }

    async fn cancelled(&self) {
        if self.is_cancelled() {
            return;
        }
        let mut signal = self.inner.wake.subscribe();
        // Sender lives with the cancellation object for this entire wait.
        let _ = signal.wait_for(|requested| *requested).await;
    }

    /// Only use this helper with cancellable network operations. In
    /// particular, do not pass a spawn_blocking join handle or queued file
    /// write: dropping either future would permit late filesystem effects.
    pub async fn network<T>(
        &self,
        operation: impl Future<Output = anyhow::Result<T>>,
    ) -> anyhow::Result<T> {
        tokio::select! {
            biased;
            _ = self.cancelled() => Err(DownloadCancelled.into()),
            result = operation => result,
        }
    }

    /// Claim the right to publish immediately before the same-filesystem
    /// verified rename. Never call this before verification and file sync.
    pub(crate) fn begin_publish(&self) -> anyhow::Result<()> {
        match self.inner.state.compare_exchange(
            ACTIVE,
            PUBLISHING,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => Ok(()),
            Err(CANCEL_REQUESTED) => Err(DownloadCancelled.into()),
            Err(_) => anyhow::bail!("download publication already decided"),
        }
    }

    /// Close the cancellation window on failure and report whether a prior
    /// request won. If it did, caller must clean its owned staging first.
    pub fn cancellation_won_failure(&self) -> bool {
        loop {
            match self.inner.state.load(Ordering::Acquire) {
                CANCEL_REQUESTED => return true,
                FINISHED => return false,
                old => {
                    if self
                        .inner
                        .state
                        .compare_exchange(old, FINISHED, Ordering::AcqRel, Ordering::Acquire)
                        .is_ok()
                    {
                        return false;
                    }
                }
            }
        }
    }

    /// Called only after the job's outcome and any cleanup are decided.
    pub fn finish(&self) {
        self.inner.state.store(FINISHED, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::Arc, time::Duration};

    #[tokio::test]
    async fn cancel_wakes_blocked_network_and_is_idempotent() {
        let control = Arc::new(DownloadCancellation::new());
        let worker = {
            let control = control.clone();
            tokio::spawn(async move {
                control
                    .network(std::future::pending::<anyhow::Result<()>>())
                    .await
            })
        };
        tokio::task::yield_now().await;
        assert!(control.request_cancel());
        assert!(control.request_cancel());
        let err = tokio::time::timeout(Duration::from_secs(1), worker)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert!(err.downcast_ref::<DownloadCancelled>().is_some());
        assert!(control.cancellation_won_failure());
        assert!(control.begin_publish().is_err());
        control.finish();
        assert!(!control.request_cancel());
    }

    #[tokio::test]
    async fn cancellation_before_subscribe_and_publication_race() {
        let control = DownloadCancellation::new();
        assert!(control.request_cancel());
        assert!(control.network(async { Ok(()) }).await.is_err());
        assert!(control.begin_publish().is_err());

        let control = DownloadCancellation::new();
        assert!(control.begin_publish().is_ok());
        assert!(!control.request_cancel());
        assert!(!control.cancellation_won_failure());

        let control = DownloadCancellation::new();
        assert!(!control.cancellation_won_failure());
        assert!(!control.request_cancel());
    }
}
