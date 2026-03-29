//! Unsolicited Result Code (URC) registry + per-line classification.
//!
//! 27.007 modems can deliver a URC line (e.g. `+CEREG: 1\r\n`) at any byte
//! boundary in the AT stream — including mid-multi-line response. Each
//! `Session` carries a `UrcRegistry` of `(prefix, handler)` pairs; whenever
//! the response accumulator advances past a completed line whose prefix
//! matches a registered URC, the handler runs synchronously with the
//! post-prefix body bytes.
//!
//! Handlers are `fn(&[u8])` (NOT `Fn`/`FnMut`) — no captures, no `dyn`, no
//! per-delivery alloc. They run on whatever thread is driving
//! `Session::dispatch`; today that's the caller thread (synchronous engine).
//! Required behaviour: parse → push to a queue → return. Slow handlers stall
//! the AT loop.
//!
//! `final_result_code` detection lives in `Session::round_trip`; URC
//! dispatch is additive and does not classify `OK` / `+CME ERROR:` lines.

use heapless::Vec;

use at_codec::urc::{FeedOutcome, SingleLineKind, TwoLineKind, Urc, UrcStream};

/// Maximum number of URC handlers a session will accept. `register` panics
/// past this; bumping it is cheap (it only sizes a `heapless::Vec`).
pub const MAX_URC_HANDLERS: usize = 32;

pub type UrcHandler = fn(&[u8]);

/// Sink invoked for two-line URCs (`+CMT:` / `+CDS:`) that the engine
/// assembles via `at_codec::urc::UrcStream`. Like `UrcHandler`, this is
/// `fn` (no captures, no `dyn`) so URC dispatch stays alloc-free on the
/// hot path.
///
/// Single-line URCs (`+CMTI:` / `+CUSD:`) are routed through the prefix
/// handler table — the sink only fires for events that needed multi-line
/// reassembly. The host installs the sink before any AT I/O begins.
pub type UrcSink = fn(&Urc);

/// 27.007 URC prefix — non-empty bytes ending in `b':'`.
///
/// The trailing colon makes prefix-matching unambiguous between commands
/// that share a name root (`+CGACT` vs `+CGACTRDP`). Constructed via the
/// `const fn` `new`, which panics on violation — when the prefix is a
/// literal placed in a `const` binding, the violation surfaces at compile
/// time; otherwise it surfaces at startup before any AT I/O begins.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct UrcPrefix(&'static [u8]);

impl UrcPrefix {
    /// `bytes` MUST be non-empty and end in `b':'`.
    pub const fn new(bytes: &'static [u8]) -> Self {
        assert!(!bytes.is_empty(), "URC prefix must not be empty");
        assert!(
            bytes[bytes.len() - 1] == b':',
            "URC prefix must end in ':' (e.g. b\"+CEREG:\")"
        );
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &'static [u8] {
        self.0
    }
}

/// Outcome of a single dispatch attempt — self-documenting at call sites.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DispatchOutcome {
    /// Line was consumed by a handler, by the URC sink, or as a two-line
    /// opener / continuation. Caller should not classify it further.
    Matched,
    /// No handler / stream rule applied. Caller decides whether to record
    /// `at.urc.unmatched` based on whether the line looks URC-shaped.
    NotMatched,
    /// A two-line URC was mid-assembly when a hex-shaped continuation
    /// arrived malformed; pending state has been cleared and the PDU is
    /// lost. Caller should record telemetry so the silent loss surfaces.
    AssemblyFailed(TwoLineKind),
    /// A single-line URC's prefix matched (`+CMTI:` / `+CUSD:`) but its
    /// body failed to parse. Distinct from `NotMatched` so the loss is
    /// observable rather than collapsed into "unknown vendor URC".
    ParseFailed(SingleLineKind),
}

/// Register-once-at-startup table of URC prefixes and their handlers.
///
/// `register` panics if the table is full or if a prefix is registered
/// twice — both are programmer errors caught the first time the binary
/// boots, never in production steady state.
///
/// The registry also owns the `UrcStream` used to reassemble two-line
/// URCs (`+CMT:` / `+CDS:`). When a sink is installed via `set_sink`,
/// fully-assembled `Urc` events are delivered to it. Single-line URCs
/// (`+CMTI:`, `+CUSD:`) are still routed through the prefix-handler
/// table; they bypass the stream entirely. This split mirrors the
/// implementation seam — handlers are pure byte parsers, the sink
/// receives already-decoded `Urc` values.
#[derive(Default)]
pub struct UrcRegistry {
    handlers: Vec<(UrcPrefix, UrcHandler), MAX_URC_HANDLERS>,
    stream: UrcStream,
    sink: Option<UrcSink>,
}

impl UrcRegistry {
    pub const fn new() -> Self {
        Self {
            handlers: Vec::new(),
            stream: UrcStream::new(),
            sink: None,
        }
    }

    /// Register a handler for `prefix`. Panics if the registry is full
    /// or if the prefix was already registered (silent shadowing on
    /// duplicate would mask a wiring bug).
    pub fn register(&mut self, prefix: UrcPrefix, handler: UrcHandler) {
        if self.handlers.iter().any(|(p, _)| *p == prefix) {
            panic!("URC registry duplicate prefix");
        }
        if self.handlers.push((prefix, handler)).is_err() {
            panic!("URC registry full (MAX_URC_HANDLERS reached)");
        }
    }

    /// Install the multi-line URC sink. Panics on a second call —
    /// silently overwriting would mask a wiring bug just as a duplicate
    /// `register` would, and the registry already enforces "loud on
    /// duplicate" for handlers.
    pub fn set_sink(&mut self, sink: UrcSink) {
        if self.sink.is_some() {
            panic!("URC registry duplicate sink");
        }
        self.sink = Some(sink);
    }

