//! Per-port session: single-slot scheduler that gates command dispatch on
//! quiet windows, post-disruption re-probes, and modem-state preconditions.
//!
//! `dispatch()` returns immediately with `NotReady` / `Quieted` /
//! `NeedsReprobe` if the gate refuses; the caller decides whether to wait
//! and retry. The session also enforces a soft per-command deadline derived
//! from `META.timeout()` to keep a wedged modem from hanging the daemon.

use core::time::Duration;

use thiserror::Error;

use at_codec::command::{
    AtCommand, AtCommandTwoPhase, DecodeErr, EncodeErr, Exclusivity, PreconditionMask, ScheduleHint,
};
use at_codec::parser::{parse_u16, trim_ascii};

use crate::clock::Clock;
use crate::dump::{DumpSink, ErrCtx, ErrKind};
use crate::metrics::Telemetry;
use crate::state::ModemState;
use crate::transport::{Transport, TransportError};
use crate::urc::{DispatchOutcome, UrcHandler, UrcPrefix, UrcRegistry, UrcSink};
use at_codec::urc::TwoLineKind;

/// Cap on the response accumulator: prevents a chatty/wedged modem from
/// growing the per-dispatch buffer without bound on flash-constrained targets.
const MAX_RESPONSE_BYTES: usize = 4096;

#[cfg(any(test, feature = "testing"))]
pub use crate::clock::test_clock;

/// Monotonic instant in nanoseconds since an arbitrary epoch.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct Instant(u64);

impl Instant {
    pub(crate) const fn from_nanos(ns: u64) -> Instant {
        Instant(ns)
    }

    pub fn saturating_add(self, d: Duration) -> Instant {
        Instant(self.0.saturating_add(d.as_nanos() as u64))
    }
}

#[derive(Debug, Error)]
pub enum DispatchErr {
    #[error("preconditions not met: missing bits {missing:?}")]
    NotReady { missing: PreconditionMask },
    #[error("modem in quiet window until {until:?}")]
    Quieted { until: Instant },
    #[error("previous command was disruptive; caller must re-probe before next dispatch")]
    NeedsReprobe,
    #[error("encode failed: {0}")]
    Encode(EncodeErr),
    #[error("decode failed: {0}")]
    Decode(DecodeErr),
    #[error("response timed out")]
    Timeout,
    #[error("transport error: {0}")]
    Transport(TransportError),
    /// Modem returned bare `ERROR` — a 3GPP final result code distinct from
    /// `+CME ERROR: <n>`.
    #[error("modem returned ERROR")]
    Error,
    /// Modem returned `+CME ERROR: <code>` with a parseable numeric code.
    #[error("modem returned +CME ERROR: {0}")]
    Cme(u16),
    /// Modem returned `+CME ERROR:` with a code that could not be parsed
    /// (out of range, non-numeric, missing). Distinguished from `Cme(0)` so
    /// transport-corruption isn't silently mapped to a real code.
    #[error("modem returned +CME ERROR with unparseable code")]
    CmeMalformed,
    /// Modem returned `+CMS ERROR: <code>` (TS 27.005 §3.2.5 — distinct
    /// from `+CME ERROR:`, used by SMS commands).
    #[error("modem returned +CMS ERROR: {0}")]
    Cms(u16),
    /// Modem returned `+CMS ERROR:` with an unparseable code.
    #[error("modem returned +CMS ERROR with unparseable code")]
    CmsMalformed,
    /// Response exceeded `MAX_RESPONSE_BYTES` without a final result code.
    #[error("response exceeded {limit} bytes without a final result code")]
    ResponseTooLarge { limit: usize },
}

/// Per-port AT session.
///
/// Holds the I/O transport plus references to the telemetry sink and clock
/// the engine reads through. Both seam refs are `&'static dyn ...` so the
/// generics stay off `Session<T>` itself — consumers in `cellctl::collector`,
/// `cellctl::cli`, and dependent test helpers don't have to thread extra
/// type params through every signature.
pub struct Session<T: Transport> {
    transport: T,
    telemetry: &'static dyn Telemetry,
    clock: &'static dyn Clock,
    dump_sink: &'static dyn DumpSink,
    urc: UrcRegistry,
    state: ModemState,
    quiet_until: Option<Instant>,
    needs_reprobe: bool,
}

