//! `DumpSink::snapshot_on_error` fires from `Session::round_trip` on
//! decode failure and on timeout, with the buffered window included.

#![cfg(feature = "testing")]

extern crate alloc;

use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::time::Duration;

use at_codec::commands::csq::Csq;
use at_engine::dump::{Direction, DumpSink, ErrCtx, ErrKind};
use at_engine::session::{test_clock, Session};
use at_engine::transport::{Transport, TransportError};
use at_engine::NO_TELEMETRY;

#[derive(Default)]
struct CapturedSnapshot {
    kind: spin::Mutex<Option<ErrKind>>,
    bytes: spin::Mutex<Vec<u8>>,
}

struct CapturingSink(&'static CapturedSnapshot);

impl DumpSink for CapturingSink {
    fn record(&self, _dir: Direction, _bytes: &[u8]) {}
    fn snapshot_on_error(&self, ctx: ErrCtx<'_>) {
        *self.0.kind.lock() = Some(ctx.kind);
        *self.0.bytes.lock() = ctx.buffered.to_vec();
    }
}

struct CannedTransport(VecDeque<Vec<u8>>);
impl Transport for CannedTransport {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, TransportError> {
        let next = self.0.front_mut().ok_or(TransportError::WouldBlock)?;
        let n = core::cmp::min(buf.len(), next.len());
        buf[..n].copy_from_slice(&next[..n]);
        next.drain(..n);
        if next.is_empty() {
            self.0.pop_front();
        }
        Ok(n)
    }
    fn write_all(&mut self, _buf: &[u8]) -> Result<(), TransportError> {
        Ok(())
    }
}

#[test]
fn snapshot_fires_on_decode_error() {
    static SNAP: CapturedSnapshot = CapturedSnapshot {
        kind: spin::Mutex::new(None),
        bytes: spin::Mutex::new(Vec::new()),
    };
    static SINK: CapturingSink = CapturingSink(&SNAP);

    let _clock_g = test_clock::TEST_CLOCK_LOCK.lock();
    test_clock::set_ns(0);
    *SNAP.kind.lock() = None;
    SNAP.bytes.lock().clear();

    // Garbage in the +CSQ slot — decoder rejects.
    let mut canned = VecDeque::new();
    canned.push_back(b"\r\n+CSQ: not_a_number\r\nOK\r\n".to_vec());
    let mut session = Session::with_seams_full(
        CannedTransport(canned),
        &NO_TELEMETRY,
        &test_clock::TEST_CLOCK,
        &SINK,
    );

    let _ = session.dispatch(&Csq);

    assert_eq!(*SNAP.kind.lock(), Some(ErrKind::Decode));
    let bytes = SNAP.bytes.lock().clone();
    assert!(!bytes.is_empty(), "snapshot must include buffered window");
    assert!(bytes.windows(5).any(|w| w == b"+CSQ:"));
}

#[test]
fn snapshot_fires_on_timeout() {
    static SNAP: CapturedSnapshot = CapturedSnapshot {
        kind: spin::Mutex::new(None),
        bytes: spin::Mutex::new(Vec::new()),
    };
    static SINK: CapturingSink = CapturingSink(&SNAP);

    let _clock_g = test_clock::TEST_CLOCK_LOCK.lock();
    test_clock::set_ns(0);
    *SNAP.kind.lock() = None;
    SNAP.bytes.lock().clear();

    // Transport never produces a final result — clock advances each
    // read, eventually crossing Csq's deadline.
    struct WedgedTransport;
    impl Transport for WedgedTransport {
        fn read(&mut self, _buf: &mut [u8]) -> Result<usize, TransportError> {
            test_clock::advance(Duration::from_millis(250));
            Err(TransportError::WouldBlock)
        }
        fn write_all(&mut self, _buf: &[u8]) -> Result<(), TransportError> {
            Ok(())
        }
    }

    let mut session = Session::with_seams_full(
        WedgedTransport,
        &NO_TELEMETRY,
        &test_clock::TEST_CLOCK,
        &SINK,
    );
    let _ = session.dispatch(&Csq);

    assert_eq!(*SNAP.kind.lock(), Some(ErrKind::Timeout));
}

#[test]
fn snapshot_fires_on_overflow() {
    static SNAP: CapturedSnapshot = CapturedSnapshot {
        kind: spin::Mutex::new(None),
        bytes: spin::Mutex::new(Vec::new()),
    };
    static SINK: CapturingSink = CapturingSink(&SNAP);

    let _clock_g = test_clock::TEST_CLOCK_LOCK.lock();
    test_clock::set_ns(0);
    *SNAP.kind.lock() = None;
    SNAP.bytes.lock().clear();

    // 5 KiB of `+CSQ:` chatter with no final result code — the response
    // accumulator passes MAX_RESPONSE_BYTES (4 KiB) before any `OK`
    // arrives, which is exactly the wedged-modem shape Overflow exists
    // to surface.
    let mut canned = VecDeque::new();
    let chatter: Vec<u8> = b"\r\n+CSQ: 1,2"
        .iter()
        .copied()
        .cycle()
        .take(5_000)
        .collect();
    canned.push_back(chatter);
    let mut session = Session::with_seams_full(
        CannedTransport(canned),
        &NO_TELEMETRY,
        &test_clock::TEST_CLOCK,
        &SINK,
    );

    let _ = session.dispatch(&Csq);

    assert_eq!(*SNAP.kind.lock(), Some(ErrKind::Overflow));
    let bytes = SNAP.bytes.lock().clone();
    assert!(
        !bytes.is_empty(),
        "snapshot must include buffered window on overflow"
    );
}

// Touch Arc so the unused-import lint stays quiet — tests above use static
// references because Session demands `&'static dyn`, but Arc is included
// to demonstrate ownership patterns in the doc / future replay harnesses.
#[allow(dead_code)]
fn _arc_compat() -> Arc<()> {
    Arc::new(())
}
