//! AT command trait + scheduling metadata consumed by the engine.
//!
//! Each command exposes a `const META: CommandMeta` (static info) and an
//! optional `fn schedule(&self) -> ScheduleHint` (per-instance override).
//! The engine reads both before dispatching.

use core::time::Duration;

use thiserror::Error;

#[derive(Copy, Clone, Debug, Eq, PartialEq, Error)]
pub enum EncodeErr {
    #[error("output buffer too small: need {need} bytes, have {have}")]
    BufferTooSmall { need: usize, have: usize },
    #[error("argument out of range for command")]
    BadArgument,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, Error)]
pub enum DecodeErr {
    #[error("response did not match expected shape")]
    Malformed,
    #[error("response prefix did not match command name")]
    WrongPrefix,
    #[error("numeric field could not be parsed")]
    BadNumber,
}

/// Two-phase AT command. The modem replies with `>` after the request
/// header, the host then writes the body terminated with `^Z` (0x1A) and
/// reads the final response. Used by `AT+CMGS=<n>` and friends; the
/// engine drives this through `Session::dispatch_two_phase`.
pub trait AtCommandTwoPhase {
    const META: CommandMeta;
    type Response;

    /// Encode the request header (e.g. `AT+CMGS=23`) into `out`. Caller
    /// appends `\r`; do not include it here.
    fn encode_header(&self, out: &mut [u8]) -> Result<usize, EncodeErr>;

    /// Body bytes followed by the terminator the modem expects. For CMGS
    /// the terminator is `0x1A` (^Z); aborting an in-progress submit uses
    /// `0x1B` (ESC) but we don't model that path in v1.
    fn body_with_terminator(&self) -> alloc::vec::Vec<u8>;

    fn decode_final(input: &[u8]) -> Result<Self::Response, DecodeErr>;
}

/// One AT command (one request shape — `+CFUN=<mode>` and `+CFUN?` are
/// separate `AtCommand` impls because their responses differ).
pub trait AtCommand {
    /// Static metadata. Held as a `const` so the scheduler can read `name`,
    /// `timeout`, etc. without instantiating the command.
    const META: CommandMeta;

    type Response;

    /// Per-instance schedule override. `Inherit` means use `META.exclusivity()`;
    /// `Override` lets a command escalate based on a runtime field value.
    fn schedule(&self) -> ScheduleHint {
        ScheduleHint::Inherit
    }

    /// Encode the AT line into `out`. Caller appends `\r`; do not include it
    /// here. Returns the number of bytes written.
    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr>;

    /// Parse the response body — the slice between the request and the final
    /// result code (`OK` / `ERROR` / `+CME ERROR`). The engine only calls
    /// `decode` on the `OK` path. URC lines may be present in the body and
    /// must be skipped by the codec.
    fn decode(input: &[u8]) -> Result<Self::Response, DecodeErr>;
}

#[derive(Clone, Copy, Debug)]
pub struct CommandMeta {
    name: &'static str,
    exclusivity: Exclusivity,
    timeout: Duration,
    quiet_after: Option<Duration>,
    preconditions: PreconditionMask,
}

impl CommandMeta {
    /// Const constructor that validates load-bearing invariants at
    /// compile-time (when called from a `const META: CommandMeta = ...`
    /// position): non-empty name, non-zero timeout, and `quiet_after` either
    /// `None` or `Some(non-zero)` so that `None` is the unique "no quiet
    /// window" representation.
    pub const fn new(
        name: &'static str,
        exclusivity: Exclusivity,
        timeout: Duration,
        quiet_after: Option<Duration>,
        preconditions: PreconditionMask,
    ) -> Self {
        assert!(!name.is_empty(), "AT command name must not be empty");
        assert!(
            timeout.as_nanos() > 0,
            "AT command timeout must be greater than zero"
        );
        if let Some(d) = quiet_after {
            assert!(
                !d.is_zero(),
                "quiet_after must be None or Some(non-zero); use None to mean 'no quiet window'"
            );
        }
        Self {
            name,
            exclusivity,
            timeout,
            quiet_after,
            preconditions,
        }
    }

