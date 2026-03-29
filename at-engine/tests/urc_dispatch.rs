//! Integration tests for the synchronous URC dispatch path.
//!
//! Covers the URC-vs-response cases that drive the engine today. Handlers
//! run on the dispatch thread (synchronous engine); these tests pin that
//! contract.
//!
//! Cases covered:
//! - URC arrives between info-line and OK (interleaved).
//! - URC arrives between echo and first info line.
//! - Multiple URCs in a single transport read chunk.
//! - Empty lines (`\r\n\r\n`) are silently consumed.
//! - URC body containing `OK` as substring does NOT terminate dispatch
//!   (regression test for `final_result_code_ignores_substring_match`
//!   under URC dispatch).
//! - Unregistered URC-shaped lines pass through silently.
//! - Handler receives the post-prefix body bytes (not the prefix).
//! - URC split across two transport reads dispatches once.

#![cfg(feature = "testing")]

extern crate alloc;

use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};

use at_codec::commands::csq::{Csq, SignalQuality};
use at_engine::session::{test_clock, Session};
use at_engine::transport::{Transport, TransportError};
use at_engine::urc::UrcPrefix;

const CEREG: UrcPrefix = UrcPrefix::new(b"+CEREG:");
const CGEV: UrcPrefix = UrcPrefix::new(b"+CGEV:");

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

static CEREG_CALLS: AtomicUsize = AtomicUsize::new(0);
static CGEV_CALLS: AtomicUsize = AtomicUsize::new(0);
static LAST_CEREG_LEN: AtomicUsize = AtomicUsize::new(0);
static LAST_CEREG_FIRST: AtomicUsize = AtomicUsize::new(0);

fn cereg_handler(body: &[u8]) {
    CEREG_CALLS.fetch_add(1, Ordering::SeqCst);
    LAST_CEREG_LEN.store(body.len(), Ordering::SeqCst);
    LAST_CEREG_FIRST.store(
        body.first().copied().unwrap_or(0) as usize,
        Ordering::SeqCst,
    );
}

fn cgev_handler(_body: &[u8]) {
    CGEV_CALLS.fetch_add(1, Ordering::SeqCst);
}

fn fresh() -> spin::MutexGuard<'static, ()> {
    let g = test_clock::TEST_CLOCK_LOCK.lock();
    test_clock::set_ns(0);
    CEREG_CALLS.store(0, Ordering::SeqCst);
    CGEV_CALLS.store(0, Ordering::SeqCst);
    LAST_CEREG_LEN.store(0, Ordering::SeqCst);
    LAST_CEREG_FIRST.store(0, Ordering::SeqCst);
    g
}

#[test]
fn urc_between_info_line_and_ok() {
    let _g = fresh();
    let mut canned = VecDeque::new();
    canned.push_back(b"\r\n+CSQ: 12,34\r\n+CEREG: 1,\"012F\",\"01A2B3C4\",7\r\nOK\r\n".to_vec());
    let mut session = Session::new(CannedTransport(canned));
    session.register_urc(CEREG, cereg_handler);

    let q = session.dispatch(&Csq).expect("Csq ok");
    assert_eq!(q, SignalQuality { rssi: 12, ber: 34 });
    assert_eq!(CEREG_CALLS.load(Ordering::SeqCst), 1);
}

#[test]
fn urc_before_first_info_line() {
    let _g = fresh();
    let mut canned = VecDeque::new();
    canned.push_back(b"\r\n+CEREG: 1\r\n+CSQ: 5,9\r\nOK\r\n".to_vec());
    let mut session = Session::new(CannedTransport(canned));
    session.register_urc(CEREG, cereg_handler);

    let q = session.dispatch(&Csq).expect("Csq ok");
    assert_eq!(q, SignalQuality { rssi: 5, ber: 9 });
    assert_eq!(CEREG_CALLS.load(Ordering::SeqCst), 1);
}

