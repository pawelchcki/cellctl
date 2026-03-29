//! Bringup orchestrator — drives a recipe to completion against a session.
//!
//! Owns the state machine. Per-step AT I/O is delegated to
//! `engine::Session::dispatch`; the orchestrator owns retry policy
//! (registration polling, EMPTY_EUICC recovery, single CME 3383 retry on
//! activate) and timeout budgeting.
//!
//! The orchestrator does NOT own the transport, the netdev resolver, or
//! the URC subscription — those are passed in or invoked from the CLI /
//! daemon callers, which keeps this module pure-logic and unit-testable
//! against a mock transport.

pub mod recipe;
pub mod state;

use core::net::{IpAddr, Ipv6Addr};
use core::str::FromStr;
use core::time::Duration;

use alloc::format;
use alloc::string::{String, ToString};

use crate::at::command::PreconditionMask;
use crate::at::commands::cereg::{CeregInfo, CeregQuery};
use crate::at::commands::cfun::CfunSet;
use crate::at::commands::cgact::CgactQuery;
use crate::at::commands::cgdcont::CgdcontSet;
use crate::at::commands::cgpaddr::CgpaddrQuery;
use crate::at::commands::cpin::{CpinQuery, CpinStatus};
use crate::at::commands::eiaapn::EiaapnSet;
use crate::at::commands::gtdns::GtdnsQuery;
use crate::at::commands::gtdualsim::{GtdualsimSet, SimSlot};
use crate::at::commands::gtrndis::GtrndisSet;
use crate::engine::session::{DispatchErr, Session};
use crate::engine::transport::Transport;

pub use recipe::{fm350_default, OnError, OverrideStep, Recipe, Step};
pub use state::{FailureKind, SessionFailed, SessionSkipped, SessionState, SessionUp, SkipReason};

/// CME error code the FM350 returns when `+CGACT=1,1` is issued before
/// `+EIAAPN` has been accepted by the network. Surfaces as a one-shot
/// retry rather than a hard fail.
const CME_EIAAPN_NOT_APPLIED: u16 = 3383;

/// Sleep between `+CEREG?` polls during the registration wait. Matches the
/// shell script's 1s loop period — short enough that the upper bound on
/// "registered → noticed" is a second, long enough that we don't wedge the
/// AT bus with a busy-poll.
pub const CEREG_POLL_INTERVAL: Duration = Duration::from_secs(1);

/// Outcome of `BringupOrchestrator::run` — the terminal `SessionState` the
/// recipe ended in. When the bearer came up, the registration snapshot
/// captured at activation time is on `SessionUp::registered` inside
/// `state`; callers project from there rather than carrying a duplicate
/// here.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BringupOutcome {
    pub state: SessionState,
}

impl BringupOutcome {
    /// True if the recipe ended in `Up`.
    pub fn is_up(&self) -> bool {
        matches!(self.state, SessionState::Up(_))
    }
}

/// Pluggable clock so the registration-wait loop is testable without
/// real wall-clock sleep. The real implementation in
/// [`PlatformClock`] reads from `engine::session::clock_now` and
/// nanosleeps; tests pass `MockClock`.
pub trait BringupClock {
    fn now_ns(&self) -> u64;
    /// Block until `now_ns() >= ns`. Tests usually advance the mock and
    /// return immediately.
    fn sleep_until_ns(&mut self, ns: u64);
}

/// Production clock: monotonic clock + nanosleep. Lives here because this
/// is the only piece of the bringup engine that needs `crate::platform::*`,
/// and isolating it keeps the rest of the orchestrator transport-agnostic
/// for tests.
pub struct PlatformClock;

impl BringupClock for PlatformClock {
    fn now_ns(&self) -> u64 {
        crate::platform::clock_now_ns()
    }

    fn sleep_until_ns(&mut self, ns: u64) {
        // 10 ms nap between checks so a stalled session can't pin a CPU
        // while we wait out the registration deadline.
        use rustix::thread::{nanosleep, Timespec};
        const NAP: Timespec = Timespec {
            tv_sec: 0,
            tv_nsec: 10_000_000,
        };
        while self.now_ns() < ns {
            let _ = nanosleep(&NAP);
        }
    }
}

/// Drives a [`Recipe`] through the state machine.
///
/// Borrowed-not-owned design: the orchestrator takes a `&mut Session<T>`
/// per step rather than owning it, so the same session can be reused by
/// the daemon's URC reader and the post-bringup metrics sweep.
pub struct BringupOrchestrator<'a, C: BringupClock> {
    pub recipe: &'a Recipe,
    pub clock: C,
}

impl<'a, C: BringupClock> BringupOrchestrator<'a, C> {
    pub fn new(recipe: &'a Recipe, clock: C) -> Self {
        Self { recipe, clock }
    }