impl<T: Transport> Session<T> {
    /// Construct a session with explicit telemetry and clock seams. Used by
    /// `cellctl` (real platform clock + observe-backed counter sink) and by
    /// tests (TestClock + NoTelemetry, or a recording sink).
    pub fn with_seams(
        transport: T,
        telemetry: &'static dyn Telemetry,
        clock: &'static dyn Clock,
    ) -> Self {
        Self::with_seams_full(transport, telemetry, clock, &crate::NO_DUMP_SINK)
    }

    /// Like `with_seams` but also wires a `DumpSink` for `snapshot_on_error`.
    /// `RecordingTransport` is the per-byte recording seam — this hook only
    /// fires on error paths.
    pub fn with_seams_full(
        transport: T,
        telemetry: &'static dyn Telemetry,
        clock: &'static dyn Clock,
        dump_sink: &'static dyn DumpSink,
    ) -> Self {
        Self {
            transport,
            telemetry,
            clock,
            dump_sink,
            urc: UrcRegistry::new(),
            state: ModemState::new(),
            quiet_until: None,
            needs_reprobe: false,
        }
    }

    /// Register a URC handler. The trailing-colon invariant on `prefix`
    /// is enforced by `UrcPrefix::new` (compile-time when the prefix is a
    /// `const`, startup-time otherwise). Panics if the registry is full
    /// or the prefix is already registered.
    ///
    /// Register at startup, before any `dispatch` runs. The synchronous
    /// engine invokes handlers from the same thread driving `dispatch`;
    /// see `crate::urc` for the contract.
    pub fn register_urc(&mut self, prefix: UrcPrefix, handler: UrcHandler) {
        self.urc.register(prefix, handler);
    }

    /// Install the multi-line URC sink. Receives `Urc` values assembled
    /// from `+CMT:` / `+CDS:` two-line URCs by `at_codec::urc::UrcStream`.
    /// Single-line URCs (`+CMTI:`, `+CUSD:`) continue to flow through
    /// `register_urc` handlers and do NOT reach the sink — the split
    /// keeps line-level parsing and assembled-event consumption distinct.
    pub fn set_urc_sink(&mut self, sink: UrcSink) {
        self.urc.set_sink(sink);
    }

    /// Convenience constructor for tests: wires no-op telemetry and the
    /// process-global `TestClock`. Gated to `test` / `testing` because a
    /// production session needs a real platform clock — there is no safe
    /// default that lets deadlines fire correctly. Production code MUST
    /// build its session through `with_seams`.
    #[cfg(any(test, feature = "testing"))]
    pub fn new(transport: T) -> Self {
        Self::with_seams(transport, &crate::NO_TELEMETRY, &test_clock::TEST_CLOCK)
    }

    pub fn state(&self) -> &ModemState {
        &self.state
    }

    /// Direct transport access — gated to test/`testing` builds so production
    /// code can't bypass the session and desync the response parser.
    #[cfg(any(test, feature = "testing"))]
    pub fn transport_mut(&mut self) -> &mut T {
        &mut self.transport
    }

    pub fn clear_reprobe(&mut self) {
        self.needs_reprobe = false;
    }

    fn now(&self) -> Instant {
        Instant::from_nanos(self.clock.now_ns())
    }

    /// Blocking. The gate may short-circuit with `NotReady` / `Quieted` /
    /// `NeedsReprobe` before any I/O.
    pub fn dispatch<C: AtCommand>(&mut self, cmd: &C) -> Result<C::Response, DispatchErr> {
        // Gates are ordered cheapest-first: reprobe → quiet → precondition.
        if self.needs_reprobe {
            self.telemetry
                .counter("at.dispatch.reprobe_needed", 1, &[("cmd", C::META.name())]);
            return Err(DispatchErr::NeedsReprobe);
        }

        if let Some(until) = self.quiet_until {
            if self.now() < until {
                self.telemetry
                    .counter("at.dispatch.quieted", 1, &[("cmd", C::META.name())]);
                return Err(DispatchErr::Quieted { until });
            }
            self.quiet_until = None;
        }

        let want = C::META.preconditions();
        let have = self.state.snapshot();
        if !have.contains(want) {
            self.telemetry
                .counter("at.dispatch.not_ready", 1, &[("cmd", C::META.name())]);
            return Err(DispatchErr::NotReady {
                missing: want.missing_from(have),
            });
        }

        let exclusivity = match cmd.schedule() {
            ScheduleHint::Inherit => C::META.exclusivity(),
            ScheduleHint::Override(e) => e,
        };

        // Set the reprobe flag *before* I/O for Disruptive commands. The
        // modem may enter the disruptive state mid-write or before the
        // response can be observed; if `round_trip` then fails (Timeout,
        // Transport, ERROR), the caller still sees `NeedsReprobe` on the
        // next dispatch, which is the contract Disruptive exists to express.
        if matches!(exclusivity, Exclusivity::Disruptive) {
            self.needs_reprobe = true;
        }

        let resp = match self.round_trip::<C>(cmd, C::META.timeout()) {
            Ok(r) => r,
            Err(e) => {
                self.emit_error_metric::<C>(&e);
                return Err(e);
            }
        };

        if let Some(d) = C::META.quiet_after() {
            self.quiet_until = Some(self.now().saturating_add(d));
        }

        self.telemetry
            .counter("at.dispatch.ok", 1, &[("cmd", C::META.name())]);
        Ok(resp)
    }

