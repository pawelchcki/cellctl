//! `Transport` that replays a pre-recorded sequence of `OwnedFrame`s
//! into the engine.
//!
//! Gated behind the non-default `replay` feature so release builds don't
//! compile the replay machinery. This module operates on in-memory
//! frames only; the on-disk dump format
//! (`<unix_micros>\t<dir>\t<hex_payload>\n`) is parsed by the host-side
//! tool in `cellctl::cli::dump`. Replay tests construct `OwnedFrame`s
//! directly — no parsing required at this layer.

use alloc::vec::Vec;

use crate::dump::{Direction, OwnedFrame};
use crate::transport::{Transport, TransportError};

/// In-memory replay over a queue of frames. `Tx` frames are matched against
/// host writes (mismatch → `ReplayError::Mismatch`); `Rx` frames are
/// surfaced through `Transport::read` in order.
///
/// The `Transport` trait can only return `TransportError`, so the typed
/// reason for a `Closed` is stashed in `first_error`; harnesses MUST call
/// `take_error()` after a failure to retrieve it. `ReplayError` is
/// `#[must_use]` so a `let _ = …` ignore at least produces a clippy warning.
pub struct ReplayTransport {
    frames: Vec<OwnedFrame>,
    state: ReplayState,
    /// First typed error recorded since construction (or since the last
    /// `take_error`). Subsequent errors are downstream fallout (engine
    /// retries after a `Mismatch` typically hit `Exhausted`); the first one
    /// is the load-bearing diagnostic.
    first_error: Option<ReplayError>,
    /// Count of typed errors that arrived after the first slot was filled.
    /// A non-zero value means the recording has further desyncs past the
    /// load-bearing one.
    suppressed_errors: usize,
}

/// Mid-replay state. Splits "we're between frames" from "we've started
/// streaming an RX frame but the reader hasn't drained it yet" — the two
/// are distinct, and the previous `cursor + rx_inflight` pair could in
/// principle express the impossible "draining RX from a TX frame" combo.
enum ReplayState {
    /// Cursor points at the next frame to surface (or past the end).
    BetweenFrames { cursor: usize },
    /// Currently streaming the RX frame at `cursor`; `remaining` holds
    /// the unread suffix of that frame's bytes.
    DrainingRx { cursor: usize, remaining: Vec<u8> },
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[must_use = "ReplayError carries the typed reason for a Transport::Closed and must be inspected"]
pub enum ReplayError {
    /// The host wrote bytes that didn't match the next recorded TX frame.
    Mismatch { expected: Vec<u8>, actual: Vec<u8> },
    /// The frame stream is exhausted but the host kept reading or writing.
    Exhausted,
    /// Engine called `read` while the next frame is `Tx` (or `write_all`
    /// while the next frame is `Rx`). The host is desynchronized from
    /// the recording.
    UnexpectedDirection,
}

impl ReplayTransport {
    pub fn new(frames: Vec<OwnedFrame>) -> Self {
        Self {
            frames,
            state: ReplayState::BetweenFrames { cursor: 0 },
            first_error: None,
            suppressed_errors: 0,
        }
    }

    fn cursor(&self) -> usize {
        match &self.state {
            ReplayState::BetweenFrames { cursor } => *cursor,
            ReplayState::DrainingRx { cursor, .. } => *cursor,
        }
    }

    /// Number of frames not yet consumed. Tests assert this is 0 after a
    /// successful exchange.
    pub fn remaining(&self) -> usize {
        self.frames.len().saturating_sub(self.cursor())
    }

    /// Consume and return the first typed error since construction (or
    /// since the previous `take_error`). The `Transport` trait can only
    /// carry `TransportError`, so mismatch / exhaustion / unexpected-direction
    /// are stashed here for the harness to inspect. Pair with
    /// `suppressed_errors()` to see how many further errors arrived after
    /// the first; the suppressed count resets here too so a follow-on
    /// chain after `take_error` is reported per-window, not lifetime-total.
    pub fn take_error(&mut self) -> Option<ReplayError> {
        let err = self.first_error.take();
        self.suppressed_errors = 0;
        err
    }