    /// Run the recipe to completion. Caller hands in a session that has
    /// already been opened against the modem's TTY.
    ///
    /// Discovery / netdev resolution happens in the CLI layer before this
    /// is called; the orchestrator's first state is `CheckingSim`.
    // `state` is the orchestrator's running view of where the recipe is —
    // written for human readability and to back a future status-stream
    // emit (one event per transition). Several arms assign and then return
    // without re-reading; suppress the lint at function scope rather than
    // make the assignments conditional, since clarity is the point.
    #[allow(unused_assignments)]
    pub fn run<T: Transport>(&mut self, session: &mut Session<T>) -> BringupOutcome {
        let mut state = SessionState::CheckingSim;
        let mut sim_recovered_once = false;

        // No CEREG=2 bootstrap here on purpose: enabling URC reporting
        // mid-stream causes the FM350 to emit a `+CEREG:` URC racing the
        // very next response window, surfacing as a `CPIN: Timeout` on
        // an otherwise healthy modem. The short `+CEREG?` query (stat is
        // enough) avoids it; the metrics collector enables n=2 from its
        // own bootstrap step on a separate dispatch sequence.

        for step in &self.recipe.steps {
            match step {
                Step::CheckSim => loop {
                    state = SessionState::CheckingSim;
                    match session.dispatch(&CpinQuery) {
                        Ok(CpinStatus::Ready) => {
                            session.state().set(PreconditionMask::SIM_READY);
                            break;
                        }
                        Ok(CpinStatus::EmptyEuicc)
                            if self.recipe.force_sub1_on_empty_euicc && !sim_recovered_once =>
                        {
                            state = SessionState::RecoveringEuicc;
                            if let Err(e) = self.recover_euicc(session) {
                                return done(state_failed(
                                    FailureKind::Transport,
                                    format!("eUICC recovery failed: {e:?}"),
                                ));
                            }
                            sim_recovered_once = true;
                            // Loop re-enters CheckSim — single CPIN-handler
                            // covers both the initial call and the post-
                            // recovery re-check.
                            continue;
                        }
                        Ok(CpinStatus::EmptyEuicc) if sim_recovered_once => {
                            // SUB1 recovery already ran; if EMPTY_EUICC
                            // persists, neither slot has a usable
                            // SIM/profile. `SimLocked` would misread as
                            // PIN/PUK; `Skipped(NoSim)` would erase the
                            // fact that we did attempt a fallback. Hard
                            // failure with the dedicated kind so NDJSON
                            // and exit-code consumers see the right
                            // category.
                            return done(state_failed(
                                FailureKind::NoUsableSim,
                                "EMPTY_EUICC persisted after SUB1 recovery".to_string(),
                            ));
                        }
                        Ok(CpinStatus::EmptyEuicc) => {
                            return done(SessionState::Skipped(SessionSkipped {
                                reason: SkipReason::EmptyEuiccNoFallback,
                            }));
                        }
                        Ok(CpinStatus::NotInserted) => {
                            return done(SessionState::Skipped(SessionSkipped {
                                reason: SkipReason::NoSim,
                            }));
                        }
                        Ok(other) => {
                            // Lock states + unknown future variants
                            // (CpinStatus is #[non_exhaustive]) treated
                            // alike — safer to refuse than to retry.
                            return done(state_failed(
                                FailureKind::SimLocked,
                                format!("CPIN: {other:?}"),
                            ));
                        }
                        Err(e) => {
                            return done(state_failed(
                                FailureKind::Transport,
                                format!("CPIN dispatch: {e:?}"),
                            ));
                        }
                    }
                },
                Step::ForceSub1 => {
                    // Default recipe routes through CheckSim's recovery
                    // arm; reaching this means an explicit recipe asked
                    // for an unconditional slot flip.
                    state = SessionState::RecoveringEuicc;
                    if let Err(e) = self.recover_euicc(session) {
                        return done(state_failed(
                            FailureKind::Transport,
                            format!("ForceSub1 step failed: {e:?}"),
                        ));
                    }
                }
                Step::CheckExistingPdp { cid } => {
                    state = SessionState::CheckingExistingPdp;
                    match session.dispatch(&CgactQuery) {
                        Ok(info) => {
                            if info.state_for(*cid) == Some(1) {
                                // Fast-path: bearer already up. Mark precondition
                                // and jump straight to net-extraction.
                                session.state().set(PreconditionMask::PDP_ACTIVE);
                                state = SessionState::ExtractingNet;
                                return done(self.extract_net(session, *cid));
                            }
                            // No row matching cid → fall through to slow path.
                        }
                        Err(e) => {
                            // Probe failed. Falling through to the slow
                            // path is the right recovery (we'll re-issue
                            // CGDCONT etc.), but log so a wedged transport
                            // is visible instead of looking like
                            // "no PDP active".
                            crate::log_warn!(
                                target: "bringup",
                                "CGACT? probe failed; taking slow path: {:?}", e
                            );
                        }
                    }
                }
                Step::ConfigurePdp { cid, pdp_type, apn } => {
                    state = SessionState::ConfiguringPdp;
                    let cmd = CgdcontSet {
                        cid: *cid,
                        pdp_type: *pdp_type,
                        apn: apn.as_str(),
                    };
                    if let Err(e) = session.dispatch(&cmd) {
                        return done(state_failed(
                            FailureKind::AtLayer,
                            format!("CGDCONT: {e:?}"),
                        ));
                    }
                }
                Step::SetEiaApn { pdp_type, apn } => {
                    let cmd = EiaapnSet {
                        apn: apn.as_str(),
                        pdp_type: *pdp_type,
                    };
                    match session.dispatch(&cmd) {
                        Ok(()) => {}
                        Err(e) if is_eiaapn_unchanged(&e) => {
                            crate::log_debug!(
                                target: "bringup",
                                "+EIAAPN returned bare ERROR (likely unchanged); continuing"
                            );
                        }
                        Err(e) => {
                            // Real failure: transport drop, CME, or anything
                            // we don't recognise. Surface so the operator
                            // doesn't waste a CGACT 3383 retry chasing it.
                            return done(state_failed(
                                FailureKind::EiaapnNotApplied,
                                format!("+EIAAPN failed: {e:?}"),
                            ));
                        }
                    }
                }
                Step::CycleRadio => {
                    state = SessionState::CyclingRadio;
                    if let Err(e) = self.cycle_radio(session) {
                        return done(state_failed(
                            FailureKind::Transport,
                            format!("CFUN cycle: {e:?}"),
                        ));
                    }
                }
                Step::WaitRegistration { timeout_secs } => {
                    state = SessionState::WaitingRegistration;
                    match self.wait_registration(session, *timeout_secs) {
                        Ok(_info) => {
                            session.state().set(PreconditionMask::REGISTERED);
                        }
                        Err(WaitErr::Timeout) => {
                            return done(state_failed(
                                FailureKind::RegistrationTimeout,
                                format!("CEREG did not register within {timeout_secs}s"),
                            ));
                        }
                        Err(WaitErr::Fatal(e)) => {
                            return done(state_failed(
                                FailureKind::Transport,
                                format!("CEREG poll aborted: {e:?}"),
                            ));
                        }
                    }
                }
                Step::ActivatePdp { cid } => {
                    state = SessionState::ActivatingPdp;
                    if let Err(e) = self.activate_pdp(session, *cid) {
                        return done(e);
                    }
                    session.state().set(PreconditionMask::PDP_ACTIVE);
                }
                Step::EnableRndis { cid } => {
                    if let Err(e) = self.enable_rndis(session, *cid) {
                        return done(e);
                    }
                }
                Step::ExtractNet { cid } => {
                    state = SessionState::ExtractingNet;
                    return done(self.extract_net(session, *cid));
                }
                Step::Raw(step) => {
                    if let Err(e) = self.run_raw_step(session, step) {
                        return done(e);
                    }
                }
            }
        }

        // Recipe consumed without an explicit ExtractNet — shouldn't
        // happen with the default recipe but stay defensive.
        done(state)
    }

    fn recover_euicc<T: Transport>(&mut self, session: &mut Session<T>) -> Result<(), DispatchErr> {
        session.dispatch(&GtdualsimSet {
            slot: SimSlot::Sub1,
        })?;
        // GTDUALSIM is Disruptive — `dispatch` set `needs_reprobe`. The
        // orchestrator owns the recovery, so clear it before the next
        // command, then cycle the radio so the SIM stack rebinds.
        session.clear_reprobe();
        self.cycle_radio(session)
    }

    fn cycle_radio<T: Transport>(&mut self, session: &mut Session<T>) -> Result<(), DispatchErr> {
        session.dispatch(&CfunSet { mode: 4 })?;
        session.clear_reprobe();
        session.dispatch(&CfunSet { mode: 1 })?;
        // CFUN=1 is not Disruptive (per cfun.rs schedule), so nothing
        // to clear via reprobe. Drop REGISTERED + PDP_ACTIVE — the
        // previous attach/data session is gone and downstream gates
        // (CGACT, CGPADDR) must re-prove them. SIM_READY survives a
        // CFUN cycle on the FM350, so it's intentionally kept.
        session
            .state()
            .clear(PreconditionMask::REGISTERED.union(PreconditionMask::PDP_ACTIVE));
        Ok(())
    }

