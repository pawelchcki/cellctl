//! Compat tests against captured `mtk_main.py` runs.
//!
//! Each fixture under `tests/fixtures/mtk-fm350-*.log` is a distilled
//! mtkclient log: the preloader's printed identification fields for a real
//! FM350. The test parses the log to extract the values mtkclient
//! decoded, then synthesizes the BROM byte stream the device would have
//! sent to produce those values, and asserts our `identify()` /
//! `target_config()` decode the same way.
//!
//! What this catches: drift in field semantics — bit layout of
//! `target_config`, byte order of `hw_code` / `hw_sw_ver`, length framing
//! of `me_id`, status decoding. If we change a wrapper to interpret bytes
//! differently from mtkclient, this test fires.
//!
//! What this does NOT catch: drift in the wire format itself. We
//! synthesize the bytes from the parsed values, so a change to either
//! mtkclient's framing OR ours wouldn't be visible — both sides would
//! shift together. To catch that, we'd need real captured TX/RX hex from
//! `mtk --debugmode` (see `tests/fixtures/README.md`).
//!
//! Run with `cargo test --no-default-features --features testing`.

#![cfg(feature = "testing")]

use mediatek::brom::{self, Error, Identity, TargetConfig};
use mediatek::transport::Transport;
use std::collections::VecDeque;
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Default)]
struct MockTransport {
    written: Vec<u8>,
    rx: VecDeque<u8>,
}

