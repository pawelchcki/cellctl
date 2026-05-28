//! Integration test for the M1 single-slot scheduler in `engine::session`.
//!
//! Drives a `MockTransport` with canned responses through `Session::dispatch`
//! to verify the gate logic: re-probe after Disruptive, quiet window, and
//! precondition enforcement. The fake monotonic clock seam in
//! `engine::session::test_clock` is used to advance time deterministically.

#![cfg(feature = "testing")]

extern crate alloc;

use core::time::Duration;

use alloc::collections::VecDeque;
use alloc::vec::Vec;

use cellctl::at::command::{
    AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask,
};
use cellctl::at::commands::cfun::{CfunQuery, CfunSet};
use cellctl::at::commands::csq::{Csq, SignalQuality};
use cellctl::engine::session::{test_clock, DispatchErr, Session};
use cellctl::engine::transport::{Transport, TransportError};

enum CannedRead {
    Bytes(Vec<u8>),
    Closed,
    Io(i32),
}

struct MockTransport {
    canned: VecDeque<CannedRead>,
    written: Vec<Vec<u8>>,
    write_fail: Option<TransportError>,
}

impl MockTransport {
    fn new() -> Self {
        Self {
            canned: VecDeque::new(),
            written: Vec::new(),
            write_fail: None,
        }
    }

    fn queue_response(&mut self, bytes: &[u8]) {
        self.canned.push_back(CannedRead::Bytes(bytes.to_vec()));
    }

    fn queue_closed(&mut self) {
        self.canned.push_back(CannedRead::Closed);
    }

    fn queue_io_err(&mut self, errno: i32) {
        self.canned.push_back(CannedRead::Io(errno));
    }

    fn fail_writes_with(&mut self, err: TransportError) {
        self.write_fail = Some(err);
    }
}

impl Transport for MockTransport {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, TransportError> {
        match self.canned.front_mut().ok_or(TransportError::WouldBlock)? {
            CannedRead::Bytes(next) => {
                let n = core::cmp::min(buf.len(), next.len());
                buf[..n].copy_from_slice(&next[..n]);
                next.drain(..n);
                if next.is_empty() {
                    self.canned.pop_front();
                }
                Ok(n)
            }
            CannedRead::Closed => {
                self.canned.pop_front();
                Ok(0)
            }
            CannedRead::Io(errno) => {
                let e = *errno;
                self.canned.pop_front();
                Err(TransportError::Io(e))
            }
        }
    }

    fn write_all(&mut self, buf: &[u8]) -> Result<(), TransportError> {
        if let Some(err) = self.write_fail.take() {
            return Err(err);
        }
        self.written.push(buf.to_vec());
        Ok(())
    }
}

/// Synthetic command used to test `quiet_after` and preconditions without
/// having to wedge those into the real CFUN/CSQ definitions.
struct QuietPing;
impl AtCommand for QuietPing {
    const META: CommandMeta = CommandMeta::new(
        "+QPING",
        Exclusivity::Sequential,
        Duration::from_millis(500),
        Some(Duration::from_millis(50)),
        PreconditionMask::NONE,
    );
    type Response = ();
    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+QPING";
        if out.len() < Q.len() {
            return Err(EncodeErr::BufferTooSmall {
                need: Q.len(),
                have: out.len(),
            });
        }
        out[..Q.len()].copy_from_slice(Q);
        Ok(Q.len())
    }
    fn decode(_: &[u8]) -> Result<(), DecodeErr> {
        Ok(())
    }
}

struct SimGated;
impl AtCommand for SimGated {
    const META: CommandMeta = CommandMeta::new(
        "+QSIM",
        Exclusivity::Concurrent,
        Duration::from_millis(500),
        None,
        PreconditionMask::SIM_READY,
    );
    type Response = ();
    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+QSIM";
        if out.len() < Q.len() {
            return Err(EncodeErr::BufferTooSmall {
                need: Q.len(),
                have: out.len(),
            });
        }
        out[..Q.len()].copy_from_slice(Q);
        Ok(Q.len())
    }
    fn decode(_: &[u8]) -> Result<(), DecodeErr> {
        Ok(())
    }
}