    fn wait_registration<T: Transport>(
        &mut self,
        session: &mut Session<T>,
        timeout_secs: u32,
    ) -> Result<CeregInfo, WaitErr> {
        let deadline_ns = self
            .clock
            .now_ns()
            .saturating_add((timeout_secs as u64) * 1_000_000_000);
        loop {
            match session.dispatch(&CeregQuery) {
                Ok(info) if info.registered() => return Ok(info),
                Ok(_) => {}
                // Tolerate transient post-CFUN settle blips (decode,
                // timeout, precondition gate, malformed CME); escalate
                // anything structural so a closed TTY surfaces fast.
                Err(e) if is_transient_wait_error(&e) => {
                    crate::log_debug!(
                        target: "bringup",
                        "CEREG poll transient error (will retry until deadline): {:?}", e
                    );
                }
                Err(e) => return Err(WaitErr::Fatal(e)),
            }
            if self.clock.now_ns() >= deadline_ns {
                return Err(WaitErr::Timeout);
            }
            let next = self
                .clock
                .now_ns()
                .saturating_add(CEREG_POLL_INTERVAL.as_nanos() as u64);
            self.clock.sleep_until_ns(next.min(deadline_ns));
        }
    }

    fn activate_pdp<T: Transport>(
        &mut self,
        session: &mut Session<T>,
        cid: u8,
    ) -> Result<(), SessionState> {
        let cmd = CgactSet { cid };
        match session.dispatch(&cmd) {
            Ok(()) => Ok(()),
            Err(DispatchErr::Cme(CME_EIAAPN_NOT_APPLIED)) => {
                // One retry: the FM350 sometimes needs a beat for EIAAPN
                // to register before CGACT will succeed.
                crate::log_info!(
                    target: "bringup",
                    "CGACT returned CME 3383 (EIAAPN not applied); retrying once"
                );
                match session.dispatch(&cmd) {
                    Ok(()) => Ok(()),
                    Err(DispatchErr::Cme(CME_EIAAPN_NOT_APPLIED)) => Err(state_failed(
                        FailureKind::EiaapnNotApplied,
                        "CGACT failed twice with CME 3383".to_string(),
                    )),
                    Err(DispatchErr::Cme(code)) => Err(state_failed(
                        FailureKind::PdpActivationFailed,
                        format!("CGACT retry CME {code}"),
                    )),
                    Err(e) => Err(state_failed(
                        classify_dispatch_err(&e),
                        format!("CGACT retry: {e:?}"),
                    )),
                }
            }
            Err(DispatchErr::Cme(code)) => Err(state_failed(
                FailureKind::PdpActivationFailed,
                format!("CGACT CME {code}"),
            )),
            Err(e) => Err(state_failed(
                classify_dispatch_err(&e),
                format!("CGACT: {e:?}"),
            )),
        }
    }

    /// `+GTRNDIS=1,<cid>` — bind the kernel `rndis_host` netdev.
    ///
    /// Some FM350 firmware revisions return bare `ERROR` (or a `CME`)
    /// while still arming the netdev. We log and continue on those —
    /// `ExtractNet` and the post-bringup `ifup`/`network reload` will
    /// surface the real outcome via DHCP. A genuine transport drop
    /// (`Transport`/`Timeout`) is still fatal: the recipe has no way to
    /// keep going if the TTY is gone.
    fn enable_rndis<T: Transport>(
        &mut self,
        session: &mut Session<T>,
        cid: u8,
    ) -> Result<(), SessionState> {
        match session.dispatch(&GtrndisSet { state: 1, cid }) {
            Ok(()) => Ok(()),
            Err(DispatchErr::Error) | Err(DispatchErr::Cme(_)) => {
                crate::log_warn!(
                    target: "bringup",
                    "+GTRNDIS=1,{} rejected; netdev binding may not occur (firmware quirk?)",
                    cid
                );
                Ok(())
            }
            Err(e) => Err(state_failed(
                classify_dispatch_err(&e),
                format!("GTRNDIS: {e:?}"),
            )),
        }
    }

    /// Dispatch one operator-supplied AT line against the modem.
    ///
    /// Honours `step.on_error`: `Abort` propagates as `Failed(AtLayer)`,
    /// `Ignore` logs and continues, `Retry(n)` loops up to `n` times
    /// before falling through to abort. Empty `expect` means "any
    /// successful response is fine"; otherwise the response body must
    /// contain the substring.
    ///
    /// Note: `step.timeout_ms` is currently ignored — the codec uses
    /// `Raw::META.timeout = 30s`. TODO: plumb a per-instance timeout
    /// override through the engine so override DSL configs can pin
    /// shorter or longer budgets.
    fn run_raw_step<T: Transport>(
        &mut self,
        session: &mut Session<T>,
        step: &OverrideStep,
    ) -> Result<(), SessionState> {
        let max_attempts: u32 = match step.on_error {
            OnError::Retry(n) => 1 + n as u32,
            OnError::Abort | OnError::Ignore => 1,
        };
        let mut last_failure: Option<SessionState> = None;
        for attempt in 0..max_attempts {
            let cmd = at_codec::commands::raw::Raw::new(step.body.as_str());
            match session.dispatch(&cmd) {
                Ok(resp) => {
                    // Dispatch success means the session already
                    // consumed the final result code (OK). The Raw
                    // codec strips it before `decode`, so an
                    // `expect=OK` step is satisfied implicitly;
                    // non-OK expects must look at the body lines the
                    // codec did surface.
                    let satisfied = step.expect.is_empty()
                        || step.expect == "OK"
                        || resp.contains(&step.expect);
                    if satisfied {
                        return Ok(());
                    }
                    let detail = format!(
                        "override {:?} response did not contain {:?}",
                        step.body, step.expect
                    );
                    crate::log_warn!(
                        target: "bringup",
                        "override expect-mismatch (attempt {}): {}", attempt + 1, detail
                    );
                    last_failure = Some(state_failed(FailureKind::AtLayer, detail));
                }
                Err(e) => {
                    let detail = format!("override {:?} dispatch: {:?}", step.body, e);
                    crate::log_warn!(
                        target: "bringup",
                        "override dispatch error (attempt {}): {}", attempt + 1, detail
                    );
                    last_failure = Some(state_failed(classify_dispatch_err(&e), detail));
                }
            }
        }
        match (step.on_error, last_failure) {
            (OnError::Ignore, _) => {
                crate::log_info!(
                    target: "bringup",
                    "override {:?} failed after {} attempt(s); on_error=Ignore — continuing recipe",
                    step.body, max_attempts
                );
                Ok(())
            }
            (OnError::Abort | OnError::Retry(_), Some(state)) => Err(state),
            (OnError::Abort | OnError::Retry(_), None) => Ok(()),
        }
    }