    /// Two-phase dispatch: write header `\r`, wait for `>` prompt, write
    /// body+terminator, then wait for the final result code. Used by
    /// `AT+CMGS=<n>` and friends. Gates, metrics and dump-snapshot
    /// behaviour mirror `dispatch`/`round_trip` so two-phase failures are
    /// equally observable.
    pub fn dispatch_two_phase<C: AtCommandTwoPhase>(
        &mut self,
        cmd: &C,
    ) -> Result<C::Response, DispatchErr> {
        match self.dispatch_two_phase_inner::<C>(cmd) {
            Ok(r) => {
                if let Some(d) = C::META.quiet_after() {
                    self.quiet_until = Some(self.now().saturating_add(d));
                }
                Ok(r)
            }
            Err(e) => {
                self.emit_two_phase_error_metric::<C>(&e);
                Err(e)
            }
        }
    }

    fn dispatch_two_phase_inner<C: AtCommandTwoPhase>(
        &mut self,
        cmd: &C,
    ) -> Result<C::Response, DispatchErr> {
        if self.needs_reprobe {
            self.telemetry
                .counter("at.dispatch.reprobe_needed", 1, &[("cmd", C::META.name())]);
            return Err(DispatchErr::NeedsReprobe);
        }
        if let Some(until) = self.quiet_until {
            if self.now() < until {
                self.telemetry
                    .counter("at.dispatch.quieted", 1, &[("cmd", C::META.name())]);
                return Err(DispatchErr::Quieted { until });
            }
            self.quiet_until = None;
        }
        let want = C::META.preconditions();
        let have = self.state.snapshot();
        if !have.contains(want) {
            self.telemetry
                .counter("at.dispatch.not_ready", 1, &[("cmd", C::META.name())]);
            return Err(DispatchErr::NotReady {
                missing: want.missing_from(have),
            });
        }

        let mut tx = [0u8; 256];
        let n = cmd.encode_header(&mut tx).map_err(DispatchErr::Encode)?;
        if n + 1 > tx.len() {
            return Err(DispatchErr::Encode(EncodeErr::BufferTooSmall {
                need: n + 1,
                have: tx.len(),
            }));
        }
        tx[n] = b'\r';
        self.transport
            .write_all(&tx[..n + 1])
            .map_err(DispatchErr::Transport)?;

        // Phase 1: wait for `>` prompt, but also accumulate bytes so that
        // an early `ERROR` / `+CME ERROR` / `+CMS ERROR` (the modem
        // refused `AT+CMGS=<n>` outright and never issued the prompt) is
        // surfaced as the matching `DispatchErr` rather than a Timeout.
        let deadline = self.now().saturating_add(C::META.timeout());
        let mut chunk = [0u8; 64];
        let mut rx = alloc::vec::Vec::with_capacity(256);
        // URC delivery is independent of command framing — `+CMTI:` /
        // `+CMT:` can arrive between the `AT+CMGS=<n>` write and the `>`
        // prompt. Dispatch any complete URC lines before the phase-1/2
        // buffer reset below so they don't vanish silently.
        let mut urc_cursor: usize = 0;
        let mut prompt_seen = false;
        while !prompt_seen {
            if self.now() >= deadline {
                self.dump_sink.snapshot_on_error(ErrCtx::new(
                    ErrKind::Timeout,
                    C::META.name(),
                    &rx,
                ));
                return Err(DispatchErr::Timeout);
            }
            let got = match self.transport.read(&mut chunk) {
                Ok(n) => n,
                Err(TransportError::WouldBlock) => continue,
                Err(other) => return Err(DispatchErr::Transport(other)),
            };
            if got == 0 {
                return Err(DispatchErr::Transport(TransportError::Closed));
            }
            if rx.len() + got > MAX_RESPONSE_BYTES {
                self.dump_sink.snapshot_on_error(ErrCtx::new(
                    ErrKind::Overflow,
                    C::META.name(),
                    &rx,
                ));
                return Err(DispatchErr::ResponseTooLarge {
                    limit: MAX_RESPONSE_BYTES,
                });
            }
            rx.extend_from_slice(&chunk[..got]);
            urc_cursor = dispatch_urc_lines(&mut self.urc, self.telemetry, &rx, urc_cursor);
            if let Some(end) = final_result_code(&rx) {
                match end.kind {
                    FinalKind::Error => return Err(DispatchErr::Error),
                    FinalKind::Cme(c) => return Err(DispatchErr::Cme(c)),
                    FinalKind::CmeMalformed => return Err(DispatchErr::CmeMalformed),
                    FinalKind::Cms(c) => return Err(DispatchErr::Cms(c)),
                    FinalKind::CmsMalformed => return Err(DispatchErr::CmsMalformed),
                    // `OK` before the prompt is unexpected for two-phase
                    // commands; treat it like ERROR so the caller doesn't
                    // get stuck waiting for `>`.
                    FinalKind::Ok => return Err(DispatchErr::Error),
                }
            }
            if rx.contains(&b'>') {
                prompt_seen = true;
            }
        }

        // Phase 2 setup: discard already-dispatched URC bytes and the
        // prompt character itself, but keep:
        //   - any partial URC line between the last dispatch and the `>`
        //     (e.g. `\r\n+CMTI: "ME",5` whose closing `\r\n` lands in a
        //     post-prompt read), and
        //   - any bytes that arrived *after* the `>` in the same read
        //     (rare, but the modem can interleave URCs flush with the
        //     prompt; truncating them is a silent loss class).
        // The phase-2 loop will then dispatch URCs from this preserved
        // window once the trailing newline arrives, and `final_result_code`
        // only matches complete newline-terminated lines so a URC body
        // can't false-positive an OK/ERROR.
        let prompt_pos = rx[urc_cursor..].iter().position(|&b| b == b'>');
        if let Some(rel) = prompt_pos {
            // `rel` is the offset of `>` within `rx[urc_cursor..]`. Drop
            // the already-dispatched prefix first, then the `>` itself —
            // remaining bytes (partial URC line plus anything that
            // arrived after the prompt) survive into phase 2.
            rx.drain(..urc_cursor);
            rx.remove(rel);
        } else {
            // No `>` in the window. We've already exited the loop on
            // `prompt_seen`, so this branch can only fire if the prompt
            // sat at exactly `urc_cursor - 1` — already dispatched away.
            // Drop the dispatched prefix so phase 2 starts clean.
            rx.drain(..urc_cursor);
        }
        urc_cursor = 0;
        let body = cmd.body_with_terminator();
        self.transport
            .write_all(&body)
            .map_err(DispatchErr::Transport)?;

        loop {
            if self.now() >= deadline {
                self.dump_sink.snapshot_on_error(ErrCtx::new(
                    ErrKind::Timeout,
                    C::META.name(),
                    &rx,
                ));
                return Err(DispatchErr::Timeout);
            }
            let got = match self.transport.read(&mut chunk) {
                Ok(n) => n,
                Err(TransportError::WouldBlock) => continue,
                Err(other) => return Err(DispatchErr::Transport(other)),
            };
            if got == 0 {
                return Err(DispatchErr::Transport(TransportError::Closed));
            }
            if rx.len() + got > MAX_RESPONSE_BYTES {
                self.dump_sink.snapshot_on_error(ErrCtx::new(
                    ErrKind::Overflow,
                    C::META.name(),
                    &rx,
                ));
                return Err(DispatchErr::ResponseTooLarge {
                    limit: MAX_RESPONSE_BYTES,
                });
            }
            rx.extend_from_slice(&chunk[..got]);
            urc_cursor = dispatch_urc_lines(&mut self.urc, self.telemetry, &rx, urc_cursor);
            if let Some(end) = final_result_code(&rx) {
                let body = &rx[..end.start];
                match end.kind {
                    FinalKind::Ok => {
                        self.telemetry
                            .counter("at.dispatch.ok", 1, &[("cmd", C::META.name())]);
                        return C::decode_final(body).map_err(|e| {
                            self.dump_sink.snapshot_on_error(ErrCtx::decode(
                                C::META.name(),
                                &rx,
                                e,
                            ));
                            DispatchErr::Decode(e)
                        });
                    }
                    FinalKind::Error => return Err(DispatchErr::Error),
                    FinalKind::Cme(c) => return Err(DispatchErr::Cme(c)),
                    FinalKind::CmeMalformed => return Err(DispatchErr::CmeMalformed),
                    FinalKind::Cms(c) => return Err(DispatchErr::Cms(c)),
                    FinalKind::CmsMalformed => return Err(DispatchErr::CmsMalformed),
                }
            }
        }
    }