#[test]
fn multiple_urcs_in_one_chunk() {
    let _g = fresh();
    let mut canned = VecDeque::new();
    canned.push_back(b"\r\n+CEREG: 1\r\n+CGEV: ME PDN ACT 1\r\n+CSQ: 1,2\r\nOK\r\n".to_vec());
    let mut session = Session::new(CannedTransport(canned));
    session.register_urc(CEREG, cereg_handler);
    session.register_urc(CGEV, cgev_handler);

    let q = session.dispatch(&Csq).expect("Csq ok");
    assert_eq!(q, SignalQuality { rssi: 1, ber: 2 });
    assert_eq!(CEREG_CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(CGEV_CALLS.load(Ordering::SeqCst), 1);
}

#[test]
fn urc_body_containing_ok_does_not_terminate() {
    let _g = fresh();
    // Vendor URC body has the literal substring "OK"; classifier must not
    // false-match on it. The CSQ response then arrives normally.
    let mut canned = VecDeque::new();
    canned.push_back(b"\r\n+CGEV: STATUS=OK_FLAG\r\n+CSQ: 7,3\r\nOK\r\n".to_vec());
    let mut session = Session::new(CannedTransport(canned));
    session.register_urc(CGEV, cgev_handler);

    let q = session.dispatch(&Csq).expect("Csq ok");
    assert_eq!(q, SignalQuality { rssi: 7, ber: 3 });
    assert_eq!(CGEV_CALLS.load(Ordering::SeqCst), 1);
}

#[test]
fn unregistered_prefix_passes_through_silently() {
    let _g = fresh();
    let mut canned = VecDeque::new();
    canned.push_back(b"\r\n+VENDOR: junk\r\n+CSQ: 4,2\r\nOK\r\n".to_vec());
    let mut session = Session::new(CannedTransport(canned));
    // No registrations — unknown prefix must not crash anything.
    let q = session.dispatch(&Csq).expect("Csq ok");
    assert_eq!(q, SignalQuality { rssi: 4, ber: 2 });
}

#[test]
fn handler_receives_post_prefix_body() {
    let _g = fresh();
    let mut canned = VecDeque::new();
    canned.push_back(b"\r\n+CEREG: 1,\"012F\",\"01A2B3C4\",7\r\n+CSQ: 1,2\r\nOK\r\n".to_vec());
    let mut session = Session::new(CannedTransport(canned));
    session.register_urc(CEREG, cereg_handler);
    let _ = session.dispatch(&Csq).expect("Csq ok");
    assert_eq!(CEREG_CALLS.load(Ordering::SeqCst), 1);
    // Body is everything after `+CEREG:` up to (but not including) the
    // trailing `\r` — the engine trims CRLF before dispatch.
    assert_eq!(
        LAST_CEREG_LEN.load(Ordering::SeqCst),
        b" 1,\"012F\",\"01A2B3C4\",7".len()
    );
    // First byte of the body is the space following the colon, not `+`.
    assert_eq!(LAST_CEREG_FIRST.load(Ordering::SeqCst), b' ' as usize);
}

#[test]
fn urc_split_across_reads_dispatches_once() {
    let _g = fresh();
    // Two separate reads: the URC straddles the chunk boundary.
    let mut canned = VecDeque::new();
    canned.push_back(b"\r\n+CER".to_vec());
    canned.push_back(b"EG: 1\r\n+CSQ: 8,4\r\nOK\r\n".to_vec());
    let mut session = Session::new(CannedTransport(canned));
    session.register_urc(CEREG, cereg_handler);
    let q = session.dispatch(&Csq).expect("Csq ok");
    assert_eq!(q, SignalQuality { rssi: 8, ber: 4 });
    assert_eq!(CEREG_CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(LAST_CEREG_LEN.load(Ordering::SeqCst), b" 1".len());
}

#[test]
fn empty_lines_are_silently_consumed() {
    let _g = fresh();
    let mut canned = VecDeque::new();
    canned.push_back(b"\r\n\r\n\r\n+CSQ: 0,0\r\n\r\nOK\r\n".to_vec());
    let mut session = Session::new(CannedTransport(canned));
    session.register_urc(CEREG, cereg_handler);
    let q = session.dispatch(&Csq).expect("Csq ok");
    assert_eq!(q, SignalQuality { rssi: 0, ber: 0 });
    assert_eq!(CEREG_CALLS.load(Ordering::SeqCst), 0);
}

// --- Two-line URC sink + passive_drain --------------------------------------
//
// `+CMT:` / `+CDS:` get reassembled inside the registry and emit a `Urc`
// event through the registered sink. `passive_drain` exercises the
// no-command-in-flight read primitive.

use at_codec::urc::Urc;
use at_engine::urc::UrcSink;

static CMT_CALLS: AtomicUsize = AtomicUsize::new(0);
static CDS_CALLS: AtomicUsize = AtomicUsize::new(0);
static LAST_CMT_PDU_LEN: AtomicUsize = AtomicUsize::new(0);

fn sms_sink(urc: &Urc) {
    match urc {
        Urc::Cmt { pdu } => {
            CMT_CALLS.fetch_add(1, Ordering::SeqCst);
            LAST_CMT_PDU_LEN.store(pdu.len(), Ordering::SeqCst);
        }
        Urc::Cds { .. } => {
            CDS_CALLS.fetch_add(1, Ordering::SeqCst);
        }
        _ => {}
    }
}

fn fresh_sink() -> spin::MutexGuard<'static, ()> {
    let g = fresh();
    CMT_CALLS.store(0, Ordering::SeqCst);
    CDS_CALLS.store(0, Ordering::SeqCst);
    LAST_CMT_PDU_LEN.store(0, Ordering::SeqCst);
    g
}

#[test]
fn two_line_cmt_assembles_and_fires_sink() {
    let _g = fresh_sink();
    // `+CMT:` first line + PDU-hex continuation + `+CSQ:` response + OK.
    // Hex `0011AA` decodes to 3 bytes — the sink reads `pdu.len() == 3`.
    let mut canned = VecDeque::new();
    canned.push_back(b"\r\n+CMT: ,12\r\n0011AA\r\n+CSQ: 1,2\r\nOK\r\n".to_vec());
    let mut session = Session::new(CannedTransport(canned));
    let sink: UrcSink = sms_sink;
    session.set_urc_sink(sink);
    let q = session.dispatch(&Csq).expect("Csq ok");
    assert_eq!(q, SignalQuality { rssi: 1, ber: 2 });
    assert_eq!(CMT_CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(LAST_CMT_PDU_LEN.load(Ordering::SeqCst), 3);
}

#[test]
fn two_line_cmt_split_across_reads_assembles_once() {
    let _g = fresh_sink();
    // First read ends mid-`+CMT:` first line; second read finishes the
    // first line + the PDU + the response. `urc_cursor` accounting is
    // the regression target: an off-by-one would either drop the URC or
    // double-fire it.
    let mut canned = VecDeque::new();
    canned.push_back(b"\r\n+CMT".to_vec());
    canned.push_back(b": ,12\r\nDEADBE".to_vec());
    canned.push_back(b"\r\n+CSQ: 9,0\r\nOK\r\n".to_vec());
    let mut session = Session::new(CannedTransport(canned));
    let sink: UrcSink = sms_sink;
    session.set_urc_sink(sink);
    let q = session.dispatch(&Csq).expect("Csq ok");
    assert_eq!(q, SignalQuality { rssi: 9, ber: 0 });
    assert_eq!(CMT_CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(LAST_CMT_PDU_LEN.load(Ordering::SeqCst), 3);
}

#[test]
fn two_line_cds_dispatches_through_sink() {
    let _g = fresh_sink();
    let mut canned = VecDeque::new();
    canned.push_back(b"\r\n+CDS: 25\r\nDEADBEEF\r\n+CSQ: 3,3\r\nOK\r\n".to_vec());
    let mut session = Session::new(CannedTransport(canned));
    let sink: UrcSink = sms_sink;
    session.set_urc_sink(sink);
    let _ = session.dispatch(&Csq).expect("Csq ok");
    assert_eq!(CDS_CALLS.load(Ordering::SeqCst), 1);
}

/// Transport that advances the test clock on `WouldBlock` so a
/// `passive_drain` deadline can fire from the test thread without an
/// auxiliary timer thread. Real transports either block internally or
/// have an external clock advance; the engine's contract is the same
/// either way (deadline check is the sole authority on termination).
struct DrainingTransport {
    queued: VecDeque<Vec<u8>>,
    advance_per_block: core::time::Duration,
}

impl Transport for DrainingTransport {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, TransportError> {
        if let Some(next) = self.queued.front_mut() {
            let n = core::cmp::min(buf.len(), next.len());
            buf[..n].copy_from_slice(&next[..n]);
            next.drain(..n);
            if next.is_empty() {
                self.queued.pop_front();
            }
            return Ok(n);
        }
        test_clock::advance(self.advance_per_block);
        Err(TransportError::WouldBlock)
    }
    fn write_all(&mut self, _buf: &[u8]) -> Result<(), TransportError> {
        Ok(())
    }
}

#[test]
fn two_phase_dispatches_urc_arriving_before_prompt() {
    // Regression: a `+CMTI:` URC arriving between the `AT+CMGS=<n>` write
    // and the `>` prompt used to be discarded by `rx.clear()` at the
    // phase 1/2 boundary. The reactor now dispatches URCs in phase 1.
    let _g = fresh_sink();
    use at_codec::commands::cmgs::CmgsSubmit;
    let mut canned = VecDeque::new();
    canned.push_back(b"\r\n+CMTI: \"ME\",5\r\n>\r\n".to_vec());
    canned.push_back(b"\r\n+CMGS: 42\r\nOK\r\n".to_vec());
    let mut session = Session::new(CannedTransport(canned));
    session.register_urc(UrcPrefix::new(b"+CMTI:"), cereg_handler);
    let r = session
        .dispatch_two_phase(&CmgsSubmit {
            pdu: alloc::vec![0x00, 0x11, 0xAA],
            tpdu_len: 3,
        })
        .expect("CMGS ok");
    assert_eq!(r.mr, 42);
    // The CMTI handler must have fired exactly once despite landing
    // before the `>` prompt.
    assert_eq!(CEREG_CALLS.load(Ordering::SeqCst), 1);
}

#[test]
fn two_phase_dispatches_unterminated_urc_straddling_prompt() {
    // A `+CMTI:` URC body that lacks its closing `\r\n` when `>`
    // arrives must continue accumulating across the phase-1/2 boundary
    // and dispatch once the terminator lands. Anything that resets the
    // rx buffer at the prompt would silently lose the URC.
    let _g = fresh_sink();
    use at_codec::commands::cmgs::CmgsSubmit;
    let mut canned = VecDeque::new();
    // Phase 1 read: opens the CMTI line and the prompt arrives without
    // an intervening `\r\n`. The CMTI body is therefore not yet
    // newline-terminated when `>` is seen.
    canned.push_back(b"\r\n+CMTI: \"ME\",5>".to_vec());
    // Phase 2 read: starts with the CMTI's terminator, then the CMGS
    // response. `dispatch_urc_lines` running in phase 2 must complete
    // the carried-over CMTI line.
    canned.push_back(b"\r\n+CMGS: 42\r\nOK\r\n".to_vec());
    let mut session = Session::new(CannedTransport(canned));
    session.register_urc(UrcPrefix::new(b"+CMTI:"), cereg_handler);
    let r = session
        .dispatch_two_phase(&CmgsSubmit {
            pdu: alloc::vec![0x00, 0x11, 0xAA],
            tpdu_len: 3,
        })
        .expect("CMGS ok");
    assert_eq!(r.mr, 42);
    assert_eq!(
        CEREG_CALLS.load(Ordering::SeqCst),
        1,
        "CMTI handler must fire even when the URC's \\r\\n arrives after the prompt"
    );
}

#[test]
fn passive_drain_dispatches_urcs_and_returns_at_deadline() {
    let _g = fresh_sink();
    let mut queued = VecDeque::new();
    queued.push_back(b"\r\n+CMT: ,12\r\n0011AA\r\n".to_vec());
    let transport = DrainingTransport {
        queued,
        advance_per_block: core::time::Duration::from_millis(1),
    };
    let mut session = Session::new(transport);
    let sink: UrcSink = sms_sink;
    session.set_urc_sink(sink);

    test_clock::set_ns(0);
    // 5 ms window: enough for the canned chunk to land + a few WouldBlock
    // ticks (each advancing 1 ms) before the deadline fires.
    let res = session.passive_drain(core::time::Duration::from_millis(5));
    assert!(res.is_ok(), "expected Ok on deadline, got {res:?}");
    assert_eq!(CMT_CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(LAST_CMT_PDU_LEN.load(Ordering::SeqCst), 3);
}