    fn extract_net<T: Transport>(&mut self, session: &mut Session<T>, cid: u8) -> SessionState {
        let addrs = match session.dispatch(&CgpaddrQuery { cid }) {
            Ok(a) => a,
            Err(e) => {
                return state_failed(FailureKind::AtLayer, format!("CGPADDR: {e:?}"));
            }
        };
        // Parse the primary address. An empty string here means CGPADDR
        // came back with the field elided (firmware quirk on inactive
        // contexts) — that's a real failure since we just claimed the
        // bearer is up. Same for an unparseable string.
        let addr1 = match IpAddr::from_str(&addrs.addr1) {
            Ok(a) => a,
            Err(_) => {
                return state_failed(
                    FailureKind::AtLayer,
                    format!("CGPADDR returned unparseable addr1={:?}", addrs.addr1),
                );
            }
        };
        // Secondary address is best-effort: dual-stack v6 may come in
        // 16-group dotted-decimal that core::net rejects. Log and drop;
        // the primary v4 path still works.
        let addr2 = match addrs.addr2.as_deref() {
            Some(s) if !s.is_empty() => match Ipv6Addr::from_str(s) {
                Ok(a) => Some(a),
                Err(_) => {
                    crate::log_warn!(
                        target: "bringup",
                        "CGPADDR addr2 not a parseable IPv6 ({:?}); dropping", s
                    );
                    None
                }
            },
            _ => None,
        };
        let dns = match session.dispatch(&GtdnsQuery { cid }) {
            Ok(d) => d.servers,
            Err(e) => {
                // Bearer is up; DNS extraction failure is logged but
                // doesn't downgrade us to Failed — UCI can still be
                // configured with the IP and a default resolver.
                crate::log_warn!(
                    target: "bringup",
                    "GTDNS failed; DNS list will be empty: {:?}", e
                );
                alloc::vec::Vec::new()
            }
        };
        let registered = match session.dispatch(&CeregQuery) {
            Ok(r) => Some(r),
            Err(e) => {
                // Bearer is up. Don't synthesize a fake `stat: 0` — that
                // would show up in NDJSON as `state=up` alongside
                // `stat=0` ("not registered, not searching"), which is
                // contradictory and trips downstream metrics tagging.
                crate::log_warn!(
                    target: "bringup",
                    "post-activation CEREG? failed; registered snapshot omitted: {:?}", e
                );
                None
            }
        };
        SessionState::Up(SessionUp {
            addr1,
            addr2,
            dns,
            netdev: None,
            registered,
        })
    }
}

fn done(state: SessionState) -> BringupOutcome {
    BringupOutcome { state }
}

fn state_failed(kind: FailureKind, detail: String) -> SessionState {
    SessionState::Failed(SessionFailed { kind, detail })
}

#[derive(Debug)]
enum WaitErr {
    /// Polling exhausted the configured budget without registration.
    Timeout,
    /// A non-transient dispatch error broke the poll loop early — the TTY
    /// dropped or some structural invariant failed. Distinct from
    /// `Timeout` so the caller surfaces it as `Transport` rather than
    /// `RegistrationTimeout` (a wedged transport is not the same problem
    /// as a slow network search).
    Fatal(DispatchErr),
}

/// Whether a `DispatchErr` from the registration-poll loop is the kind of
/// transient blip we expect during the post-CFUN settle window. The modem
/// can return malformed responses or briefly stop replying as the SIM
/// stack rebinds; whitelist exactly those, so a closed TTY or a structural
/// bug surfaces fast instead of soaking the full registration budget.
fn is_transient_wait_error(e: &DispatchErr) -> bool {
    matches!(
        e,
        DispatchErr::Decode(_)
            | DispatchErr::Timeout
            | DispatchErr::NotReady { .. }
            | DispatchErr::Quieted { .. }
            | DispatchErr::CmeMalformed
    )
}

/// Whether a `DispatchErr` from `+EIAAPN` is the documented "unchanged
/// value rejected with bare ERROR" case. Some FM350 firmwares short-circuit
/// `+EIAAPN` if the (apn, pdp_type) pair already matches the last attach;
/// that's harmless. Anything else (transport drop, CME, malformed CME) is
/// a real failure.
fn is_eiaapn_unchanged(e: &DispatchErr) -> bool {
    matches!(e, DispatchErr::Error)
}

/// Map the non-CME variants of `DispatchErr` to the right `FailureKind`.
/// The caller handles `Cme(_)` separately (it usually carries
/// command-specific meaning like `EiaapnNotApplied`); this exists so the
/// catch-all arm doesn't lump encode/decode/precondition bugs in with
/// real transport failures.
fn classify_dispatch_err(e: &DispatchErr) -> FailureKind {
    match e {
        // Real I/O: TTY dropped, deadline exceeded.
        DispatchErr::Transport(_) | DispatchErr::Timeout => FailureKind::Transport,
        // Wire / framing / unparseable response: AT-layer.
        DispatchErr::Decode(_)
        | DispatchErr::Encode(_)
        | DispatchErr::Error
        | DispatchErr::CmeMalformed
        | DispatchErr::CmsMalformed
        | DispatchErr::ResponseTooLarge { .. } => FailureKind::AtLayer,
        // Orchestrator or scheduler bug: missing precondition / unflushed
        // reprobe / quiet window. Surface as AtLayer so an operator files
        // it rather than retrying.
        DispatchErr::NotReady { .. } | DispatchErr::NeedsReprobe | DispatchErr::Quieted { .. } => {
            FailureKind::AtLayer
        }
        // Caller is supposed to handle Cme(_) / Cms(_); reach here only on
        // a logic bug. Pick AtLayer for consistency.
        DispatchErr::Cme(_) | DispatchErr::Cms(_) => FailureKind::AtLayer,
    }
}

/// `+CGACT=1,<cid>` setter — kept private to the orchestrator. Public
/// `CgactQuery` lives in `at::commands::cgact`; activation is a sequential
/// setter and the wire form is small enough that we don't need a separate
/// command file for it.
struct CgactSet {
    cid: u8,
}

impl crate::at::command::AtCommand for CgactSet {
    const META: crate::at::command::CommandMeta = crate::at::command::CommandMeta::new(
        "+CGACT",
        crate::at::command::Exclusivity::Sequential,
        Duration::from_secs(150),
        None,
        // Activation requires registration; gating here means the
        // orchestrator's WaitRegistration step is load-bearing rather
        // than just hopeful.
        PreconditionMask::REGISTERED,
    );
    type Response = ();

    fn encode(&self, out: &mut [u8]) -> Result<usize, crate::at::command::EncodeErr> {
        if self.cid == 0 {
            return Err(crate::at::command::EncodeErr::BadArgument);
        }
        let prefix = b"AT+CGACT=1,";
        let cid_len = if self.cid >= 100 {
            3
        } else if self.cid >= 10 {
            2
        } else {
            1
        };
        let need = prefix.len() + cid_len;
        if out.len() < need {
            return Err(crate::at::command::EncodeErr::BufferTooSmall {
                need,
                have: out.len(),
            });
        }
        out[..prefix.len()].copy_from_slice(prefix);
        let mut v = self.cid;
        for i in (0..cid_len).rev() {
            out[prefix.len() + i] = b'0' + (v % 10);
            v /= 10;
        }
        Ok(need)
    }

