//! Pure-logic state machine that decides when the daemon should re-run
//! the bringup recipe.
//!
//! Separated from [`crate::sms::daemon_role`] so the latter stays focused
//! on AT/URC plumbing. No AT I/O happens here — `decide` is a small
//! function over the cached `PdpContext` and the wall clock; the daemon
//! main loop calls it once per reconcile tick.

use crate::collector::pdp::PdpContext;
use crate::engine::bringup::{BringupOutcome, FailureKind, SessionState};

/// Backoff schedule (ms) indexed by `consecutive_failures - 1`.
/// Tail is clamped to the last entry so we don't grow unbounded.
const BACKOFF_TABLE_MS: &[u64] = &[
    30_000,  // 30s
    60_000,  // 60s
    120_000, // 2m
    300_000, // 5m
    600_000, // 10m
];

/// What [`BringupReconciler::decide`] tells the daemon main loop.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ReconcileDecision {
    /// Already up, in backoff, or in a permanent failure state.
    Skip,
    /// Run the recipe.
    Run,
}

#[derive(Default, Debug)]
pub struct BringupReconciler {
    /// Earliest wall-clock time (ms) at which a new attempt may run.
    /// `0` means "no backoff" — first cold-start fires immediately.
    next_attempt_ms: u64,
    consecutive_failures: u32,
    /// Sticky failure kind that should not be retried automatically
    /// (operator action required). `force()` clears it.
    terminal_failure: Option<FailureKind>,
}

impl BringupReconciler {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn consecutive_failures(&self) -> u32 {
        self.consecutive_failures
    }

    /// Should the main loop run the bringup recipe right now?
    ///
    /// `pdp` is the daemon's cached view of the active context.
    /// `now_ms` is wall-clock milliseconds (the same clock that backed
    /// `next_attempt_ms`).
    pub fn decide(&self, pdp: Option<&PdpContext>, now_ms: u64) -> ReconcileDecision {
        if self.terminal_failure.is_some() {
            return ReconcileDecision::Skip;
        }
        if pdp.is_some_and(|p| p.activated_at_ms().is_some()) {
            return ReconcileDecision::Skip;
        }
        if now_ms < self.next_attempt_ms {
            return ReconcileDecision::Skip;
        }
        ReconcileDecision::Run
    }

    /// Update internal state after a recipe run.
    pub fn record_outcome(&mut self, outcome: &BringupOutcome, now_ms: u64) {
        if outcome.is_up() {
            self.consecutive_failures = 0;
            self.terminal_failure = None;
            self.next_attempt_ms = 0;
            return;
        }
        if let SessionState::Failed(failed) = &outcome.state {
            if matches!(
                failed.kind,
                FailureKind::SimLocked | FailureKind::NoUsableSim
            ) {
                self.terminal_failure = Some(failed.kind);
                // Don't bump backoff when we're going terminal — the
                // counter is for transient failure pacing.
                return;
            }
        }
        // Skipped + non-terminal Failed: count as a transient failure
        // and pace the next attempt.
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        let idx = (self.consecutive_failures.saturating_sub(1)) as usize;
        let delay = BACKOFF_TABLE_MS
            .get(idx)
            .copied()
            .unwrap_or_else(|| *BACKOFF_TABLE_MS.last().expect("non-empty"));
        self.next_attempt_ms = now_ms.saturating_add(delay);
    }