    fn emit_two_phase_error_metric<C: AtCommandTwoPhase>(&self, err: &DispatchErr) {
        let kind = match err {
            DispatchErr::NotReady { .. }
            | DispatchErr::Quieted { .. }
            | DispatchErr::NeedsReprobe => return,
            DispatchErr::Encode(_) => "encode",
            DispatchErr::Decode(_) => "decode",
            DispatchErr::Timeout => "timeout",
            DispatchErr::Transport(_) => "transport",
            DispatchErr::Error => "error",
            DispatchErr::Cme(_) => "cme",
            DispatchErr::CmeMalformed => "cme_malformed",
            DispatchErr::Cms(_) => "cms",
            DispatchErr::CmsMalformed => "cms_malformed",
            DispatchErr::ResponseTooLarge { .. } => "response_too_large",
        };
        self.telemetry.counter(
            "at.dispatch.err",
            1,
            &[("cmd", C::META.name()), ("kind", kind)],
        );
    }

    fn round_trip<C: AtCommand>(
        &mut self,
        cmd: &C,
        timeout: Duration,
    ) -> Result<C::Response, DispatchErr> {
        let mut tx = [0u8; 256];
        let n = cmd.encode(&mut tx).map_err(DispatchErr::Encode)?;
        if n + 1 > tx.len() {
            return Err(DispatchErr::Encode(EncodeErr::BufferTooSmall {
                need: n + 1,
                have: tx.len(),
            }));
        }
        tx[n] = b'\r';
        self.transport
            .write_all(&tx[..n + 1])
            .map_err(DispatchErr::Transport)?;

        let deadline = self.now().saturating_add(timeout);
        let mut rx = alloc::vec::Vec::with_capacity(256);
        let mut chunk = [0u8; 128];
        // Index up to which we've already dispatched URC handlers for the
        // completed lines in `rx`. Advances as new `\n`-terminated lines
        // appear. Per-line scan cost amortises across reads.
        let mut urc_cursor: usize = 0;
        loop {
            if self.now() >= deadline {
                self.dump_sink.snapshot_on_error(ErrCtx::new(
                    ErrKind::Timeout,
                    C::META.name(),
                    &rx,
                ));
                return Err(DispatchErr::Timeout);
            }
            let got = match self.transport.read(&mut chunk) {
                Ok(n) => n,
                // `WouldBlock` is "no data yet", not "deadline elapsed". Loop
                // back to the top so the deadline check is the sole authority
                // on Timeout. Real transports either block internally or
                // advance some external clock; spinning here is the transport's
                // contract violation, not the session's.
                Err(TransportError::WouldBlock) => continue,
                Err(other) => return Err(DispatchErr::Transport(other)),
            };
            if got == 0 {
                return Err(DispatchErr::Transport(TransportError::Closed));
            }
            if rx.len() + got > MAX_RESPONSE_BYTES {
                self.dump_sink.snapshot_on_error(ErrCtx::new(
                    ErrKind::Overflow,
                    C::META.name(),
                    &rx,
                ));
                return Err(DispatchErr::ResponseTooLarge {
                    limit: MAX_RESPONSE_BYTES,
                });
            }
            rx.extend_from_slice(&chunk[..got]);
            // Dispatch any URC handlers for newly completed lines. Lines
            // that don't match a registered URC are left in `rx` for the
            // codec's body parser to handle (today's codecs already skip
            // unknown info-line noise via `first_line_with_prefix`).
            urc_cursor = dispatch_urc_lines(&mut self.urc, self.telemetry, &rx, urc_cursor);
            if let Some(end) = final_result_code(&rx) {
                let body = &rx[..end.start];
                match end.kind {
                    FinalKind::Ok => {
                        return C::decode(body).map_err(|e| {
                            self.dump_sink.snapshot_on_error(ErrCtx::decode(
                                C::META.name(),
                                &rx,
                                e,
                            ));
                            DispatchErr::Decode(e)
                        });
                    }
                    FinalKind::Error => return Err(DispatchErr::Error),
                    FinalKind::Cme(code) => return Err(DispatchErr::Cme(code)),
                    FinalKind::CmeMalformed => return Err(DispatchErr::CmeMalformed),
                    FinalKind::Cms(code) => return Err(DispatchErr::Cms(code)),
                    FinalKind::CmsMalformed => return Err(DispatchErr::CmsMalformed),
                }
            }
        }
    }