    fn decode(_: &[u8]) -> Result<(), crate::at::command::DecodeErr> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::at::command::AtCommand;
    use crate::collector::config::SessionConfig;
    use crate::engine::session::Session;
    use crate::engine::transport::{Transport, TransportError};
    use alloc::string::ToString;
    use alloc::vec::Vec;

    /// Test clock that doesn't sleep. The orchestrator advances time itself
    /// between `+CEREG?` polls so the wait loop terminates in finite ticks.
    struct MockClock {
        now: u64,
    }

    impl BringupClock for MockClock {
        fn now_ns(&self) -> u64 {
            self.now
        }
        fn sleep_until_ns(&mut self, ns: u64) {
            // Jump straight to the requested time — the polling loop
            // converges immediately under tests.
            self.now = ns;
        }
    }

    /// Mock transport that replays a scripted sequence of (request_prefix,
    /// response_body) pairs. Each `write_all` advances to the next pair if
    /// the request matches the expected prefix; subsequent `read` calls
    /// drain the response.
    struct MockTransport {
        script: Vec<(Vec<u8>, Vec<u8>)>,
        write_buf: Vec<u8>,
        read_buf: Vec<u8>,
    }

    impl MockTransport {
        fn new(script: Vec<(&'static str, &'static str)>) -> Self {
            Self {
                script: script
                    .into_iter()
                    .map(|(req, resp)| (req.as_bytes().to_vec(), resp.as_bytes().to_vec()))
                    .collect(),
                write_buf: Vec::new(),
                read_buf: Vec::new(),
            }
        }
    }

    impl Transport for MockTransport {
        fn read(&mut self, buf: &mut [u8]) -> Result<usize, TransportError> {
            if self.read_buf.is_empty() {
                return Err(TransportError::WouldBlock);
            }
            let n = buf.len().min(self.read_buf.len());
            buf[..n].copy_from_slice(&self.read_buf[..n]);
            self.read_buf.drain(..n);
            Ok(n)
        }
        fn write_all(&mut self, buf: &[u8]) -> Result<(), TransportError> {
            self.write_buf.extend_from_slice(buf);
            // Lines are terminated by \r — fire when we see one.
            while let Some(pos) = self.write_buf.iter().position(|&b| b == b'\r') {
                let line: Vec<u8> = self.write_buf.drain(..=pos).collect();
                let line_no_cr = &line[..line.len() - 1];
                if self.script.is_empty() {
                    panic!(
                        "unscripted AT line: {:?}",
                        core::str::from_utf8(line_no_cr).unwrap_or("<non-utf8>")
                    );
                }
                let (expected_prefix, response) = self.script.remove(0);
                assert!(
                    line_no_cr.starts_with(&expected_prefix),
                    "expected prefix {:?}, got {:?}",
                    core::str::from_utf8(&expected_prefix).unwrap(),
                    core::str::from_utf8(line_no_cr).unwrap(),
                );
                self.read_buf.extend_from_slice(&response);
            }
            Ok(())
        }
    }

    fn run_with(script: Vec<(&'static str, &'static str)>, cfg: SessionConfig) -> SessionState {
        let _g = crate::engine::session::test_clock::TEST_CLOCK_LOCK.lock();
        crate::engine::session::test_clock::set_ns(0);
        let recipe = recipe::fm350_default(&cfg);
        let transport = MockTransport::new(script);
        let mut session = Session::new(transport);
        let mut orch = BringupOrchestrator::new(&recipe, MockClock { now: 0 });
        orch.run(&mut session).state
    }

    #[test]
    fn happy_path_brings_session_up() {
        let script = alloc::vec![
            ("AT+CPIN?", "+CPIN: READY\r\nOK\r\n"),
            ("AT+CGACT?", "OK\r\n"),
            ("AT+CGDCONT=1,\"IPV4V6\",\"internet\"", "\r\nOK\r\n",),
            ("AT+EIAAPN=\"internet\",3", "\r\nOK\r\n"),
            ("AT+CFUN=4", "\r\nOK\r\n"),
            ("AT+CFUN=1", "\r\nOK\r\n"),
            ("AT+CEREG?", "+CEREG: 2,1,\"01A4\",\"00B7C901\",7\r\nOK\r\n",),
            ("AT+CGACT=1,1", "\r\nOK\r\n"),
            ("AT+GTRNDIS=1,1", "\r\nOK\r\n"),
            ("AT+CGPADDR=1", "+CGPADDR: 1,\"10.0.0.5\"\r\nOK\r\n"),
            ("AT+GTDNS=1", "+GTDNS: 1,\"8.8.8.8\",\"8.8.4.4\"\r\nOK\r\n"),
            ("AT+CEREG?", "+CEREG: 2,1,\"01A4\",\"00B7C901\",7\r\nOK\r\n",),
        ];
        let cfg = SessionConfig {
            apn: "internet".to_string(),
            ..SessionConfig::default()
        };
        let state = run_with(script, cfg);
        match state {
            SessionState::Up(up) => {
                assert_eq!(up.addr1, IpAddr::V4(core::net::Ipv4Addr::new(10, 0, 0, 5)));
                assert_eq!(up.dns, alloc::vec!["8.8.8.8", "8.8.4.4"]);
                assert!(up.registered.as_ref().expect("CEREG snapshot").registered());
            }
            other => panic!("expected Up, got {other:?}"),
        }
    }

    #[test]
    fn fast_path_skips_pdp_setup_when_already_active() {
        let script = alloc::vec![
            ("AT+CPIN?", "+CPIN: READY\r\nOK\r\n"),
            // CGACT? already has cid=1 active — fast-path takes us
            // straight to CGPADDR/GTDNS.
            ("AT+CGACT?", "+CGACT: 1,1\r\nOK\r\n"),
            ("AT+CGPADDR=1", "+CGPADDR: 1,\"10.1.2.3\"\r\nOK\r\n"),
            ("AT+GTDNS=1", "+GTDNS: 1,\"1.1.1.1\"\r\nOK\r\n"),
            ("AT+CEREG?", "+CEREG: 2,5,\"01A4\",\"00B7C901\",7\r\nOK\r\n",),
        ];
        let cfg = SessionConfig {
            apn: "internet".to_string(),
            ..SessionConfig::default()
        };
        let state = run_with(script, cfg);
        match state {
            SessionState::Up(up) => {
                assert_eq!(up.addr1, IpAddr::V4(core::net::Ipv4Addr::new(10, 1, 2, 3)));
                assert_eq!(up.dns, alloc::vec!["1.1.1.1"]);
            }
            other => panic!("expected Up, got {other:?}"),
        }
    }