impl MockTransport {
    fn new(rx: Vec<u8>) -> Self {
        Self {
            written: Vec::new(),
            rx: rx.into(),
        }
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

/// Values mtkclient printed for one device. All fields are required;
/// missing any of them means the fixture is malformed.
#[derive(Debug)]
struct Fixture {
    name: String,
    hw_code: u16,       // "HW code: 0xNNN"
    hw_version: u16,    // "HW version: 0xNNN"  (top-level, not the hwcode pair's version field)
    target_config: u32, // "Target config: 0xN"
    sbc: bool,
    sla: bool,
    daa: bool,
    hw_subcode: u16, // "HW subcode: 0xNNNN"
    hw_ver: u16,     // "HW Ver: 0xNNNN"
    sw_ver: u16,     // "SW Ver: 0xN"
    me_id: [u8; 16], // "ME_ID: <32 hex chars>"
}

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn load_all_fixtures() -> Vec<Fixture> {
    let mut out = Vec::new();
    for entry in fs::read_dir(fixtures_dir()).expect("read fixtures dir") {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if !name.starts_with("mtk-") || !name.ends_with(".log") {
            continue;
        }
        let text = fs::read_to_string(&path).expect("read log");
        out.push(parse_fixture(&name, &text));
    }
    assert!(!out.is_empty(), "no mtk-*.log fixtures found");
    out
}

fn parse_fixture(name: &str, text: &str) -> Fixture {
    let find = |prefix: &str| -> String {
        text.lines()
            .find_map(|l| l.split_once(prefix).map(|(_, v)| v.trim().to_string()))
            .unwrap_or_else(|| panic!("{}: missing field with prefix {:?}", name, prefix))
    };
    let parse_hex = |s: &str, label: &str| -> u64 {
        let stripped = s
            .strip_prefix("0x")
            .or_else(|| s.strip_prefix("0X"))
            .unwrap_or(s);
        u64::from_str_radix(stripped, 16)
            .unwrap_or_else(|e| panic!("{}: bad hex for {}: {} ({})", name, label, s, e))
    };
    let parse_bool = |s: &str, label: &str| -> bool {
        match s.trim() {
            "True" => true,
            "False" => false,
            other => panic!("{}: bad bool for {}: {}", name, label, other),
        }
    };

    let hw_code = parse_hex(&find("HW code:"), "hw_code") as u16;
    let hw_version = parse_hex(&find("HW version:"), "hw_version") as u16;
    let target_config = parse_hex(&find("Target config:"), "target_config") as u32;
    let sbc = parse_bool(&find("SBC enabled:"), "sbc");
    let sla = parse_bool(&find("SLA enabled:"), "sla");
    let daa = parse_bool(&find("DAA enabled:"), "daa");
    let hw_subcode = parse_hex(&find("HW subcode:"), "hw_subcode") as u16;
    let hw_ver = parse_hex(&find("HW Ver:"), "hw_ver") as u16;
    let sw_ver = parse_hex(&find("SW Ver:"), "sw_ver") as u16;

    let me_id_hex = find("ME_ID:");
    assert_eq!(
        me_id_hex.len(),
        32,
        "{}: ME_ID must be 32 hex chars, got {:?}",
        name,
        me_id_hex
    );
    let mut me_id = [0u8; 16];
    for (i, byte_slot) in me_id.iter_mut().enumerate() {
        let b = &me_id_hex[i * 2..i * 2 + 2];
        *byte_slot = u8::from_str_radix(b, 16)
            .unwrap_or_else(|_| panic!("{}: bad hex byte {} in ME_ID", name, b));
    }

    Fixture {
        name: name.to_string(),
        hw_code,
        hw_version,
        target_config,
        sbc,
        sla,
        daa,
        hw_subcode,
        hw_ver,
        sw_ver,
        me_id,
    }
}

/// Bytes the BROM would put on the wire for `identify()` against a device
/// in the state described by `f`. Mirrors mtkclient's expected protocol:
/// handshake-echo, then for each opcode the device echoes the cmd byte,
/// then emits the payload, then a status-OK trailer where applicable.
fn synth_identify_rx(f: &Fixture) -> Vec<u8> {
    let mut rx = Vec::new();
    // Handshake: device replies with bitwise-NOT of each byte we send.
    rx.extend_from_slice(&[!0xa0, !0x0a, !0x50, !0x05]);
    // hwcode (0xfd): echo + code(be u16) + version(be u16). Real BROMs put
    // the chip's "hw_version" field in the second u16; the log's top-level
    // "HW version: 0x0" line corresponds to that.
    rx.push(0xfd);
    rx.extend_from_slice(&f.hw_code.to_be_bytes());
    rx.extend_from_slice(&f.hw_version.to_be_bytes());
    // hw_sw_ver (0xfc): echo + hw_sub | hw_ver | sw_ver | status, all be u16.
    rx.push(0xfc);
    rx.extend_from_slice(&f.hw_subcode.to_be_bytes());
    rx.extend_from_slice(&f.hw_ver.to_be_bytes());
    rx.extend_from_slice(&f.sw_ver.to_be_bytes());
    rx.extend_from_slice(&[0, 0]);
    // version (0xff): no echo, single byte.
    rx.push(0x05);
    // bl_ver (0xfe): no echo, single byte.
    rx.push(0x03);
    // me_id (0xe1): echo + len(be u32)=16 + 16 payload bytes + status u16=0.
    rx.push(0xe1);
    rx.extend_from_slice(&16u32.to_be_bytes());
    rx.extend_from_slice(&f.me_id);
    rx.extend_from_slice(&[0, 0]);
    // soc_id (0xe7): mtkclient's preloader output didn't include a SoC ID
    // for this chip; emit empty (length 0 + status 0).
    rx.push(0xe7);
    rx.extend_from_slice(&0u32.to_be_bytes());
    rx.extend_from_slice(&[0, 0]);
    rx
}

fn synth_target_config_rx(f: &Fixture) -> Vec<u8> {
    let mut rx = Vec::new();
    rx.push(0xd8);
    rx.extend_from_slice(&f.target_config.to_be_bytes());
    rx.extend_from_slice(&[0, 0]); // status
    rx
}

#[test]
fn identify_matches_mtkclient_log() {
    for f in load_all_fixtures() {
        let mut t = MockTransport::new(synth_identify_rx(&f));
        let id: Identity = brom::identify(&mut t)
            .unwrap_or_else(|e: Error<MockErr>| panic!("{}: identify failed: {:?}", f.name, e));
        assert_eq!(id.hw_code.code, f.hw_code, "{}: hw_code", f.name);
        assert_eq!(
            id.hw_code.version, f.hw_version,
            "{}: hw_code.version",
            f.name
        );
        assert_eq!(id.hw_sw_ver.hw_sub, f.hw_subcode, "{}: hw_subcode", f.name);
        assert_eq!(id.hw_sw_ver.hw_ver, f.hw_ver, "{}: hw_ver", f.name);
        assert_eq!(id.hw_sw_ver.sw_ver, f.sw_ver, "{}: sw_ver", f.name);
        assert_eq!(id.me_id.as_slice(), &f.me_id, "{}: me_id", f.name);
        assert!(id.soc_id.is_empty(), "{}: soc_id should be empty", f.name);
    }
}

#[test]
fn target_config_matches_mtkclient_log() {
    for f in load_all_fixtures() {
        // Skip the handshake — target_config() assumes one happened.
        let mut rx = Vec::new();
        rx.extend_from_slice(&[!0xa0, !0x0a, !0x50, !0x05]);
        rx.extend_from_slice(&synth_target_config_rx(&f));
        let mut t = MockTransport::new(rx);
        brom::drive(mediatek_brom::Brom::handshake(), &mut t)
            .unwrap_or_else(|e| panic!("{}: handshake failed: {:?}", f.name, e));
        let cfg: TargetConfig = brom::ext::target_config(&mut t)
            .unwrap_or_else(|e| panic!("{}: target_config failed: {:?}", f.name, e));
        assert_eq!(cfg.bits(), f.target_config, "{}: flags", f.name);
        assert_eq!(cfg.sbc_enabled(), f.sbc, "{}: sbc bit", f.name);
        assert_eq!(cfg.sla_enabled(), f.sla, "{}: sla bit", f.name);
        assert_eq!(cfg.daa_enabled(), f.daa, "{}: daa bit", f.name);
    }
}

/// Sanity-check the fixture count itself — if someone deletes the
/// fixtures, the other tests would silently pass with zero iterations
/// (load_all_fixtures asserts non-empty, but this makes the count
/// explicit).
#[test]
fn at_least_two_fixtures_present() {
    let fixtures = load_all_fixtures();
    assert!(
        fixtures.len() >= 2,
        "expected at least 2 fixtures (one per ME_ID), got {}",
        fixtures.len()
    );
}