    /// Read from the transport with no command in flight, dispatching URC
    /// handlers (and the multi-line sink) for any complete lines that
    /// arrive before `max_duration` elapses.
    ///
    /// Returns `Ok(())` on deadline expiry. Does NOT emit `at.dispatch.*`
    /// metrics — passive draining is not a dispatch — but `at.urc.*`
    /// counters fired by the URC layer are unaffected. Errors emit
    /// `at.passive_drain.err{kind}` and a dump snapshot so a wedged TTY
    /// is observable.
    ///
    /// Buffer accounting: since no command is in flight, consumed bytes
    /// (those before the URC cursor) are dropped between iterations so a
    /// long drain window doesn't trip `MAX_RESPONSE_BYTES`. Bytes that
    /// belong to a partial in-progress line are retained for the next
    /// read.
    pub fn passive_drain(&mut self, max_duration: Duration) -> Result<(), DispatchErr> {
        match self.passive_drain_inner(max_duration) {
            Ok(()) => Ok(()),
            Err((err, rx)) => {
                let kind = passive_drain_err_kind(&err);
                self.telemetry
                    .counter("at.passive_drain.err", 1, &[("kind", kind)]);
                let dump_kind = match &err {
                    DispatchErr::ResponseTooLarge { .. } => Some(ErrKind::Overflow),
                    DispatchErr::Transport(_) => Some(ErrKind::Transport),
                    _ => None,
                };
                if let Some(k) = dump_kind {
                    self.dump_sink
                        .snapshot_on_error(ErrCtx::new(k, "passive_drain", &rx));
                }
                Err(err)
            }
        }
    }