    #[test]
    fn no_sim_yields_skipped() {
        let script = alloc::vec![("AT+CPIN?", "+CPIN: NOT INSERTED\r\nOK\r\n"),];
        let cfg = SessionConfig::default();
        let state = run_with(script, cfg);
        assert!(matches!(
            state,
            SessionState::Skipped(SessionSkipped {
                reason: SkipReason::NoSim
            })
        ));
    }

    #[test]
    fn empty_euicc_falls_back_to_sub1_and_continues() {
        let script = alloc::vec![
            ("AT+CPIN?", "+CPIN: EMPTY_EUICC\r\nOK\r\n"),
            // Recovery: GTDUALSIM=0 + CFUN cycle.
            ("AT+GTDUALSIM=0", "\r\nOK\r\n"),
            ("AT+CFUN=4", "\r\nOK\r\n"),
            ("AT+CFUN=1", "\r\nOK\r\n"),
            // Re-check CPIN — now READY.
            ("AT+CPIN?", "+CPIN: READY\r\nOK\r\n"),
            ("AT+CGACT?", "OK\r\n"),
            ("AT+CGDCONT=1,\"IPV4V6\",\"internet\"", "\r\nOK\r\n",),
            ("AT+EIAAPN=\"internet\",3", "\r\nOK\r\n"),
            ("AT+CFUN=4", "\r\nOK\r\n"),
            ("AT+CFUN=1", "\r\nOK\r\n"),
            ("AT+CEREG?", "+CEREG: 2,1,\"01A4\",\"00B7C901\",7\r\nOK\r\n",),
            ("AT+CGACT=1,1", "\r\nOK\r\n"),
            ("AT+GTRNDIS=1,1", "\r\nOK\r\n"),
            ("AT+CGPADDR=1", "+CGPADDR: 1,\"10.0.0.5\"\r\nOK\r\n"),
            ("AT+GTDNS=1", "+GTDNS: 1,\"8.8.8.8\"\r\nOK\r\n"),
            ("AT+CEREG?", "+CEREG: 2,1,\"01A4\",\"00B7C901\",7\r\nOK\r\n",),
        ];
        let cfg = SessionConfig {
            apn: "internet".to_string(),
            ..SessionConfig::default()
        };
        let state = run_with(script, cfg);
        assert!(matches!(state, SessionState::Up(_)));
    }

    #[test]
    fn empty_euicc_without_fallback_yields_skipped() {
        let script = alloc::vec![("AT+CPIN?", "+CPIN: EMPTY_EUICC\r\nOK\r\n"),];
        let cfg = SessionConfig {
            force_sub1_on_empty_euicc: false,
            ..SessionConfig::default()
        };
        let state = run_with(script, cfg);
        assert!(matches!(
            state,
            SessionState::Skipped(SessionSkipped {
                reason: SkipReason::EmptyEuiccNoFallback,
            })
        ));
    }

    #[test]
    fn sim_pin_yields_failed_sim_locked() {
        let script = alloc::vec![("AT+CPIN?", "+CPIN: SIM PIN\r\nOK\r\n"),];
        let cfg = SessionConfig::default();
        let state = run_with(script, cfg);
        match state {
            SessionState::Failed(SessionFailed { kind, .. }) => {
                assert_eq!(kind, FailureKind::SimLocked);
            }
            other => panic!("expected Failed(SimLocked), got {other:?}"),
        }
    }

    #[test]
    fn cme_3383_retries_once_then_fails_with_typed_kind() {
        let script = alloc::vec![
            ("AT+CPIN?", "+CPIN: READY\r\nOK\r\n"),
            ("AT+CGACT?", "OK\r\n"),
            ("AT+CGDCONT=1,\"IPV4V6\",\"internet\"", "\r\nOK\r\n",),
            ("AT+EIAAPN=\"internet\",3", "\r\nOK\r\n"),
            ("AT+CFUN=4", "\r\nOK\r\n"),
            ("AT+CFUN=1", "\r\nOK\r\n"),
            ("AT+CEREG?", "+CEREG: 2,1,\"01A4\",\"00B7C901\",7\r\nOK\r\n",),
            ("AT+CGACT=1,1", "\r\n+CME ERROR: 3383\r\n"),
            ("AT+CGACT=1,1", "\r\n+CME ERROR: 3383\r\n"),
        ];
        let cfg = SessionConfig {
            apn: "internet".to_string(),
            ..SessionConfig::default()
        };
        let state = run_with(script, cfg);
        match state {
            SessionState::Failed(SessionFailed { kind, .. }) => {
                assert_eq!(kind, FailureKind::EiaapnNotApplied);
            }
            other => panic!("expected Failed(EiaapnNotApplied), got {other:?}"),
        }
    }

    #[test]
    fn registration_timeout_yields_failed_kind() {
        // CEREG always reports stat=2 (searching). The orchestrator polls
        // until the configured 1-second budget elapses.
        let mut script = alloc::vec![
            ("AT+CPIN?", "+CPIN: READY\r\nOK\r\n"),
            ("AT+CGACT?", "OK\r\n"),
            ("AT+CGDCONT=1,\"IPV4V6\",\"internet\"", "\r\nOK\r\n",),
            ("AT+EIAAPN=\"internet\",3", "\r\nOK\r\n"),
            ("AT+CFUN=4", "\r\nOK\r\n"),
            ("AT+CFUN=1", "\r\nOK\r\n"),
        ];
        // The wait loop will issue CEREG? at t=0 and t=1s before the
        // 1s deadline elapses. Two CEREG? entries cover both.
        for _ in 0..3 {
            script.push(("AT+CEREG?", "+CEREG: 2,2,\"\",\"\",7\r\nOK\r\n"));
        }
        let cfg = SessionConfig {
            apn: "internet".to_string(),
            registration_timeout_secs: 1,
            ..SessionConfig::default()
        };
        let state = run_with(script, cfg);
        match state {
            SessionState::Failed(SessionFailed { kind, .. }) => {
                assert_eq!(kind, FailureKind::RegistrationTimeout);
            }
            other => panic!("expected Failed(RegistrationTimeout), got {other:?}"),
        }
    }

    #[test]
    fn cgact_set_encodes_correctly() {
        // Smoke-test the locally-defined CgactSet so a typo here doesn't
        // wedge the orchestrator silently.
        let mut buf = [0u8; 32];
        let n = CgactSet { cid: 1 }.encode(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"AT+CGACT=1,1");
        let n = CgactSet { cid: 12 }.encode(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"AT+CGACT=1,12");
    }

