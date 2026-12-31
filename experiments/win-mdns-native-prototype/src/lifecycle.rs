//! Pure registration lifecycle. One native registration per helper process.
//! On uncertainty the helper must exit; Windows ties registration to process
//! lifetime, and we never reuse an arena or start another register after stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stage {
    Register,
    Deregister,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    Registering,
    Cancelling,
    Registered,
    Deregistering,
    Done,
    Unsafe,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Action {
    Nothing,
    Register,
    CancelPending,
    Deregister,
    RegistrationConfirmed,
    MustExit,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Completion {
    pub stage: Stage,
    pub status_success: bool,
    pub expected_metadata: bool,
}

pub(crate) struct Lifecycle {
    phase: Phase,
    epoch: u64,
}

impl Lifecycle {
    pub(crate) fn new() -> Self {
        Self {
            phase: Phase::Idle,
            epoch: 0,
        }
    }

    pub(crate) fn begin(&mut self, opt_in: bool, record_epoch: u64, current_epoch: u64) -> Action {
        if self.phase != Phase::Idle {
            return self.uncertain();
        }
        if !opt_in || record_epoch == 0 || record_epoch != current_epoch {
            return Action::Nothing;
        }
        self.phase = Phase::Registering;
        self.epoch = record_epoch;
        Action::Register
    }

    pub(crate) fn submitted(&mut self, action: Action, expected_native_status: bool) -> Action {
        // PENDING for register/deregister, SUCCESS for cancel. Neither is an
        // acknowledgment of actual announce/removal.
        match (self.phase, action, expected_native_status) {
            (Phase::Registering, Action::Register, true)
            | (Phase::Cancelling, Action::CancelPending, true)
            | (Phase::Deregistering, Action::Deregister, true) => Action::Nothing,
            _ => self.uncertain(),
        }
    }

    pub(crate) fn invalidate(&mut self, still_opted_in: bool, current_epoch: u64) -> Action {
        if still_opted_in && current_epoch == self.epoch {
            return Action::Nothing;
        }
        self.stop()
    }

    pub(crate) fn stop(&mut self) -> Action {
        match self.phase {
            Phase::Registering => {
                self.phase = Phase::Cancelling;
                Action::CancelPending
            }
            Phase::Registered => {
                self.phase = Phase::Deregistering;
                Action::Deregister
            }
            Phase::Cancelling | Phase::Deregistering => Action::Nothing,
            Phase::Idle | Phase::Done | Phase::Unsafe => Action::MustExit,
        }
    }

    pub(crate) fn complete(
        &mut self,
        event: Completion,
        still_opted_in: bool,
        current_epoch: u64,
    ) -> Action {
        match (self.phase, event.stage) {
            (Phase::Registering | Phase::Cancelling, Stage::Register) => {
                if !event.status_success {
                    // Failure/cancellation means helper exits, not retry.
                    self.phase = Phase::Done;
                    return Action::MustExit;
                }
                if self.phase == Phase::Cancelling
                    || !still_opted_in
                    || current_epoch != self.epoch
                    || !event.expected_metadata
                {
                    // A late success after cancel or a modified hostname /
                    // address must be deregistered, never shown as confirmed.
                    self.phase = Phase::Deregistering;
                    return Action::Deregister;
                }
                self.phase = Phase::Registered;
                Action::RegistrationConfirmed
            }
            (Phase::Deregistering, Stage::Deregister) => {
                if event.status_success {
                    self.phase = Phase::Done;
                    Action::MustExit
                } else {
                    self.uncertain()
                }
            }
            _ => self.uncertain(),
        }
    }

    pub(crate) fn timeout(&mut self) -> Action {
        match self.phase {
            Phase::Registering | Phase::Cancelling | Phase::Deregistering => self.uncertain(),
            Phase::Registered | Phase::Idle => Action::Nothing,
            Phase::Done | Phase::Unsafe => Action::MustExit,
        }
    }

    pub(crate) fn uncertain(&mut self) -> Action {
        self.phase = Phase::Unsafe;
        Action::MustExit
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const GOOD: Completion = Completion {
        stage: Stage::Register,
        status_success: true,
        expected_metadata: true,
    };
    const DEREG: Completion = Completion {
        stage: Stage::Deregister,
        status_success: true,
        expected_metadata: true,
    };
    #[test]
    fn default_off_stale_epoch_and_pending_not_confirmation() {
        let mut m = Lifecycle::new();
        assert_eq!(m.begin(false, 2, 2), Action::Nothing);
        assert_eq!(m.begin(true, 0, 0), Action::Nothing);
        assert_eq!(m.begin(true, 2, 3), Action::Nothing);
        assert_eq!(m.begin(true, 2, 2), Action::Register);
        assert_eq!(m.submitted(Action::Register, true), Action::Nothing);
        assert_eq!(m.complete(GOOD, true, 2), Action::RegistrationConfirmed);
        assert_eq!(m.invalidate(true, 3), Action::Deregister);
        assert_eq!(m.submitted(Action::Deregister, true), Action::Nothing);
        assert_eq!(m.complete(DEREG, false, 3), Action::MustExit);
        assert_eq!(m.begin(true, 3, 3), Action::MustExit);
    }
    #[test]
    fn cancel_pending_is_not_reuse_late_success_requires_deregister() {
        let mut m = Lifecycle::new();
        assert_eq!(m.begin(true, 5, 5), Action::Register);
        assert_eq!(m.stop(), Action::CancelPending);
        assert_eq!(m.submitted(Action::CancelPending, true), Action::Nothing);
        assert_eq!(m.stop(), Action::Nothing);
        assert_eq!(m.complete(GOOD, false, 6), Action::Deregister);
        assert_eq!(m.complete(DEREG, false, 6), Action::MustExit);
    }
    #[test]
    fn timeout_cancel_no_callback_and_immediate_error_exit() {
        for action in [Action::CancelPending, Action::Register, Action::Deregister] {
            let mut m = Lifecycle::new();
            m.begin(true, 1, 1);
            if action == Action::CancelPending {
                m.stop();
            }
            if action == Action::Deregister {
                m.complete(GOOD, true, 1);
                m.stop();
            }
            assert_eq!(m.submitted(action, false), Action::MustExit);
            assert_eq!(m.begin(true, 2, 2), Action::MustExit);
        }
        let mut m = Lifecycle::new();
        m.begin(true, 1, 1);
        m.stop();
        m.submitted(Action::CancelPending, true);
        assert_eq!(m.timeout(), Action::MustExit);
    }
    #[test]
    fn metadata_or_network_mismatch_never_confirm_and_duplicate_fails_closed() {
        let mut m = Lifecycle::new();
        m.begin(true, 1, 1);
        assert_eq!(
            m.complete(
                Completion {
                    expected_metadata: false,
                    ..GOOD
                },
                true,
                1
            ),
            Action::Deregister
        );
        assert_eq!(m.complete(DEREG, false, 2), Action::MustExit);
        let mut m = Lifecycle::new();
        m.begin(true, 1, 1);
        assert_eq!(m.complete(GOOD, true, 2), Action::Deregister);
        assert_eq!(m.complete(GOOD, true, 2), Action::MustExit);
        let mut m = Lifecycle::new();
        m.begin(true, 1, 1);
        assert_eq!(m.complete(GOOD, true, 1), Action::RegistrationConfirmed);
        assert_eq!(m.complete(GOOD, true, 1), Action::MustExit);
    }
    #[test]
    fn error_callbacks_and_deregistration_failure_exit() {
        let mut m = Lifecycle::new();
        m.begin(true, 1, 1);
        assert_eq!(
            m.complete(
                Completion {
                    status_success: false,
                    ..GOOD
                },
                true,
                1
            ),
            Action::MustExit
        );
        let mut m = Lifecycle::new();
        m.begin(true, 1, 1);
        m.complete(GOOD, true, 1);
        m.stop();
        assert_eq!(
            m.complete(
                Completion {
                    status_success: false,
                    ..DEREG
                },
                false,
                2
            ),
            Action::MustExit
        );
    }
}