    /// Peek without consuming. Useful for harnesses that want to assert
    /// "no error occurred" without taking ownership.
    pub fn peek_error(&self) -> Option<&ReplayError> {
        self.first_error.as_ref()
    }

    /// Count of typed errors that arrived after the first slot was filled.
    /// A non-zero value means the recording has further desyncs past the
    /// load-bearing one — the harness can decide whether to dig in or
    /// accept "first error wins" diagnostics.
    pub fn suppressed_errors(&self) -> usize {
        self.suppressed_errors
    }

    fn record_error(&mut self, err: ReplayError) {
        // Keep the *first* error: subsequent calls are usually downstream
        // fallout (engine retries after Mismatch hit Exhausted, etc.) and
        // the first one is the load-bearing diagnostic. Count the rest so
        // a "Mismatch then Exhausted then Mismatch" chain does not look
        // like a single isolated event.
        if self.first_error.is_none() {
            self.first_error = Some(err);
        } else {
            self.suppressed_errors += 1;
        }
    }
}

impl Transport for ReplayTransport {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, TransportError> {
        // Drain any partial RX frame first.
        if let ReplayState::DrainingRx { cursor, remaining } = &mut self.state {
            let n = core::cmp::min(buf.len(), remaining.len());
            buf[..n].copy_from_slice(&remaining[..n]);
            remaining.drain(..n);
            if remaining.is_empty() {
                self.state = ReplayState::BetweenFrames {
                    cursor: *cursor + 1,
                };
            }
            return Ok(n);
        }

        let cursor = self.cursor();
        let frame = match self.frames.get(cursor) {
            Some(f) => f,
            None => {
                self.record_error(ReplayError::Exhausted);
                return Err(TransportError::Closed);
            }
        };
        if frame.dir != Direction::Rx {
            // Reader called read while next frame is a TX — engine is
            // expected to write first. Surface as WouldBlock so the
            // session loops back to the deadline check; not stored as an
            // error because this is a legitimate "spin until the engine
            // writes" pattern, not a desync.
            return Err(TransportError::WouldBlock);
        }
        let bytes = frame.bytes.clone();
        let n = core::cmp::min(buf.len(), bytes.len());
        buf[..n].copy_from_slice(&bytes[..n]);
        if n < bytes.len() {
            let mut remaining = bytes;
            remaining.drain(..n);
            self.state = ReplayState::DrainingRx { cursor, remaining };
        } else {
            self.state = ReplayState::BetweenFrames { cursor: cursor + 1 };
        }
        Ok(n)
    }