    #[test]
    fn cme_3383_recovers_after_single_retry() {
        // CGACT=1,1 fails once with 3383, then succeeds — bringup
        // continues to extract_net and ends Up. Pins the success branch
        // of the single-shot retry, which the existing
        // `cme_3383_retries_once_then_fails` only covers via the failure
        // arm.
        let script = alloc::vec![
            ("AT+CPIN?", "+CPIN: READY\r\nOK\r\n"),
            ("AT+CGACT?", "OK\r\n"),
            ("AT+CGDCONT=1,\"IPV4V6\",\"internet\"", "\r\nOK\r\n"),
            ("AT+EIAAPN=\"internet\",3", "\r\nOK\r\n"),
            ("AT+CFUN=4", "\r\nOK\r\n"),
            ("AT+CFUN=1", "\r\nOK\r\n"),
            ("AT+CEREG?", "+CEREG: 2,1,\"01A4\",\"00B7C901\",7\r\nOK\r\n"),
            ("AT+CGACT=1,1", "\r\n+CME ERROR: 3383\r\n"),
            ("AT+CGACT=1,1", "\r\nOK\r\n"),
            ("AT+GTRNDIS=1,1", "\r\nOK\r\n"),
            ("AT+CGPADDR=1", "+CGPADDR: 1,\"10.0.0.5\"\r\nOK\r\n"),
            ("AT+GTDNS=1", "+GTDNS: 1,\"8.8.8.8\"\r\nOK\r\n"),
            ("AT+CEREG?", "+CEREG: 2,1,\"01A4\",\"00B7C901\",7\r\nOK\r\n"),
        ];
        let cfg = SessionConfig {
            apn: "internet".to_string(),
            ..SessionConfig::default()
        };
        assert!(matches!(run_with(script, cfg), SessionState::Up(_)));
    }

    #[test]
    fn cgact_other_cme_yields_pdp_activation_failed() {
        // Any +CME ERROR other than 3383 must not retry — surface
        // immediately as PdpActivationFailed.
        let script = alloc::vec![
            ("AT+CPIN?", "+CPIN: READY\r\nOK\r\n"),
            ("AT+CGACT?", "OK\r\n"),
            ("AT+CGDCONT=1,\"IPV4V6\",\"internet\"", "\r\nOK\r\n"),
            ("AT+EIAAPN=\"internet\",3", "\r\nOK\r\n"),
            ("AT+CFUN=4", "\r\nOK\r\n"),
            ("AT+CFUN=1", "\r\nOK\r\n"),
            ("AT+CEREG?", "+CEREG: 2,1,\"01A4\",\"00B7C901\",7\r\nOK\r\n"),
            ("AT+CGACT=1,1", "\r\n+CME ERROR: 50\r\n"),
        ];
        let cfg = SessionConfig {
            apn: "internet".to_string(),
            ..SessionConfig::default()
        };
        match run_with(script, cfg) {
            SessionState::Failed(SessionFailed { kind, .. }) => {
                assert_eq!(kind, FailureKind::PdpActivationFailed);
            }
            other => panic!("expected Failed(PdpActivationFailed), got {other:?}"),
        }
    }

    #[test]
    fn extract_net_gtdns_failure_yields_up_with_empty_dns() {
        // GTDNS failing after a successful CGACT must NOT downgrade the
        // bearer to Failed — the IP is valid, DNS is best-effort.
        // Script returns bare ERROR for GTDNS so the gtdns codec emits
        // DispatchErr::Error, which extract_net's match arm logs+drops.
        let script = alloc::vec![
            ("AT+CPIN?", "+CPIN: READY\r\nOK\r\n"),
            ("AT+CGACT?", "+CGACT: 1,1\r\nOK\r\n"),
            ("AT+CGPADDR=1", "+CGPADDR: 1,\"10.0.0.5\"\r\nOK\r\n"),
            ("AT+GTDNS=1", "\r\nERROR\r\n"),
            ("AT+CEREG?", "+CEREG: 2,1,\"01A4\",\"00B7C901\",7\r\nOK\r\n"),
        ];
        let cfg = SessionConfig {
            apn: "internet".to_string(),
            ..SessionConfig::default()
        };
        match run_with(script, cfg) {
            SessionState::Up(up) => {
                assert!(up.dns.is_empty());
                assert_eq!(up.addr1, IpAddr::V4(core::net::Ipv4Addr::new(10, 0, 0, 5)));
            }
            other => panic!("expected Up, got {other:?}"),
        }
    }

    #[test]
    fn extract_net_cgpaddr_failure_yields_failed_at_layer() {
        // CGPADDR failing means we can't report an IP — bearer "up" is a
        // lie at that point, so the orchestrator must surface AtLayer.
        let script = alloc::vec![
            ("AT+CPIN?", "+CPIN: READY\r\nOK\r\n"),
            ("AT+CGACT?", "+CGACT: 1,1\r\nOK\r\n"),
            ("AT+CGPADDR=1", "\r\nERROR\r\n"),
        ];
        let cfg = SessionConfig {
            apn: "internet".to_string(),
            ..SessionConfig::default()
        };
        match run_with(script, cfg) {
            SessionState::Failed(SessionFailed { kind, .. }) => {
                assert_eq!(kind, FailureKind::AtLayer);
            }
            other => panic!("expected Failed(AtLayer), got {other:?}"),
        }
    }

    #[test]
    fn gtrndis_error_degrades_gracefully() {
        // FM350 firmware quirk: bare ERROR for +GTRNDIS while still
        // arming the netdev. Recipe must continue to ExtractNet and end
        // Up, not propagate the error.
        let script = alloc::vec![
            ("AT+CPIN?", "+CPIN: READY\r\nOK\r\n"),
            ("AT+CGACT?", "OK\r\n"),
            ("AT+CGDCONT=1,\"IPV4V6\",\"internet\"", "\r\nOK\r\n"),
            ("AT+EIAAPN=\"internet\",3", "\r\nOK\r\n"),
            ("AT+CFUN=4", "\r\nOK\r\n"),
            ("AT+CFUN=1", "\r\nOK\r\n"),
            ("AT+CEREG?", "+CEREG: 2,1,\"01A4\",\"00B7C901\",7\r\nOK\r\n"),
            ("AT+CGACT=1,1", "\r\nOK\r\n"),
            ("AT+GTRNDIS=1,1", "\r\nERROR\r\n"),
            ("AT+CGPADDR=1", "+CGPADDR: 1,\"10.0.0.5\"\r\nOK\r\n"),
            ("AT+GTDNS=1", "+GTDNS: 1,\"8.8.8.8\"\r\nOK\r\n"),
            ("AT+CEREG?", "+CEREG: 2,1,\"01A4\",\"00B7C901\",7\r\nOK\r\n"),
        ];
        let cfg = SessionConfig {
            apn: "internet".to_string(),
            ..SessionConfig::default()
        };
        assert!(matches!(run_with(script, cfg), SessionState::Up(_)));
    }