/// Acquire the global test-clock lock, reset the clock to 0, and return
/// the guard. Tests sharing this binary run in parallel by default; the
/// guard serialises any test that touches `test_clock` so one test
/// can't reset the clock while another is mid-`advance`. Bind the
/// returned guard to a local (`let _g = ...`) so it's dropped at end
/// of test rather than immediately.
fn fresh_clock() -> spin::MutexGuard<'static, ()> {
    let g = test_clock::TEST_CLOCK_LOCK.lock();
    test_clock::set_ns(0);
    g
}

fn fresh_session() -> (spin::MutexGuard<'static, ()>, Session<MockTransport>) {
    let g = fresh_clock();
    (g, Session::new(MockTransport::new()))
}

#[test]
fn cfun_set_mode_1_does_not_force_reprobe() {
    let (_g, mut s) = fresh_session();
    s.transport_mut().queue_response(b"\r\nOK\r\n");
    s.transport_mut()
        .queue_response(b"\r\n+CSQ: 23,99\r\nOK\r\n");

    s.dispatch(&CfunSet { mode: 1 }).expect("CfunSet=1 ok");
    let q = s.dispatch(&Csq).expect("Csq ok");
    assert_eq!(q, SignalQuality { rssi: 23, ber: 99 });
}

#[test]
fn cfun_set_mode_4_forces_reprobe_until_cleared() {
    let (_g, mut s) = fresh_session();
    s.transport_mut().queue_response(b"\r\nOK\r\n");

    s.dispatch(&CfunSet { mode: 4 }).expect("CfunSet=4 ok");

    // Subsequent dispatches refuse with NeedsReprobe.
    let err = s.dispatch(&Csq).expect_err("expected NeedsReprobe");
    assert!(matches!(err, DispatchErr::NeedsReprobe));

    // Even a CfunQuery is gated.
    let err = s.dispatch(&CfunQuery).expect_err("expected NeedsReprobe");
    assert!(matches!(err, DispatchErr::NeedsReprobe));

    // After re-probe is cleared, dispatch proceeds.
    s.clear_reprobe();
    s.transport_mut().queue_response(b"\r\n+CSQ: 5,7\r\nOK\r\n");
    let q = s.dispatch(&Csq).expect("Csq ok after clear_reprobe");
    assert_eq!(q, SignalQuality { rssi: 5, ber: 7 });
}

#[test]
fn quiet_window_blocks_until_elapsed() {
    let (_g, mut s) = fresh_session();
    s.transport_mut().queue_response(b"\r\nOK\r\n");
    s.dispatch(&QuietPing).expect("QuietPing ok");

    // Immediately after: quieted.
    let err = s.dispatch(&Csq).expect_err("expected Quieted");
    assert!(matches!(err, DispatchErr::Quieted { .. }));

    // Advance just under the window — still quieted.
    test_clock::advance(Duration::from_millis(40));
    let err = s.dispatch(&Csq).expect_err("expected Quieted");
    assert!(matches!(err, DispatchErr::Quieted { .. }));

    // Advance past the window — dispatch proceeds.
    test_clock::advance(Duration::from_millis(20));
    s.transport_mut().queue_response(b"\r\n+CSQ: 1,2\r\nOK\r\n");
    let q = s.dispatch(&Csq).expect("Csq ok past quiet");
    assert_eq!(q, SignalQuality { rssi: 1, ber: 2 });
}

#[test]
fn precondition_blocks_until_state_set() {
    let (_g, mut s) = fresh_session();

    let err = s.dispatch(&SimGated).expect_err("expected NotReady");
    match err {
        DispatchErr::NotReady { missing } => {
            assert!(missing.contains(PreconditionMask::SIM_READY));
        }
        other => panic!("expected NotReady, got {other:?}"),
    }

    s.state().set(PreconditionMask::SIM_READY);
    s.transport_mut().queue_response(b"\r\nOK\r\n");
    s.dispatch(&SimGated).expect("SimGated ok after SIM_READY");
}

#[test]
fn concurrent_command_not_rejected_after_sequential() {
    let (_g, mut s) = fresh_session();
    s.transport_mut().queue_response(b"\r\nOK\r\n");
    s.transport_mut().queue_response(b"\r\n+CFUN: 1\r\nOK\r\n");

    s.dispatch(&CfunSet { mode: 1 }).expect("CfunSet=1 ok");
    let mode = s.dispatch(&CfunQuery).expect("CfunQuery ok");
    assert_eq!(mode, 1);
}