    /// Operator-driven kick (LuCI Reconnect button / `ubus call cellctl
    /// bringup_now`). Clears any sticky terminal failure and the backoff
    /// timer; the next reconcile tick will run the recipe.
    pub fn force(&mut self) {
        self.next_attempt_ms = 0;
        self.terminal_failure = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::bringup::{SessionFailed, SessionUp};
    use alloc::string::ToString;
    use core::net::IpAddr;
    use core::net::Ipv4Addr;

    fn up_outcome() -> BringupOutcome {
        BringupOutcome {
            state: SessionState::Up(SessionUp {
                addr1: IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)),
                addr2: None,
                dns: alloc::vec::Vec::new(),
                netdev: None,
                registered: None,
            }),
        }
    }

    fn failed_outcome(kind: FailureKind) -> BringupOutcome {
        BringupOutcome {
            state: SessionState::Failed(SessionFailed {
                kind,
                detail: "test".to_string(),
            }),
        }
    }

    #[test]
    fn cold_start_runs() {
        let r = BringupReconciler::new();
        assert_eq!(r.decide(None, 0), ReconcileDecision::Run);
    }

    #[test]
    fn active_pdp_skips() {
        let r = BringupReconciler::new();
        let mut pdp = PdpContext::new(1);
        pdp.observe_active(123);
        assert_eq!(r.decide(Some(&pdp), 999_999), ReconcileDecision::Skip);
    }

    #[test]
    fn failure_increments_backoff() {
        let mut r = BringupReconciler::new();
        r.record_outcome(&failed_outcome(FailureKind::Transport), 0);
        assert_eq!(r.consecutive_failures, 1);
        // First entry of the backoff table is 30s; before it elapses, skip.
        assert_eq!(r.decide(None, 29_000), ReconcileDecision::Skip);
        assert_eq!(r.decide(None, 30_000), ReconcileDecision::Run);

        r.record_outcome(&failed_outcome(FailureKind::Transport), 30_000);
        assert_eq!(r.consecutive_failures, 2);
        // Second entry is 60s offset from now=30_000.
        assert_eq!(r.decide(None, 89_000), ReconcileDecision::Skip);
        assert_eq!(r.decide(None, 90_000), ReconcileDecision::Run);
    }

    #[test]
    fn backoff_clamps_to_last_entry() {
        let mut r = BringupReconciler::new();
        // Fire enough failures to overrun the table.
        for i in 0..10 {
            r.record_outcome(&failed_outcome(FailureKind::Transport), i * 1000);
        }
        // Last delay must equal the last table entry.
        assert_eq!(r.next_attempt_ms - 9_000, *BACKOFF_TABLE_MS.last().unwrap());
    }

    #[test]
    fn success_clears_backoff() {
        let mut r = BringupReconciler::new();
        r.record_outcome(&failed_outcome(FailureKind::Transport), 0);
        assert!(r.consecutive_failures > 0);
        r.record_outcome(&up_outcome(), 100);
        assert_eq!(r.consecutive_failures, 0);
        assert_eq!(r.next_attempt_ms, 0);
    }

    #[test]
    fn permanent_failure_is_sticky() {
        let mut r = BringupReconciler::new();
        r.record_outcome(&failed_outcome(FailureKind::SimLocked), 0);
        assert_eq!(r.decide(None, u64::MAX), ReconcileDecision::Skip);
    }

    #[test]
    fn permanent_failure_kinds_table() {
        for kind in [FailureKind::SimLocked, FailureKind::NoUsableSim] {
            let mut r = BringupReconciler::new();
            r.record_outcome(&failed_outcome(kind), 0);
            assert!(r.terminal_failure.is_some());
        }
        // Other kinds are transient — backoff but no terminal flag.
        for kind in [
            FailureKind::Transport,
            FailureKind::AtLayer,
            FailureKind::RegistrationTimeout,
            FailureKind::PdpActivationFailed,
            FailureKind::EiaapnNotApplied,
            FailureKind::UsbResolve,
        ] {
            let mut r = BringupReconciler::new();
            r.record_outcome(&failed_outcome(kind), 0);
            assert!(r.terminal_failure.is_none(), "kind {kind:?} went terminal");
        }
    }

    #[test]
    fn force_clears_terminal_and_backoff() {
        let mut r = BringupReconciler::new();
        r.record_outcome(&failed_outcome(FailureKind::SimLocked), 0);
        r.record_outcome(&failed_outcome(FailureKind::Transport), 0);
        assert_eq!(r.decide(None, 0), ReconcileDecision::Skip);
        r.force();
        assert_eq!(r.decide(None, 0), ReconcileDecision::Run);
    }
}