    #[test]
    fn gtrndis_cme_degrades_gracefully() {
        let script = alloc::vec![
            ("AT+CPIN?", "+CPIN: READY\r\nOK\r\n"),
            ("AT+CGACT?", "OK\r\n"),
            ("AT+CGDCONT=1,\"IPV4V6\",\"internet\"", "\r\nOK\r\n"),
            ("AT+EIAAPN=\"internet\",3", "\r\nOK\r\n"),
            ("AT+CFUN=4", "\r\nOK\r\n"),
            ("AT+CFUN=1", "\r\nOK\r\n"),
            ("AT+CEREG?", "+CEREG: 2,1,\"01A4\",\"00B7C901\",7\r\nOK\r\n"),
            ("AT+CGACT=1,1", "\r\nOK\r\n"),
            ("AT+GTRNDIS=1,1", "\r\n+CME ERROR: 100\r\n"),
            ("AT+CGPADDR=1", "+CGPADDR: 1,\"10.0.0.5\"\r\nOK\r\n"),
            ("AT+GTDNS=1", "+GTDNS: 1,\"8.8.8.8\"\r\nOK\r\n"),
            ("AT+CEREG?", "+CEREG: 2,1,\"01A4\",\"00B7C901\",7\r\nOK\r\n"),
        ];
        let cfg = SessionConfig {
            apn: "internet".to_string(),
            ..SessionConfig::default()
        };
        assert!(matches!(run_with(script, cfg), SessionState::Up(_)));
    }

    fn override_step(body: &str) -> recipe::OverrideStep {
        recipe::OverrideStep {
            body: body.to_string(),
            expect: "OK".to_string(),
            timeout_ms: 30_000,
            on_error: recipe::OnError::Abort,
        }
    }

    fn happy_prefix() -> Vec<(&'static str, &'static str)> {
        // Wire script through CGDCONT (where the pre_pdp hook fires).
        alloc::vec![
            ("AT+CPIN?", "+CPIN: READY\r\nOK\r\n"),
            ("AT+CGACT?", "OK\r\n"),
            ("AT+CGDCONT=1,\"IPV4V6\",\"internet\"", "\r\nOK\r\n"),
        ]
    }

    fn happy_tail() -> Vec<(&'static str, &'static str)> {
        // Wire script from EIAAPN through ExtractNet for the post-override path.
        alloc::vec![
            ("AT+EIAAPN=\"internet\",3", "\r\nOK\r\n"),
            ("AT+CFUN=4", "\r\nOK\r\n"),
            ("AT+CFUN=1", "\r\nOK\r\n"),
            ("AT+CEREG?", "+CEREG: 2,1,\"01A4\",\"00B7C901\",7\r\nOK\r\n"),
            ("AT+CGACT=1,1", "\r\nOK\r\n"),
            ("AT+GTRNDIS=1,1", "\r\nOK\r\n"),
            ("AT+CGPADDR=1", "+CGPADDR: 1,\"10.0.0.5\"\r\nOK\r\n"),
            ("AT+GTDNS=1", "+GTDNS: 1,\"8.8.8.8\"\r\nOK\r\n"),
            ("AT+CEREG?", "+CEREG: 2,1,\"01A4\",\"00B7C901\",7\r\nOK\r\n"),
        ]
    }

    #[test]
    fn raw_override_happy_path() {
        // pre_pdp override fires after CGDCONT and returns OK; recipe
        // continues to Up.
        let mut script = happy_prefix();
        script.push(("AT+CMEE=2", "\r\nOK\r\n"));
        script.extend(happy_tail());
        let cfg = SessionConfig {
            apn: "internet".to_string(),
            overrides: crate::collector::config::SessionOverrides {
                pre_pdp: alloc::vec![override_step("AT+CMEE=2")],
                post_register: alloc::vec::Vec::new(),
            },
            ..SessionConfig::default()
        };
        assert!(matches!(run_with(script, cfg), SessionState::Up(_)));
    }

    #[test]
    fn raw_override_abort_propagates() {
        // pre_pdp override returns ERROR; on_error=Abort surfaces as
        // Failed(AtLayer) and the recipe stops before EIAAPN.
        let mut script = happy_prefix();
        script.push(("AT+EXAMPLE", "\r\nERROR\r\n"));
        let cfg = SessionConfig {
            apn: "internet".to_string(),
            overrides: crate::collector::config::SessionOverrides {
                pre_pdp: alloc::vec![override_step("AT+EXAMPLE")],
                post_register: alloc::vec::Vec::new(),
            },
            ..SessionConfig::default()
        };
        match run_with(script, cfg) {
            SessionState::Failed(SessionFailed { kind, .. }) => {
                assert_eq!(kind, FailureKind::AtLayer);
            }
            other => panic!("expected Failed(AtLayer), got {other:?}"),
        }
    }

    #[test]
    fn raw_override_ignore_continues() {
        // on_error=Ignore: ERROR is logged, recipe continues to Up.
        let mut script = happy_prefix();
        script.push(("AT+EXAMPLE", "\r\nERROR\r\n"));
        script.extend(happy_tail());
        let mut step = override_step("AT+EXAMPLE");
        step.on_error = recipe::OnError::Ignore;
        let cfg = SessionConfig {
            apn: "internet".to_string(),
            overrides: crate::collector::config::SessionOverrides {
                pre_pdp: alloc::vec![step],
                post_register: alloc::vec::Vec::new(),
            },
            ..SessionConfig::default()
        };
        assert!(matches!(run_with(script, cfg), SessionState::Up(_)));
    }

    #[test]
    fn raw_override_retry_succeeds_on_second() {
        // on_error=Retry(1): first attempt ERROR, second attempt OK.
        let mut script = happy_prefix();
        script.push(("AT+EXAMPLE", "\r\nERROR\r\n"));
        script.push(("AT+EXAMPLE", "\r\nOK\r\n"));
        script.extend(happy_tail());
        let mut step = override_step("AT+EXAMPLE");
        step.on_error = recipe::OnError::Retry(1);
        let cfg = SessionConfig {
            apn: "internet".to_string(),
            overrides: crate::collector::config::SessionOverrides {
                pre_pdp: alloc::vec![step],
                post_register: alloc::vec::Vec::new(),
            },
            ..SessionConfig::default()
        };
        assert!(matches!(run_with(script, cfg), SessionState::Up(_)));
    }

    #[test]
    fn extract_net_unparseable_addr1_yields_failed_at_layer() {
        // CGPADDR returns garbage in addr1 — the new IpAddr conversion
        // catches this instead of letting `state=up, addr1=<garbage>`
        // ship.
        let script = alloc::vec![
            ("AT+CPIN?", "+CPIN: READY\r\nOK\r\n"),
            ("AT+CGACT?", "+CGACT: 1,1\r\nOK\r\n"),
            ("AT+CGPADDR=1", "+CGPADDR: 1,\"not-an-ip\"\r\nOK\r\n"),
        ];
        let cfg = SessionConfig {
            apn: "internet".to_string(),
            ..SessionConfig::default()
        };
        match run_with(script, cfg) {
            SessionState::Failed(SessionFailed { kind, .. }) => {
                assert_eq!(kind, FailureKind::AtLayer);
            }
            other => panic!("expected Failed(AtLayer), got {other:?}"),
        }
    }
}
