//! `ReplayTransport` driving a `Session::dispatch` round-trip end to end.
//!
//! Runs only with `--features replay`. Validates the engine doesn't depend
//! on any I/O behavior beyond the `Transport` contract.

#![cfg(all(feature = "replay", feature = "testing"))]

extern crate alloc;

use at_codec::commands::csq::{Csq, SignalQuality};
use at_engine::dump::{Direction, OwnedFrame};
use at_engine::replay::ReplayTransport;
use at_engine::session::Session;

#[test]
fn dispatch_roundtrip_over_replay() {
    let frames = alloc::vec![
        OwnedFrame {
            dir: Direction::Tx,
            bytes: b"AT+CSQ\r".to_vec(),
        },
        OwnedFrame {
            dir: Direction::Rx,
            bytes: b"\r\n+CSQ: 12,34\r\nOK\r\n".to_vec(),
        },
    ];
    let transport = ReplayTransport::new(frames);

    let _g = at_engine::session::test_clock::TEST_CLOCK_LOCK.lock();
    at_engine::session::test_clock::set_ns(0);
    let mut session = Session::new(transport);

    let q = session.dispatch(&Csq).expect("Csq round-trip");
    assert_eq!(q, SignalQuality { rssi: 12, ber: 34 });
}