    /// e.g. "+CFUN".
    pub const fn name(&self) -> &'static str {
        self.name
    }

    pub const fn exclusivity(&self) -> Exclusivity {
        self.exclusivity
    }

    /// Soft per-command timeout, enforced by the session as a deadline
    /// across the read loop. (Hard process-level limits / retry policy live
    /// at a higher layer.)
    pub const fn timeout(&self) -> Duration {
        self.timeout
    }

    /// If `Some`, dispatch is blocked for this duration after a successful
    /// completion. Applies to all subsequent commands on this port, not just
    /// the same command — the modem is "quiet", not the command.
    pub const fn quiet_after(&self) -> Option<Duration> {
        self.quiet_after
    }

    pub const fn preconditions(&self) -> PreconditionMask {
        self.preconditions
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Exclusivity {
    /// Pure read; semantically interleavable with other Concurrent commands.
    Concurrent,
    /// Owns the bus while running; next command may dispatch immediately
    /// after completion.
    Sequential,
    /// Modem may stop responding to AT mid-operation. The session forces a
    /// re-probe (via `Session::clear_reprobe`) before any subsequent
    /// dispatch, even if this dispatch itself failed — the modem may already
    /// have entered the disruptive state before the failure was observed.
    Disruptive,
}

#[derive(Clone, Copy, Debug)]
pub enum ScheduleHint {
    Inherit,
    Override(Exclusivity),
}

/// Bitset over the modem-state flags the scheduler tracks for preconditions.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PreconditionMask(u8);

impl PreconditionMask {
    pub const NONE: PreconditionMask = PreconditionMask(0);
    pub const SIM_READY: PreconditionMask = PreconditionMask(1 << 0);
    pub const REGISTERED: PreconditionMask = PreconditionMask(1 << 1);
    pub const PDP_ACTIVE: PreconditionMask = PreconditionMask(1 << 2);

    const ALL_KNOWN: u8 = 0b0000_0111;

    pub const fn bits(self) -> u8 {
        self.0
    }

    /// Construct from raw bits, masking off any unknown flag positions so a
    /// stray write to `ModemState`'s atomic can never surface as a phantom
    /// precondition flag.
    pub const fn from_bits(bits: u8) -> Self {
        PreconditionMask(bits & Self::ALL_KNOWN)
    }

    pub const fn contains(self, other: PreconditionMask) -> bool {
        (self.0 & other.0) == other.0
    }

    pub const fn missing_from(self, state: PreconditionMask) -> PreconditionMask {
        PreconditionMask(self.0 & !state.0)
    }

    pub const fn union(self, other: PreconditionMask) -> PreconditionMask {
        PreconditionMask(self.0 | other.0)
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_from_table() {
        let want = PreconditionMask::SIM_READY.union(PreconditionMask::REGISTERED);

        let have = PreconditionMask::NONE;
        assert_eq!(want.missing_from(have), want);

        let have = PreconditionMask::SIM_READY;
        assert_eq!(want.missing_from(have), PreconditionMask::REGISTERED);

        let have = want;
        assert!(want.missing_from(have).is_empty());

        let have = want.union(PreconditionMask::PDP_ACTIVE);
        assert!(want.missing_from(have).is_empty());
    }

    #[test]
    fn contains_basic() {
        let s = PreconditionMask::SIM_READY.union(PreconditionMask::REGISTERED);
        assert!(s.contains(PreconditionMask::SIM_READY));
        assert!(s.contains(PreconditionMask::REGISTERED));
        assert!(!s.contains(PreconditionMask::PDP_ACTIVE));
        assert!(s.contains(PreconditionMask::NONE));
    }

    #[test]
    fn from_bits_masks_unknown() {
        // High bits beyond ALL_KNOWN must not bleed into the mask.
        let m = PreconditionMask::from_bits(0xFF);
        assert_eq!(m.bits(), PreconditionMask::ALL_KNOWN);
    }
}
