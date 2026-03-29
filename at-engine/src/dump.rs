//! Dump-sink seam for recording AT traffic and capturing context on error.
//!
//! The engine never owns a file or socket — it tees bytes into a `DumpSink`
//! the host installed (via `Session::with_seams_full` or
//! `RecordingTransport`). The host decides how to persist or rotate.
//!
//! Two contracts:
//! - `record(dir, bytes)` — happy path, called per-direction per-chunk by
//!   `RecordingTransport`. Implementations should be cheap (e.g. write into
//!   a ring; defer formatting to the exporter).
//! - `snapshot_on_error(ctx)` — fired from the engine when an error
//!   surfaces (DecodeErr, timeout, response-too-large). Carries the most
//!   recent buffered window so the host can dump triage context.

use alloc::vec::Vec;

use at_codec::command::DecodeErr;

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Direction {
    /// Modem → host.
    Rx,
    /// Host → modem.
    Tx,
}

impl Direction {
    pub fn as_char(self) -> char {
        match self {
            Direction::Rx => 'R',
            Direction::Tx => 'T',
        }
    }
}

/// What kind of error triggered the snapshot. Carried verbatim into the
/// dump file so post-mortem triage can grep by class.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ErrKind {
    /// Codec rejected the response body.
    Decode,
    /// Per-command deadline elapsed.
    Timeout,
    /// Response accumulator hit `MAX_RESPONSE_BYTES` without a final
    /// result code.
    Overflow,
    /// Transport error (TTY hangup, modem unplug, signal flood) that
    /// terminated a read loop without a final result code.
    Transport,
}

/// Buffered window the engine hands to `snapshot_on_error`. Borrows the
/// engine's accumulator — the sink must copy if it wants to retain.
///
/// `#[non_exhaustive]` so adding optional triage fields (deadline elapsed
/// micros, retry count, …) later is not a breaking change for downstream
/// `DumpSink` impls.
#[non_exhaustive]
pub struct ErrCtx<'a> {
    pub kind: ErrKind,
    /// Name of the command that was in-flight (e.g. `"+CSQ"`).
    pub cmd: &'static str,
    /// Bytes accumulated by the engine for this round-trip up to the point
    /// of failure. Length is bounded by `MAX_RESPONSE_BYTES`.
    pub buffered: &'a [u8],
    /// Specific decode error variant, populated when `kind == Decode`.
    /// `None` for `Timeout` / `Overflow`. Saves triage from re-running
    /// the decoder against `buffered` to find out why it rejected.
    pub decode_err: Option<DecodeErr>,
}

impl<'a> ErrCtx<'a> {
    /// Construct an `ErrCtx` for non-decode failures (`Timeout`,
    /// `Overflow`). The decode-specific slot is left `None`.
    pub fn new(kind: ErrKind, cmd: &'static str, buffered: &'a [u8]) -> Self {
        Self {
            kind,
            cmd,
            buffered,
            decode_err: None,
        }
    }

    /// Construct an `ErrCtx` for a decode failure carrying the specific
    /// `DecodeErr` variant.
    pub fn decode(cmd: &'static str, buffered: &'a [u8], err: DecodeErr) -> Self {
        Self {
            kind: ErrKind::Decode,
            cmd,
            buffered,
            decode_err: Some(err),
        }
    }
}

pub trait DumpSink {
    fn record(&self, dir: Direction, bytes: &[u8]);
    fn snapshot_on_error(&self, ctx: ErrCtx<'_>);
}

#[derive(Copy, Clone, Debug, Default)]
pub struct NoDumpSink;

impl DumpSink for NoDumpSink {
    fn record(&self, _dir: Direction, _bytes: &[u8]) {}
    fn snapshot_on_error(&self, _ctx: ErrCtx<'_>) {}
}

pub static NO_DUMP_SINK: NoDumpSink = NoDumpSink;

/// Owned dump frame: a captured byte slice plus its direction. Used
/// by `RecordingTransport`/`ReplayTransport` and by tests/host tooling
/// that retain a recorded stream in memory.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OwnedFrame {
    pub dir: Direction,
    pub bytes: Vec<u8>,
}

// --- Hex codec for the on-disk dump format -----------------------------------
//
// Lives here so the read side (`cellctl dump`) and the write side
// (`cellctl capture`) reach for the same implementation; an accidental
// asymmetry between encode and decode would silently corrupt every fixture.

/// Lower-case hex encoding without separators. Unconditional.
pub fn hex_encode(bytes: &[u8]) -> alloc::string::String {
    let mut out = alloc::string::String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(hex_nibble(b >> 4));
        out.push(hex_nibble(b & 0xf));
    }
    out
}

fn hex_nibble(n: u8) -> char {
    // Callers always pass `b >> 4` or `b & 0xf`, both 0..=15. Surface
    // programmer error here rather than emit a `?` that would silently
    // corrupt every recorded fixture.
    match n {
        0..=9 => (b'0' + n) as char,
        10..=15 => (b'a' + (n - 10)) as char,
        _ => unreachable!("hex_nibble called with n={n} > 15"),
    }
}

/// Decode lower- or upper-case hex (no separators). Returns `None` on odd
/// length or any non-hex byte — both are recording-corruption signals that
/// the caller must surface, not silently skip.
pub fn hex_decode(hex: &[u8]) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    let mut i = 0;
    while i < hex.len() {
        let hi = nibble_from_hex(hex[i])?;
        let lo = nibble_from_hex(hex[i + 1])?;
        out.push((hi << 4) | lo);
        i += 2;
    }
    Some(out)
}

fn nibble_from_hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod hex_tests {
    use super::*;

    #[test]
    fn round_trip() {
        let bytes = b"hello\xff\x00world";
        assert_eq!(
            hex_decode(hex_encode(bytes).as_bytes()),
            Some(bytes.to_vec())
        );
    }

    #[test]
    fn rejects_odd_length() {
        assert_eq!(hex_decode(b"abc"), None);
    }

    #[test]
    fn rejects_non_hex() {
        assert_eq!(hex_decode(b"zz"), None);
    }

    #[test]
    fn encode_is_lowercase_no_separators() {
        assert_eq!(hex_encode(b"ATE0\r"), "415445300d");
    }

    #[test]
    fn decode_accepts_uppercase() {
        assert_eq!(hex_decode(b"AB"), Some(alloc::vec![0xAB]));
    }
}