    fn passive_drain_inner(
        &mut self,
        max_duration: Duration,
    ) -> Result<(), (DispatchErr, alloc::vec::Vec<u8>)> {
        let deadline = self.now().saturating_add(max_duration);
        let mut rx = alloc::vec::Vec::with_capacity(256);
        let mut chunk = [0u8; 128];
        let mut urc_cursor: usize = 0;
        while self.now() < deadline {
            let got = match self.transport.read(&mut chunk) {
                Ok(n) => n,
                // `WouldBlock` semantics match `round_trip`: deadline alone
                // governs termination, the transport is responsible for not
                // pinning a CPU between reads.
                Err(TransportError::WouldBlock) => continue,
                Err(other) => return Err((DispatchErr::Transport(other), rx)),
            };
            if got == 0 {
                return Err((DispatchErr::Transport(TransportError::Closed), rx));
            }
            // Drop already-consumed prefix to keep `rx` bounded across
            // potentially long drain windows. The cursor resets to zero
            // because the indices it tracked are now relative to the new
            // `rx` head.
            if urc_cursor > 0 {
                rx.drain(..urc_cursor);
                urc_cursor = 0;
            }
            if rx.len() + got > MAX_RESPONSE_BYTES {
                return Err((
                    DispatchErr::ResponseTooLarge {
                        limit: MAX_RESPONSE_BYTES,
                    },
                    rx,
                ));
            }
            rx.extend_from_slice(&chunk[..got]);
            urc_cursor = dispatch_urc_lines(&mut self.urc, self.telemetry, &rx, urc_cursor);
        }
        Ok(())
    }