    /// Per-line dispatch: tries the prefix-handler table first, then feeds
    /// the line through `UrcStream` for two-line reassembly. A line that
    /// opens a `+CMT:` / `+CDS:` sequence (or that completes one) returns
    /// `Matched` so the caller's "unmatched URC prefix" telemetry stays
    /// quiet for those well-known shapes.
    pub fn dispatch_line(&mut self, line: &[u8]) -> DispatchOutcome {
        for (prefix, handler) in &self.handlers {
            if line.starts_with(prefix.as_bytes()) {
                handler(&line[prefix.as_bytes().len()..]);
                return DispatchOutcome::Matched;
            }
        }
        match self.stream.feed(line) {
            FeedOutcome::Complete(urc) => {
                if let Some(sink) = self.sink {
                    sink(&urc);
                }
                DispatchOutcome::Matched
            }
            FeedOutcome::Opened => DispatchOutcome::Matched,
            FeedOutcome::Dropped(kind) => DispatchOutcome::AssemblyFailed(kind),
            FeedOutcome::ParseFailed(kind) => DispatchOutcome::ParseFailed(kind),
            FeedOutcome::Idle => DispatchOutcome::NotMatched,
        }
    }

    /// `true` when there is no work to do for an incoming line: no
    /// handlers, no sink, and no two-line URC mid-assembly.
    pub fn is_empty(&self) -> bool {
        self.handlers.is_empty() && self.sink.is_none() && !self.stream.is_pending()
    }

    pub fn len(&self) -> usize {
        self.handlers.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::sync::atomic::{AtomicUsize, Ordering};

    fn other_handler(_body: &[u8]) {}

    // Per-test static counters: `UrcHandler` is `fn(&[u8])` (no captures),
    // and the parallel test runner makes one shared counter race.

    static ROUTES_CALLS: AtomicUsize = AtomicUsize::new(0);
    fn routes_handler(_body: &[u8]) {
        ROUTES_CALLS.fetch_add(1, Ordering::SeqCst);
    }

    static UNRELATED_CALLS: AtomicUsize = AtomicUsize::new(0);
    fn unrelated_handler(_body: &[u8]) {
        UNRELATED_CALLS.fetch_add(1, Ordering::SeqCst);
    }

    #[test]
    fn dispatch_routes_matching_prefix() {
        let mut r = UrcRegistry::new();
        r.register(UrcPrefix::new(b"+CEREG:"), routes_handler);
        assert_eq!(
            r.dispatch_line(b"+CEREG: 1,\"012F\",\"01A2B3C4\",7"),
            DispatchOutcome::Matched
        );
        assert_eq!(ROUTES_CALLS.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn dispatch_returns_not_matched_for_unregistered_prefix() {
        let mut r = UrcRegistry::new();
        assert_eq!(
            r.dispatch_line(b"+OTHER: data"),
            DispatchOutcome::NotMatched
        );
    }

    #[test]
    fn unrelated_lines_are_not_dispatched() {
        let mut r = UrcRegistry::new();
        r.register(UrcPrefix::new(b"+CEREG:"), unrelated_handler);
        // `+CEREGFOO` must not match `+CEREG:` — that's the point of the
        // mandatory trailing colon.
        assert_eq!(
            r.dispatch_line(b"+CEREGFOO: data"),
            DispatchOutcome::NotMatched
        );
        assert_eq!(UNRELATED_CALLS.load(Ordering::SeqCst), 0);
    }

    #[test]
    #[should_panic(expected = "URC prefix must end in ':'")]
    fn prefix_without_colon_panics() {
        let _ = UrcPrefix::new(b"+CEREG");
    }

    #[test]
    #[should_panic(expected = "URC prefix must not be empty")]
    fn empty_prefix_panics() {
        let _ = UrcPrefix::new(b"");
    }

    #[test]
    #[should_panic(expected = "URC registry duplicate prefix")]
    fn duplicate_registration_panics() {
        let mut r = UrcRegistry::new();
        r.register(UrcPrefix::new(b"+CEREG:"), other_handler);
        r.register(UrcPrefix::new(b"+CEREG:"), other_handler);
    }

    #[test]
    fn dispatch_surfaces_assembly_failed_on_malformed_continuation() {
        let mut r = UrcRegistry::new();
        // Open a pending CDS, then feed an odd-length hex line so
        // `UrcStream` clears pending without producing a URC.
        assert_eq!(r.dispatch_line(b"+CDS: 25"), DispatchOutcome::Matched);
        match r.dispatch_line(b"ABC") {
            DispatchOutcome::AssemblyFailed(TwoLineKind::Cds) => {}
            other => panic!("expected AssemblyFailed(Cds), got {other:?}"),
        }
    }

    fn noop_sink(_: &Urc) {}

    #[test]
    #[should_panic(expected = "URC registry duplicate sink")]
    fn duplicate_sink_install_panics() {
        let mut r = UrcRegistry::new();
        r.set_sink(noop_sink);
        r.set_sink(noop_sink);
    }

    #[test]
    fn dispatch_surfaces_parse_failed_for_malformed_single_line_urc() {
        // No prefix handler installed — the registry's stream sees the
        // malformed `+CUSD:` and must surface ParseFailed rather than
        // collapsing into NotMatched (which would tag it as an
        // unknown-vendor URC and lose the operator's parse-error signal).
        let mut r = UrcRegistry::new();
        match r.dispatch_line(b"+CUSD: 0,\"4142\"") {
            DispatchOutcome::ParseFailed(SingleLineKind::Cusd) => {}
            other => panic!("expected ParseFailed(Cusd), got {other:?}"),
        }
    }
}