#[test]
fn bare_error_distinct_from_cme() {
    let (_g, mut s) = fresh_session();
    s.transport_mut().queue_response(b"\r\nERROR\r\n");
    let err = s.dispatch(&Csq).expect_err("expected Error");
    assert!(
        matches!(err, DispatchErr::Error),
        "expected DispatchErr::Error, got {err:?}"
    );
}

#[test]
fn cme_error_carries_code() {
    let (_g, mut s) = fresh_session();
    s.transport_mut().queue_response(b"\r\n+CME ERROR: 13\r\n");
    let err = s.dispatch(&Csq).expect_err("expected Cme(13)");
    match err {
        DispatchErr::Cme(13) => {}
        other => panic!("expected Cme(13), got {other:?}"),
    }
}

#[test]
fn cme_error_malformed_does_not_collapse_to_zero() {
    let (_g, mut s) = fresh_session();
    s.transport_mut()
        .queue_response(b"\r\n+CME ERROR: oops\r\n");
    let err = s.dispatch(&Csq).expect_err("expected CmeMalformed");
    assert!(
        matches!(err, DispatchErr::CmeMalformed),
        "expected CmeMalformed, got {err:?}"
    );
}

#[test]
fn transport_closed_reports_transport_err() {
    let (_g, mut s) = fresh_session();
    s.transport_mut().queue_closed();
    let err = s.dispatch(&Csq).expect_err("expected Transport(Closed)");
    assert!(
        matches!(err, DispatchErr::Transport(TransportError::Closed)),
        "got {err:?}"
    );
}

#[test]
fn transport_io_err_propagates() {
    let (_g, mut s) = fresh_session();
    s.transport_mut().queue_io_err(110);
    let err = s.dispatch(&Csq).expect_err("expected Transport(Io)");
    assert!(
        matches!(err, DispatchErr::Transport(TransportError::Io(110))),
        "got {err:?}"
    );
}

#[test]
fn chunked_reads_assemble_correctly() {
    let (_g, mut s) = fresh_session();
    // Split a single CSQ response across multiple reads, including a split
    // mid-line ("+CSQ: 1" / "2,3\r\nOK\r\n") to exercise the line assembler.
    s.transport_mut().queue_response(b"\r\n+CSQ: 1");
    s.transport_mut().queue_response(b"2,3\r\n");
    s.transport_mut().queue_response(b"OK\r\n");
    let q = s.dispatch(&Csq).expect("Csq ok across chunks");
    assert_eq!(q, SignalQuality { rssi: 12, ber: 3 });
}

#[test]
fn disruptive_failure_still_requires_reprobe() {
    // CfunSet { mode: 4 } is Disruptive. If round_trip fails (here: bare
    // ERROR), the session must still demand a re-probe before the next
    // dispatch — the modem may have entered the disruptive state regardless.
    let (_g, mut s) = fresh_session();
    s.transport_mut().queue_response(b"\r\nERROR\r\n");
    let err = s
        .dispatch(&CfunSet { mode: 4 })
        .expect_err("expected Error from CfunSet=4");
    assert!(matches!(err, DispatchErr::Error));

    // Subsequent CSQ must be gated on reprobe, not dispatched.
    let err = s.dispatch(&Csq).expect_err("expected NeedsReprobe");
    assert!(matches!(err, DispatchErr::NeedsReprobe));
}

#[test]
fn deadline_fires_when_modem_dribbles_bytes_without_final_result() {
    // Exercise the round_trip deadline specifically: a transport that returns
    // bytes on each read but advances the test clock past the per-command
    // timeout, so no `WouldBlock` is ever raised and the deadline check is
    // the only thing that can stop the loop.
    struct DribbleTransport {
        chunk: Vec<u8>,
        bump: Duration,
    }
    impl Transport for DribbleTransport {
        fn read(&mut self, buf: &mut [u8]) -> Result<usize, TransportError> {
            test_clock::advance(self.bump);
            let n = core::cmp::min(buf.len(), self.chunk.len());
            buf[..n].copy_from_slice(&self.chunk[..n]);
            Ok(n)
        }
        fn write_all(&mut self, _: &[u8]) -> Result<(), TransportError> {
            Ok(())
        }
    }

    let _g = fresh_clock();
    let mut s = Session::new(DribbleTransport {
        chunk: b"+URC: x\r\n".to_vec(),
        bump: Duration::from_millis(600), // > Csq's 500ms timeout
    });
    let err = s.dispatch(&Csq).expect_err("expected Timeout via deadline");
    assert!(matches!(err, DispatchErr::Timeout), "got {err:?}");
}

