//! Round-trip tests for every BROM opcode wrapper.
//!
//! Each test scripts the wire bytes a real BROM would send, drives the
//! wrapper against a `MockTransport`, and asserts the decoded value plus
//! the bytes the wrapper transmitted.
//!
//! Run with `cargo test --no-default-features --features testing` so the
//! `bin` feature stays off (otherwise the integration crate, hosted under
//! `std`, fights the lib over the `panic_impl` lang item).

#![cfg(feature = "testing")]

use mediatek::brom::{drive, ext, framing, Identity};
use mediatek::transport::Transport;

#[derive(Debug, Default)]
struct MockTransport {
    written: Vec<u8>,
    rx: std::collections::VecDeque<u8>,
}

impl MockTransport {
    fn new(rx: &[u8]) -> Self {
        Self {
            written: Vec::new(),
            rx: rx.iter().copied().collect(),
        }
    }
    fn push_rx(&mut self, bytes: &[u8]) {
        self.rx.extend(bytes.iter().copied());
    }
}

#[derive(Debug)]
#[allow(dead_code)]
struct MockErr(&'static str);

impl Transport for MockTransport {
    type Error = MockErr;
    fn read_exact(&mut self, buf: &mut [u8]) -> Result<(), Self::Error> {
        for slot in buf.iter_mut() {
            *slot = self.rx.pop_front().ok_or(MockErr("rx underflow"))?;
        }
        Ok(())
    }
    fn write_all(&mut self, buf: &[u8]) -> Result<(), Self::Error> {
        self.written.extend_from_slice(buf);
        Ok(())
    }
}

const HANDSHAKE_RX: [u8; 4] = [!0xa0, !0x0a, !0x50, !0x05];
const HANDSHAKE_TX: [u8; 4] = [0xa0, 0x0a, 0x50, 0x05];

#[test]
fn handshake_round_trip() {
    let mut t = MockTransport::new(&HANDSHAKE_RX);
    drive(mediatek_brom::Brom::handshake(), &mut t).expect("handshake");
    assert_eq!(t.written, HANDSHAKE_TX);
}

#[test]
fn hwcode_round_trip() {
    // After handshake: cmd 0xfd echoed, then 4 bytes (code:hi, code:lo, ver:hi, ver:lo).
    let mut t = MockTransport::new(&HANDSHAKE_RX);
    let brom = drive(mediatek_brom::Brom::handshake(), &mut t).unwrap();
    t.push_rx(&[0xfd, 0x09, 0x92, 0xca, 0x00]);
    let hw = drive(brom.hwcode(), &mut t).expect("hwcode");
    assert_eq!(hw.code, 0x0992);
    assert_eq!(hw.version, 0xca00);
    let mut want = HANDSHAKE_TX.to_vec();
    want.push(0xfd);
    assert_eq!(t.written, want);
}

#[test]
fn hw_sw_ver_round_trip() {
    // 0xfc echoed, then 4 be u16: hw_sub | hw_ver | sw_ver | status.
    let mut t = MockTransport::new(&[]);
    t.push_rx(&[0xfc, 0xca, 0x00, 0x80, 0x01, 0x00, 0x05, 0x00, 0x00]);
    let v = ext::hw_sw_ver(&mut t).expect("hw_sw_ver");
    assert_eq!(v.hw_sub, 0xca00);
    assert_eq!(v.hw_ver, 0x8001);
    assert_eq!(v.sw_ver, 0x0005);
    assert_eq!(t.written, vec![0xfc]);
}

#[test]
fn bl_ver_and_version() {
    // Per mtkclient: 0xfe and 0xff have no echo phase. Send cmd, read
    // exactly 1 byte. If the byte equals the cmd, "not supported".
    let mut t = MockTransport::new(&[]);
    t.push_rx(&[0x03]); // bl_ver value
    assert_eq!(ext::bl_ver(&mut t).unwrap(), Some(0x03));

    t.push_rx(&[0x05]); // version value
    assert_eq!(ext::version(&mut t).unwrap(), Some(0x05));

    assert_eq!(t.written, vec![0xfe, 0xff]);
}

#[test]
fn bl_ver_and_version_not_supported_sentinel() {
    // mtkclient documents that the device echoes the cmd byte itself
    // when it doesn't support the opcode — surface as None.
    let mut t = MockTransport::new(&[]);
    t.push_rx(&[0xfe]);
    assert_eq!(ext::bl_ver(&mut t).unwrap(), None);
    t.push_rx(&[0xff]);
    assert_eq!(ext::version(&mut t).unwrap(), None);
}

#[test]
fn read32_round_trip() {
    let mut t = MockTransport::new(&[]);
    // cmd 0xd4 echoed, then 4-byte addr echoed, 4-byte count echoed,
    // status u16 = 0, then count*4 data bytes (be u32 each), then status.
    let addr: u32 = 0x1000_0000;
    let count: u32 = 2;
    let mut rx = Vec::new();
    rx.push(0xd4); // echo
    rx.extend_from_slice(&addr.to_be_bytes());
    rx.extend_from_slice(&count.to_be_bytes());
    rx.extend_from_slice(&[0x00, 0x00]); // status OK
    rx.extend_from_slice(&0xdead_beefu32.to_be_bytes());
    rx.extend_from_slice(&0xcafe_babeu32.to_be_bytes());
    rx.extend_from_slice(&[0x00, 0x00]); // trailing status
    t.push_rx(&rx);

    let words = ext::read32(&mut t, addr, count).expect("read32");
    assert_eq!(words, vec![0xdead_beef, 0xcafe_babe]);

    let mut want = vec![0xd4];
    want.extend_from_slice(&addr.to_be_bytes());
    want.extend_from_slice(&count.to_be_bytes());
    assert_eq!(t.written, want);
}

#[test]
fn read32_status_propagates() {
    let mut t = MockTransport::new(&[]);
    let mut rx = vec![0xd4];
    rx.extend_from_slice(&[0, 0, 0, 0]);
    rx.extend_from_slice(&[0, 0, 0, 1]);
    rx.extend_from_slice(&[0xab, 0xcd]); // bad status
    t.push_rx(&rx);
    let err = ext::read32(&mut t, 0, 1).unwrap_err();
    assert!(matches!(err, mediatek::brom::Error::Status(0xabcd)));
}

#[test]
fn read32_trailing_status_propagates() {
    // Inner status OK, payload OK, but the *trailing* status is non-zero.
    // If the wrapper dropped this read, the next opcode's echo verify
    // would consume these two bytes as garbage.
    let mut t = MockTransport::new(&[]);
    let mut rx = vec![0xd4];
    rx.extend_from_slice(&[0, 0, 0, 0]); // addr echo
    rx.extend_from_slice(&[0, 0, 0, 1]); // count echo
    rx.extend_from_slice(&[0, 0]); // inner status OK
    rx.extend_from_slice(&0xdead_beefu32.to_be_bytes());
    rx.extend_from_slice(&[0x12, 0x34]); // trailing status non-zero
    t.push_rx(&rx);
    let err = ext::read32(&mut t, 0, 1).unwrap_err();
    assert!(matches!(err, mediatek::brom::Error::Status(0x1234)));
}

#[test]
fn target_config_round_trip() {
    // 0xd8 echo, flags u32 BE, status u16. That's all on the wire (per
    // mtkclient). The flag bit assignments: bit 0 = DAA, bit 1 = SLA,
    // bit 2 = SBC.
    let mut t = MockTransport::new(&[]);
    let mut rx = vec![0xd8];
    rx.extend_from_slice(&0x0000_0007u32.to_be_bytes()); // DAA|SLA|SBC
    rx.extend_from_slice(&[0, 0]);
    t.push_rx(&rx);
    let cfg = ext::target_config(&mut t).unwrap();
    assert_eq!(cfg.bits(), 0x7);
    assert!(cfg.sbc_enabled());
    assert!(cfg.sla_enabled());
    assert!(cfg.daa_enabled());
}

#[test]
fn me_id_round_trip() {
    // 0xe1 echo, len u32=16, 16 payload bytes, status u16=0
    let mut t = MockTransport::new(&[]);
    let payload: [u8; 16] = [
        0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff,
        0x00,
    ];
    let mut rx = vec![0xe1];
    rx.extend_from_slice(&16u32.to_be_bytes());
    rx.extend_from_slice(&payload);
    rx.extend_from_slice(&[0, 0]);
    t.push_rx(&rx);
    let id = ext::me_id(&mut t).unwrap();
    assert_eq!(id.as_slice(), &payload);
}

#[test]
fn echo_mismatch_is_caught() {
    let mut t = MockTransport::new(&[]);
    t.push_rx(&[0x42]); // wrong echo for 0xfc
    let err = framing::send_echoed_byte(&mut t, 0xfc).unwrap_err();
    assert!(matches!(
        err,
        mediatek::brom::Error::BadEcho {
            sent: 0xfc,
            got: 0x42
        }
    ));
}

#[test]
fn multi_byte_echo_mismatch_caught_mid_sequence() {
    // send_echoed echoes byte-by-byte. A mismatch on byte 3 of 4
    // (e.g., a corrupted address dword) must surface, not be hidden by
    // the bytes that did match.
    let mut t = MockTransport::new(&[]);
    t.push_rx(&[0xaa, 0xbb, 0x00, 0xdd]); // byte 2 wrong
    let err = framing::send_echoed(&mut t, &[0xaa, 0xbb, 0xcc, 0xdd]).unwrap_err();
    assert!(matches!(
        err,
        mediatek::brom::Error::BadEcho {
            sent: 0xcc,
            got: 0x00
        }
    ));
}

#[test]
fn me_id_rejects_oversized_advertised_length() {
    // A bogus device returning len > N must be rejected rather than
    // truncated; an "ME ID" silently reduced from 64 bytes to 16 would
    // identify the device incorrectly.
    let mut t = MockTransport::new(&[]);
    let mut rx = vec![0xe1]; // echo
    rx.extend_from_slice(&64u32.to_be_bytes()); // claimed length 64, max 16
    t.push_rx(&rx);
    let err = ext::me_id(&mut t).unwrap_err();
    assert!(matches!(
        err,
        mediatek::brom::Error::BadLen { got: 64, max: 16 }
    ));
}

#[test]
fn read16_round_trip() {
    // cmd 0xd0 echoed, then 4-byte addr echoed, 4-byte count echoed,
    // status u16 = 0, then count*2 data bytes (be u16 each), then status.
    let mut t = MockTransport::new(&[]);
    let addr: u32 = 0x2000_0000;
    let count: u32 = 3;
    let mut rx = vec![0xd0];
    rx.extend_from_slice(&addr.to_be_bytes());
    rx.extend_from_slice(&count.to_be_bytes());
    rx.extend_from_slice(&[0x00, 0x00]);
    rx.extend_from_slice(&0xdeadu16.to_be_bytes());
    rx.extend_from_slice(&0xbeefu16.to_be_bytes());
    rx.extend_from_slice(&0xcafeu16.to_be_bytes());
    rx.extend_from_slice(&[0x00, 0x00]);
    t.push_rx(&rx);

    let words = ext::read16(&mut t, addr, count).expect("read16");
    assert_eq!(words, vec![0xdead, 0xbeef, 0xcafe]);

    let mut want = vec![0xd0];
    want.extend_from_slice(&addr.to_be_bytes());
    want.extend_from_slice(&count.to_be_bytes());
    assert_eq!(t.written, want);
}

#[test]
fn selftest_cross_check_passes_when_bytes_agree() {
    // Stitch the full selftest wire: handshake → hwcode → hw_sw_ver →
    // version → bl_ver → me_id (empty) → soc_id (empty) → target_config →
    // read32(0, 8) → read16(0, 16). Crucially, read32 and read16 are fed
    // *the same underlying byte stream*, so cross_check_ok must be true.
    let payload: [u8; 32] = [
        0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e,
        0x0f, 0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x1b, 0x1c, 0x1d,
        0x1e, 0x1f,
    ];

    let mut rx = Vec::new();
    rx.extend_from_slice(&HANDSHAKE_RX);
    rx.extend_from_slice(&[0xfd, 0x09, 0x92, 0xca, 0x00]); // hwcode
    rx.extend_from_slice(&[0xfc, 0x8a, 0x00, 0xca, 0x01, 0x00, 0x01, 0x00, 0x00]); // hw_sw_ver
    rx.extend_from_slice(&[0xff]); // version (no echo)
    rx.extend_from_slice(&[0x03]); // bl_ver (no echo)
    rx.extend_from_slice(&[0xe1, 0, 0, 0, 0, 0, 0]); // me_id empty
    rx.extend_from_slice(&[0xe7, 0, 0, 0, 0, 0, 0]); // soc_id empty
    rx.extend_from_slice(&[0xd8, 0, 0, 0, 0x05, 0, 0]); // target_config flags=5
                                                        // read32(0, 8): cmd 0xd4, addr 0, count 8 (all big-endian echoes), status, 32 bytes, status
    rx.extend_from_slice(&[0xd4]);
    rx.extend_from_slice(&0u32.to_be_bytes());
    rx.extend_from_slice(&8u32.to_be_bytes());
    rx.extend_from_slice(&[0, 0]);
    rx.extend_from_slice(&payload);
    rx.extend_from_slice(&[0, 0]);
    // read16(0, 16): cmd 0xd0, addr 0, count 16, status, 32 bytes, status
    rx.extend_from_slice(&[0xd0]);
    rx.extend_from_slice(&0u32.to_be_bytes());
    rx.extend_from_slice(&16u32.to_be_bytes());
    rx.extend_from_slice(&[0, 0]);
    rx.extend_from_slice(&payload);
    rx.extend_from_slice(&[0, 0]);

    let mut t = MockTransport::new(&rx);
    let report = mediatek::brom::selftest(&mut t).expect("selftest");
    assert!(
        report.cross_check_ok(),
        "read32/read16 must agree on identical bytes"
    );
    assert_eq!(report.bytes_from_read32(), payload.to_vec());
    assert_eq!(report.bytes_from_read16(), payload.to_vec());
    assert_eq!(report.info.identity.hw_code.code, 0x0992);
    assert_eq!(report.info.target.bits(), 0x05);
    assert!(report.info.target.sbc_enabled());
    assert!(report.info.target.daa_enabled());
    assert!(!report.info.target.sla_enabled());
}

#[test]
fn selftest_cross_check_flags_disagreement() {
    // Same wire as above but read16 returns *different* bytes for the
    // same address. cross_check_ok must be false.
    let payload32: [u8; 32] = [0xaa; 32];
    let payload16: [u8; 32] = [0xbb; 32];

    let mut rx = Vec::new();
    rx.extend_from_slice(&HANDSHAKE_RX);
    rx.extend_from_slice(&[0xfd, 0x09, 0x92, 0xca, 0x00]);
    rx.extend_from_slice(&[0xfc, 0x8a, 0x00, 0xca, 0x01, 0x00, 0x01, 0x00, 0x00]);
    rx.extend_from_slice(&[0xff]);
    rx.extend_from_slice(&[0x03]);
    rx.extend_from_slice(&[0xe1, 0, 0, 0, 0, 0, 0]);
    rx.extend_from_slice(&[0xe7, 0, 0, 0, 0, 0, 0]);
    rx.extend_from_slice(&[0xd8, 0, 0, 0, 0, 0, 0]);
    rx.extend_from_slice(&[0xd4]);
    rx.extend_from_slice(&0u32.to_be_bytes());
    rx.extend_from_slice(&8u32.to_be_bytes());
    rx.extend_from_slice(&[0, 0]);
    rx.extend_from_slice(&payload32);
    rx.extend_from_slice(&[0, 0]);
    rx.extend_from_slice(&[0xd0]);
    rx.extend_from_slice(&0u32.to_be_bytes());
    rx.extend_from_slice(&16u32.to_be_bytes());
    rx.extend_from_slice(&[0, 0]);
    rx.extend_from_slice(&payload16);
    rx.extend_from_slice(&[0, 0]);

    let mut t = MockTransport::new(&rx);
    let report = mediatek::brom::selftest(&mut t).expect("selftest");
    assert!(!report.cross_check_ok());
}

#[test]
fn info_aggregates_identify_and_target_config() {
    let mut rx = Vec::new();
    rx.extend_from_slice(&HANDSHAKE_RX);
    rx.extend_from_slice(&[0xfd, 0x09, 0x92, 0xca, 0x00]);
    rx.extend_from_slice(&[0xfc, 0x8a, 0x00, 0xca, 0x01, 0x00, 0x01, 0x00, 0x00]);
    rx.extend_from_slice(&[0xff]);
    rx.extend_from_slice(&[0x03]);
    rx.extend_from_slice(&[0xe1, 0, 0, 0, 0, 0, 0]);
    rx.extend_from_slice(&[0xe7, 0, 0, 0, 0, 0, 0]);
    rx.extend_from_slice(&[0xd8, 0, 0, 0, 0x05, 0, 0]);

    let mut t = MockTransport::new(&rx);
    let info = mediatek::brom::info(&mut t).expect("info");
    assert_eq!(info.identity.hw_code.code, 0x0992);
    assert_eq!(info.target.bits(), 0x05);
}

#[test]
fn identify_aggregate() {
    // Stitch the wire for handshake → hwcode → hw_sw_ver → version → bl_ver
    // → me_id (empty) → soc_id (empty).
    let mut rx = Vec::new();
    rx.extend_from_slice(&HANDSHAKE_RX);
    // hwcode
    rx.extend_from_slice(&[0xfd, 0x09, 0x92, 0xca, 0x00]);
    // hw_sw_ver: echo + 4 be u16 (hw_sub, hw_ver, sw_ver, status)
    rx.extend_from_slice(&[0xfc, 0xca, 0x00, 0x80, 0x01, 0x00, 0x05, 0x00, 0x00]);
    // version: no echo, single byte
    rx.extend_from_slice(&[0x05]);
    // bl_ver: no echo, single byte
    rx.extend_from_slice(&[0x03]);
    // me_id: echo + length 0 + status
    rx.extend_from_slice(&[0xe1, 0, 0, 0, 0, 0, 0]);
    // soc_id: echo + length 0 + status
    rx.extend_from_slice(&[0xe7, 0, 0, 0, 0, 0, 0]);
    let mut t = MockTransport::new(&rx);
    let id: Identity = mediatek::brom::identify(&mut t).expect("identify");
    assert_eq!(id.hw_code.code, 0x0992);
    assert_eq!(id.hw_sw_ver.sw_ver, 0x0005);
    assert_eq!(id.bl_ver, Some(0x03));
    assert_eq!(id.version, Some(0x05));
    assert!(id.me_id.is_empty());
    assert!(id.soc_id.is_empty());
}

#[test]
fn identify_propagates_transport_error_from_me_id() {
    // unwrap_or_default() previously swallowed every error here. Now,
    // a transport error inside me_id must propagate so the caller knows
    // the wire is wedged rather than treating it as "device just doesn't
    // support that opcode".
    let mut rx = Vec::new();
    rx.extend_from_slice(&HANDSHAKE_RX);
    rx.extend_from_slice(&[0xfd, 0x09, 0x92, 0xca, 0x00]);
    rx.extend_from_slice(&[0xfc, 0xca, 0x00, 0x80, 0x01, 0x00, 0x05, 0x00, 0x00]);
    rx.extend_from_slice(&[0x05]); // version
    rx.extend_from_slice(&[0x03]); // bl_ver
                                   // me_id starts but the device hangs up before sending the length.
    rx.push(0xe1);
    let mut t = MockTransport::new(&rx);
    let err = mediatek::brom::identify(&mut t).unwrap_err();
    assert!(matches!(err, mediatek::brom::Error::Transport(_)));
}