    fn write_all(&mut self, buf: &[u8]) -> Result<(), TransportError> {
        // Writes during `DrainingRx` are a desync — engine wrote while we
        // were mid-RX-frame. The cursor still points at the in-progress RX.
        let cursor = self.cursor();
        let frame = match self.frames.get(cursor) {
            Some(f) => f,
            None => {
                self.record_error(ReplayError::Exhausted);
                return Err(TransportError::Closed);
            }
        };
        if frame.dir != Direction::Tx {
            self.record_error(ReplayError::UnexpectedDirection);
            return Err(TransportError::Closed);
        }
        if frame.bytes != buf {
            self.record_error(ReplayError::Mismatch {
                expected: frame.bytes.clone(),
                actual: buf.to_vec(),
            });
            return Err(TransportError::Closed);
        }
        self.state = ReplayState::BetweenFrames { cursor: cursor + 1 };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn frame(dir: Direction, bytes: &[u8]) -> OwnedFrame {
        OwnedFrame {
            dir,
            bytes: bytes.to_vec(),
        }
    }

    #[test]
    fn replays_in_order() {
        let mut t = ReplayTransport::new(vec![
            frame(Direction::Tx, b"AT+CSQ\r"),
            frame(Direction::Rx, b"\r\n+CSQ: 1,2\r\nOK\r\n"),
        ]);
        t.write_all(b"AT+CSQ\r").expect("write");
        let mut buf = [0u8; 64];
        let n = t.read(&mut buf).expect("read");
        assert_eq!(&buf[..n], b"\r\n+CSQ: 1,2\r\nOK\r\n");
        assert_eq!(t.remaining(), 0);
        assert_eq!(t.take_error(), None);
    }

    #[test]
    fn read_with_pending_tx_returns_would_block() {
        let mut t = ReplayTransport::new(vec![frame(Direction::Tx, b"AT\r")]);
        let mut buf = [0u8; 8];
        assert!(matches!(t.read(&mut buf), Err(TransportError::WouldBlock)));
        // WouldBlock is not an error condition — nothing recorded.
        assert_eq!(t.take_error(), None);
    }

    #[test]
    fn write_mismatch_surfaces_typed_error() {
        let mut t = ReplayTransport::new(vec![frame(Direction::Tx, b"AT+CSQ\r")]);
        assert!(matches!(
            t.write_all(b"AT+OTHER\r"),
            Err(TransportError::Closed)
        ));
        assert_eq!(
            t.take_error(),
            Some(ReplayError::Mismatch {
                expected: b"AT+CSQ\r".to_vec(),
                actual: b"AT+OTHER\r".to_vec(),
            })
        );
        // take_error consumes the slot.
        assert_eq!(t.take_error(), None);
    }

    #[test]
    fn write_when_next_is_rx_surfaces_unexpected_direction() {
        let mut t = ReplayTransport::new(vec![frame(Direction::Rx, b"OK\r\n")]);
        assert!(matches!(t.write_all(b"AT\r"), Err(TransportError::Closed)));
        assert_eq!(t.take_error(), Some(ReplayError::UnexpectedDirection));
    }

    #[test]
    fn read_past_end_surfaces_exhausted() {
        let mut t = ReplayTransport::new(vec![]);
        let mut buf = [0u8; 4];
        assert!(matches!(t.read(&mut buf), Err(TransportError::Closed)));
        assert_eq!(t.take_error(), Some(ReplayError::Exhausted));
    }

    #[test]
    fn take_error_resets_suppressed_count() {
        // The suppressed counter is documented as per-window: it tracks
        // errors since construction OR since the previous `take_error`.
        // After taking, a fresh chain of mismatches must restart the
        // count from zero — otherwise the harness reads stale fallout.
        let mut t = ReplayTransport::new(vec![
            frame(Direction::Tx, b"AT+ONE\r"),
            frame(Direction::Tx, b"AT+TWO\r"),
        ]);
        let _ = t.write_all(b"AT+BAD\r");
        let _ = t.write_all(b"AT+ALSOBAD\r");
        assert_eq!(t.suppressed_errors(), 1);
        assert!(t.take_error().is_some());
        // Counter reset; the next chain reports its own count, not
        // last-window's leftovers.
        assert_eq!(t.suppressed_errors(), 0);
    }

    #[test]
    fn subsequent_errors_after_the_first_are_counted() {
        // A bad write puts `last_error` in `Mismatch`. Reading past the
        // (still un-consumed) Tx frame yields `WouldBlock` (not stored),
        // but a second bad write hits the cursor which is still pointing
        // at the Tx frame — Mismatch again, now suppressed. The chain
        // must surface as "1 first + N suppressed", not "1 isolated".
        let mut t = ReplayTransport::new(vec![frame(Direction::Tx, b"AT+CSQ\r")]);
        assert!(matches!(
            t.write_all(b"AT+OTHER\r"),
            Err(TransportError::Closed)
        ));
        assert!(matches!(
            t.write_all(b"AT+ANOTHER\r"),
            Err(TransportError::Closed)
        ));
        assert_eq!(t.suppressed_errors(), 1);
        assert!(matches!(t.take_error(), Some(ReplayError::Mismatch { .. })));
        assert_eq!(t.suppressed_errors(), 0);
    }

    #[test]
    fn split_reads_are_supported() {
        // A single recorded RX frame can be drained across multiple read
        // calls; the engine's read loop relies on that.
        let mut t = ReplayTransport::new(vec![frame(Direction::Rx, b"abcdefgh")]);
        let mut buf = [0u8; 4];
        let n = t.read(&mut buf).expect("first read");
        assert_eq!(&buf[..n], b"abcd");
        let n = t.read(&mut buf).expect("second read");
        assert_eq!(&buf[..n], b"efgh");
        assert_eq!(t.remaining(), 0);
    }
}