    fn emit_error_metric<C: AtCommand>(&self, err: &DispatchErr) {
        let kind = match err {
            DispatchErr::NotReady { .. }
            | DispatchErr::Quieted { .. }
            | DispatchErr::NeedsReprobe => {
                return;
            }
            DispatchErr::Encode(_) => "encode",
            DispatchErr::Decode(_) => "decode",
            DispatchErr::Timeout => "timeout",
            DispatchErr::Transport(_) => "transport",
            DispatchErr::Error => "error",
            DispatchErr::Cme(_) => "cme",
            DispatchErr::CmeMalformed => "cme_malformed",
            DispatchErr::Cms(_) => "cms",
            DispatchErr::CmsMalformed => "cms_malformed",
            DispatchErr::ResponseTooLarge { .. } => "response_too_large",
        };
        self.telemetry.counter(
            "at.dispatch.err",
            1,
            &[("cmd", C::META.name()), ("kind", kind)],
        );
    }
}

#[derive(Copy, Clone, Debug)]
struct FinalMatch {
    start: usize,
    kind: FinalKind,
}

#[derive(Copy, Clone, Debug)]
enum FinalKind {
    Ok,
    Error,
    Cme(u16),
    CmeMalformed,
    Cms(u16),
    CmsMalformed,
}

/// Dispatch URC handlers for any complete (`\n`-terminated) line in `buf`
/// at or after `cursor`. Returns the new cursor — the byte after the
/// last `\n` that was scanned. Lines that look like URCs (start with `+`)
/// but don't match a registered prefix increment `at.urc.unmatched` so a
/// firmware bump emitting a new URC class is observable instead of silent.
/// Mid-stream `+CMT:` / `+CDS:` reassembly failures (hex-shaped but
/// malformed continuation) increment `at.urc.assembly_failed{kind}` so the
/// silently-lost PDU is observable instead of vanishing.
fn dispatch_urc_lines(
    urc: &mut UrcRegistry,
    telemetry: &dyn Telemetry,
    buf: &[u8],
    cursor: usize,
) -> usize {
    if urc.is_empty() {
        // Fast path: nothing to dispatch. Still advance the cursor past
        // completed lines so we don't re-scan them on subsequent reads.
        return advance_past_completed_lines(buf, cursor);
    }
    let mut start = cursor;
    while start < buf.len() {
        let nl = match buf[start..].iter().position(|&b| b == b'\n') {
            Some(p) => start + p,
            None => break,
        };
        let raw = &buf[start..nl];
        let line = trim_ascii(raw);
        if !line.is_empty() {
            match urc.dispatch_line(line) {
                DispatchOutcome::Matched => {}
                DispatchOutcome::AssemblyFailed(kind) => {
                    telemetry.counter(
                        "at.urc.assembly_failed",
                        1,
                        &[("kind", assembly_failed_kind_tag(kind))],
                    );
                }
                DispatchOutcome::ParseFailed(kind) => {
                    telemetry.counter("at.urc.parse_err", 1, &[("kind", kind.as_tag())]);
                }
                DispatchOutcome::NotMatched => {
                    if line.first() == Some(&b'+') {
                        telemetry.counter(
                            "at.urc.unmatched",
                            1,
                            &[("prefix", unmatched_urc_prefix_tag(line))],
                        );
                    }
                }
            }
        }
        start = nl + 1;
    }
    start
}

const fn assembly_failed_kind_tag(kind: TwoLineKind) -> &'static str {
    kind.as_tag()
}

const fn passive_drain_err_kind(err: &DispatchErr) -> &'static str {
    match err {
        DispatchErr::Transport(_) => "transport",
        DispatchErr::ResponseTooLarge { .. } => "response_too_large",
        // Other variants are not produced by `passive_drain`'s code path
        // today (no command, no deadline-error path that surfaces via
        // `DispatchErr::Timeout`). They map to a generic kind so a future
        // refactor that introduces them stays observable.
        _ => "other",
    }
}

/// Borrow a tag value from the URC line covering the `+PREFIX:` portion
/// (or the first 16 bytes if no colon is found). Falls back to `"?"` if
/// the bytes are not valid UTF-8 — non-actionable but distinguishable
/// from a missing tag.
fn unmatched_urc_prefix_tag(line: &[u8]) -> &str {
    const MAX: usize = 16;
    let end = line
        .iter()
        .position(|&b| b == b':')
        .unwrap_or(line.len())
        .min(MAX);
    core::str::from_utf8(&line[..end]).unwrap_or("?")
}

