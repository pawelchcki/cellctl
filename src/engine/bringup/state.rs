//! Public state types for the data session.
//!
//! `SessionState` is the queryable state surface for `cellctl status`; the
//! orchestrator transitions between variants as the recipe makes progress.
//!
//! ## Spec mapping
//!
//! What this module calls a "session" is the umbrella that 3GPP TS 24.301
//! calls a **PDN connection** in EPS (4G; PDN connectivity procedure in
//! §6.5.1) and TS 23.501 calls a **PDU session** in 5G. We use `session`
//! because the type spans the umbrella — registration + default bearer +
//! IP + APN — not just one layer. A reader grepping for either spec term
//! should land here.
//!
//! Note: `engine::Session<T>` (in `engine/session.rs`) is the AT *control
//! channel* — one logical I/O session to the modem. It is unrelated to the
//! data plane modelled here. The control-channel type is referenced
//! qualified (`engine::Session<T>`) wherever both appear together.

use alloc::string::String;
use alloc::vec::Vec;
use core::net::{IpAddr, Ipv6Addr};

use serde::Serialize;

use crate::at::commands::cereg::CeregInfo;

/// Where the session currently is in the bringup state machine.
///
/// Pub so `cellctl status --modem=X` can render the current state without
/// re-running the recipe. `#[non_exhaustive]` keeps JSON consumers
/// forward-compatible — new variants will be added as the orchestrator
/// learns more states (e.g. `Detaching`).
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
#[non_exhaustive]
pub enum SessionState {
    /// No bringup attempt has run yet.
    #[default]
    Idle,
    DiscoveringDevice,
    CheckingSim,
    /// `+GTDUALSIM=0` issued; awaiting recheck.
    RecoveringEuicc,
    CheckingExistingPdp,
    ConfiguringPdp,
    CyclingRadio,
    WaitingRegistration,
    ActivatingPdp,
    ExtractingNet,
    Up(SessionUp),
    /// Bearer dropped; reconciler will retry shortly.
    Reconciling,
    /// Recipe ran to completion but a prerequisite was absent (e.g. no
    /// SIM, USB port not enumerated). Not an error — just nothing to do.
    Skipped(SessionSkipped),
    /// Recipe failed. `kind` distinguishes transient (timeout, CME) from
    /// permanent (SIM locked, hardware fault) so callers can pick the
    /// right exit code.
    Failed(SessionFailed),
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct SessionUp {
    /// Primary address from `+CGPADDR=<cid>`. Parsed at the orchestrator
    /// boundary; an unparseable address surfaces as `Failed(AtLayer)`
    /// rather than landing here as a string of garbage.
    pub addr1: IpAddr,
    /// Secondary address when the context is dual-stack — always IPv6.
    /// `None` if the modem returned a single-address context, or if the
    /// secondary field couldn't be parsed (some FM350 firmwares emit IPv6
    /// in 16-group dotted-decimal form, which `core::net` doesn't accept;
    /// the bearer is still up, so we degrade gracefully rather than fail).
    pub addr2: Option<Ipv6Addr>,
    /// DNS resolvers reported by `+GTDNS`. Wire form preserved as `String`
    /// because the FM350 emits both v4 and v6 expanded forms; downstream
    /// resolver config is happy with either.
    pub dns: Vec<String>,
    /// Resolved RNDIS/ECM netdev (e.g. `wwan0`). `None` when discovery was
    /// skipped (`--tty=` form) or the sibling netdev wasn't found — the
    /// bearer is still up but downstream UCI wiring will need to pick the
    /// netdev itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub netdev: Option<String>,
    /// EPS registration snapshot at the moment the bearer came up.
    /// `None` when the post-activation `+CEREG?` failed — the bearer is
    /// up, but we don't have a fresh registration view to attach.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub registered: Option<CeregInfo>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct SessionSkipped {
    pub reason: SkipReason,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum SkipReason {
    /// USB port did not enumerate within the wait window — modem probably
    /// hasn't finished probing yet. Distinct from `FailureKind::UsbResolve`
    /// (port present but the AT TTY descriptor is missing or sysfs is
    /// broken), which is permanent.
    UsbNotPresent,
    /// `+CPIN?` returned `NOT INSERTED`.
    NoSim,
    /// `+CPIN?` returned `EMPTY_EUICC` and the recipe is configured not
    /// to fall back to SUB1 (`force_sub1_on_empty_euicc = false`).
    EmptyEuiccNoFallback,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct SessionFailed {
    pub kind: FailureKind,
    /// Short, human-readable diagnostic. Don't grep this — the `kind`
    /// is the load-bearing field for callers; `detail` is for operators
    /// staring at logs.
    pub detail: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum FailureKind {
    /// `+CPIN?` returned a lock state cellctl can't recover from
    /// (`SIM PIN`, `SIM PUK`, `PH-NET PIN`, …). Permanent.
    SimLocked,
    /// SUB1 fallback was attempted (`force_sub1_on_empty_euicc`) and
    /// `+CPIN?` still reported `EMPTY_EUICC` — neither slot has a
    /// usable SIM/profile. Distinct from `SimLocked` (PIN/PUK state on
    /// a present SIM) and from `SkipReason::NoSim` (which represents the
    /// "tray empty, didn't bother trying" case before any recovery).
    NoUsableSim,
    /// Polling `+CEREG?` did not reach `stat ∈ {1, 5}` within the
    /// configured `registration_timeout_secs`. Transient.
    RegistrationTimeout,
    /// `+CGACT=1,1` returned `+CME ERROR: 3383` — initial-attach APN
    /// hint not applied. Transient on first attempt; usually fires when
    /// the modem hasn't accepted `+EIAAPN` yet. Recipe retries once.
    EiaapnNotApplied,
    /// `+CGACT=1,1` returned a different `+CME ERROR` we don't recognise.
    /// Transient — surfaces the raw code in `detail`.
    PdpActivationFailed,
    /// Per-step transport failure (timeout, dropped TTY, EAGAIN forever).
    Transport,
    /// Some other AT-layer error (decode, malformed response, address
    /// the orchestrator couldn't parse into an `IpAddr`). Transient.
    AtLayer,
    /// USB / sysfs IO error during pre-bringup discovery — modem may be
    /// present but the kernel surface for talking to it is broken (errno
    /// from open/readdir on `/sys/bus/usb/devices`). Permanent on the
    /// affected host; surface separately from `UsbNotPresent` (which is
    /// "modem isn't enumerated yet, retry later").
    UsbResolve,
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;
    use core::net::Ipv4Addr;

    #[test]
    fn default_is_idle() {
        assert_eq!(SessionState::default(), SessionState::Idle);
    }

    #[test]
    fn up_serializes_with_state_tag() {
        let s = SessionState::Up(SessionUp {
            addr1: IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)),
            addr2: None,
            dns: alloc::vec!["8.8.8.8".to_string()],
            netdev: Some("wwan0".to_string()),
            registered: Some(CeregInfo {
                n: 2,
                stat: 1,
                tac: Some(0x01A4),
                cell_id: Some(0x00B7C901),
                act: Some(7),
            }),
        });
        let j = serde_json::to_string(&s).unwrap();
        // The `state` discriminator is what `cellctl status --json`
        // consumers pattern-match on; `up` is the snake_case form.
        assert!(j.contains("\"state\":\"up\""));
        assert!(j.contains("\"addr1\":\"10.0.0.5\""));
    }

    #[test]
    fn up_omits_absent_optional_fields() {
        let s = SessionState::Up(SessionUp {
            addr1: IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)),
            addr2: None,
            dns: alloc::vec::Vec::new(),
            netdev: None,
            registered: None,
        });
        let j = serde_json::to_string(&s).unwrap();
        assert!(!j.contains("netdev"), "netdev should be skipped: {j}");
        assert!(
            !j.contains("registered"),
            "registered should be skipped: {j}"
        );
    }

    #[test]
    fn skipped_kinds_round_trip() {
        let s = SessionState::Skipped(SessionSkipped {
            reason: SkipReason::EmptyEuiccNoFallback,
        });
        let j = serde_json::to_string(&s).unwrap();
        assert!(j.contains("\"state\":\"skipped\""));
        assert!(j.contains("\"reason\":\"empty_euicc_no_fallback\""));
    }
}