#[test]
fn disruptive_timeout_still_requires_reprobe() {
    // CfunSet { mode: 4 } whose response never arrives. The transport
    // returns WouldBlock and advances the test clock so the deadline check
    // is what fires Timeout. Must still trigger NeedsReprobe afterward.
    struct WedgedTransport;
    impl Transport for WedgedTransport {
        fn read(&mut self, _: &mut [u8]) -> Result<usize, TransportError> {
            test_clock::advance(Duration::from_millis(250));
            Err(TransportError::WouldBlock)
        }
        fn write_all(&mut self, _: &[u8]) -> Result<(), TransportError> {
            Ok(())
        }
    }

    let _g = fresh_clock();
    let mut s = Session::new(WedgedTransport);
    let err = s
        .dispatch(&CfunSet { mode: 4 })
        .expect_err("expected Timeout from CfunSet=4");
    assert!(matches!(err, DispatchErr::Timeout));

    let err = s.dispatch(&Csq).expect_err("expected NeedsReprobe");
    assert!(matches!(err, DispatchErr::NeedsReprobe));
}

#[test]
fn runaway_response_caps_at_max_response_bytes() {
    // Modem floods URC content past the 4096-byte cap without ever emitting a
    // final result code. The session must surface ResponseTooLarge rather
    // than growing the buffer indefinitely on flash-constrained targets.
    let (_g, mut s) = fresh_session();
    let urc = b"+VENDOR_NOISE: ABCDEFGHIJKLMNOPQRSTUVWXYZ\r\n";
    let chunks_needed = (4096 / urc.len()) + 4;
    for _ in 0..chunks_needed {
        s.transport_mut().queue_response(urc);
    }
    let err = s.dispatch(&Csq).expect_err("expected ResponseTooLarge");
    match err {
        DispatchErr::ResponseTooLarge { limit } => assert_eq!(limit, 4096),
        other => panic!("expected ResponseTooLarge, got {other:?}"),
    }
}

#[test]
fn write_failure_propagates_as_transport_err() {
    let (_g, mut s) = fresh_session();
    s.transport_mut().fail_writes_with(TransportError::Io(32));
    let err = s
        .dispatch(&Csq)
        .expect_err("expected Transport(Io) from write");
    assert!(
        matches!(err, DispatchErr::Transport(TransportError::Io(32))),
        "got {err:?}"
    );
}

#[test]
fn disruptive_write_failure_still_requires_reprobe() {
    // Mode 4 is Disruptive. needs_reprobe is set *before* I/O, so even a
    // write-side transport failure must leave the session demanding reprobe.
    let (_g, mut s) = fresh_session();
    s.transport_mut().fail_writes_with(TransportError::Io(5));
    let err = s
        .dispatch(&CfunSet { mode: 4 })
        .expect_err("expected Transport(Io) from write");
    assert!(matches!(err, DispatchErr::Transport(TransportError::Io(5))));

    let err = s.dispatch(&Csq).expect_err("expected NeedsReprobe");
    assert!(matches!(err, DispatchErr::NeedsReprobe));
}

#[test]
fn failed_dispatch_does_not_install_quiet_window() {
    // QuietPing has quiet_after=Some(50ms). A *failed* dispatch must NOT
    // install the quiet window — quieting only applies after a successful
    // completion; otherwise an erroring command would block subsequent
    // recovery attempts for no reason.
    let (_g, mut s) = fresh_session();
    s.transport_mut().queue_response(b"\r\n+CME ERROR: 100\r\n");
    let err = s.dispatch(&QuietPing).expect_err("expected Cme(100)");
    assert!(matches!(err, DispatchErr::Cme(100)));

    s.transport_mut().queue_response(b"\r\n+CSQ: 1,2\r\nOK\r\n");
    let q = s.dispatch(&Csq).expect("Csq must not be Quieted");
    assert_eq!(q, SignalQuality { rssi: 1, ber: 2 });
}