fn advance_past_completed_lines(buf: &[u8], cursor: usize) -> usize {
    let mut start = cursor;
    while start < buf.len() {
        match buf[start..].iter().position(|&b| b == b'\n') {
            Some(p) => start += p + 1,
            None => break,
        }
    }
    start
}

/// Find the start index of the first final result code in `buf`. Each
/// candidate must occupy a complete, newline-terminated line — preceded by
/// a `\n` or buffer start, and followed by `\n` — so URC payloads that
/// happen to contain `OK` as a substring don't false-match. A trailing
/// candidate without `\n` returns `None` so the reader keeps reading.
fn final_result_code(buf: &[u8]) -> Option<FinalMatch> {
    let mut cursor = 0;
    while cursor <= buf.len() {
        let nl = buf[cursor..]
            .iter()
            .position(|&b| b == b'\n')
            .map(|p| cursor + p);
        let end = nl.unwrap_or(buf.len());
        let raw = &buf[cursor..end];
        let line = trim_ascii(raw);
        // Only treat a match as a final result code if we've seen the
        // line's terminator (its `\n`); otherwise the line might still be
        // growing and would change classification on the next read.
        if nl.is_some() {
            if line == b"OK" {
                return Some(FinalMatch {
                    start: cursor,
                    kind: FinalKind::Ok,
                });
            }
            if line == b"ERROR" {
                return Some(FinalMatch {
                    start: cursor,
                    kind: FinalKind::Error,
                });
            }
            if let Some(rest) = line.strip_prefix(b"+CME ERROR:") {
                let kind = match parse_u16(trim_ascii(rest)) {
                    Ok(code) => FinalKind::Cme(code),
                    Err(_) => FinalKind::CmeMalformed,
                };
                return Some(FinalMatch {
                    start: cursor,
                    kind,
                });
            }
            if let Some(rest) = line.strip_prefix(b"+CMS ERROR:") {
                let kind = match parse_u16(trim_ascii(rest)) {
                    Ok(code) => FinalKind::Cms(code),
                    Err(_) => FinalKind::CmsMalformed,
                };
                return Some(FinalMatch {
                    start: cursor,
                    kind,
                });
            }
        }
        match nl {
            Some(p) => cursor = p + 1,
            None => break,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn final_result_code_finds_ok() {
        let buf = b"+CSQ: 1,2\r\nOK\r\n";
        let m = final_result_code(buf).unwrap();
        assert!(matches!(m.kind, FinalKind::Ok));
        assert_eq!(&buf[..m.start], b"+CSQ: 1,2\r\n");
    }

    #[test]
    fn final_result_code_finds_error() {
        let buf = b"\r\nERROR\r\n";
        assert!(matches!(
            final_result_code(buf).unwrap().kind,
            FinalKind::Error
        ));
    }

    #[test]
    fn final_result_code_finds_cme() {
        let buf = b"\r\n+CME ERROR: 13\r\n";
        match final_result_code(buf).unwrap().kind {
            FinalKind::Cme(13) => {}
            other => panic!("expected Cme(13), got {other:?}"),
        }
    }

    #[test]
    fn final_result_code_cme_malformed() {
        let buf = b"\r\n+CME ERROR: oops\r\n";
        assert!(matches!(
            final_result_code(buf).unwrap().kind,
            FinalKind::CmeMalformed
        ));
    }

    #[test]
    fn final_result_code_incomplete_returns_none() {
        // No terminating newline yet — reader should keep reading.
        assert!(final_result_code(b"OK").is_none());
        assert!(final_result_code(b"+CME ERROR:").is_none());
    }

    #[test]
    fn final_result_code_ignores_substring_match() {
        // A URC body that happens to contain "OK" mid-line must not match.
        let buf = b"+VENDOR: STATUS=OK_FLAG\r\n+CSQ: 1,2\r\nOK\r\n";
        let m = final_result_code(buf).unwrap();
        assert!(matches!(m.kind, FinalKind::Ok));
        // The match must point at the literal "OK" line — not at the
        // "OK_FLAG" substring inside the URC.
        assert_eq!(&buf[m.start..m.start + 2], b"OK");
        assert_eq!(m.start, b"+VENDOR: STATUS=OK_FLAG\r\n+CSQ: 1,2\r\n".len());
    }
}
