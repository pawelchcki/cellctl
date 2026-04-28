//! Byte-level replay tests against captured usbmon traces.
//!
//! Each `tests/fixtures/usb/brom-*.usbmon` is a real `usbmon` text-mode
//! capture (`/sys/kernel/debug/usb/usbmon/Nt`) of an mtkclient run against
//! an FM350 in BROM/preloader mode. The test parses the trace, extracts
//! bulk URBs on the BROM device, builds a chronological RX byte stream,
//! and feeds it through our decoder. Assertions check the decoded
//! `Identity` / `TargetConfig` against the values mtkclient printed in
//! its paired log.
//!
//! What this catches that the synthesized-byte tests in
//! `upstream_compat.rs` cannot: real wire-format quirks.
//!
//!  - The device emits a "READY" prologue (`52` repeating, plus one
//!    `52454144` = "READA" packet) before the handshake echo. mtkclient
//!    retries `a0` until it sees `5f`. We strip the prologue here so our
//!    decoder starts at a clean handshake.
//!  - `0xfc` (hw_sw_ver) emits 8 bytes on the wire (4 u16: hw_sub,
//!    hw_ver, sw_ver, status — the fourth is `0x0000` on this device).
//!    The wrapper drains all four via `recv_status`, so the next opcode
//!    starts on a clean queue without any caller-side fixup.
//!
//! Run with `cargo test --no-default-features --features testing`.

#![cfg(feature = "testing")]

use mediatek::brom::{self, ext, Error};
use mediatek::transport::Transport;
use mediatek::transport::{
    CDC_CONTROL_LINE_STATE_VALUE, CDC_LINE_CODING_921600, CDC_LINE_CODING_9600,
};
use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::path::PathBuf;

#[derive(Debug)]
#[allow(dead_code)]
struct MockErr(String);

#[derive(Debug, Default)]
struct ReplayTransport {
    rx: VecDeque<u8>,
    written: Vec<u8>,
}

impl ReplayTransport {
    fn new(rx: Vec<u8>) -> Self {
        Self {
            rx: rx.into(),
            written: Vec::new(),
        }
    }
}

impl Transport for ReplayTransport {
    type Error = MockErr;
    fn read_exact(&mut self, buf: &mut [u8]) -> Result<(), Self::Error> {
        for slot in buf.iter_mut() {
            *slot = self
                .rx
                .pop_front()
                .ok_or_else(|| MockErr("rx underflow".into()))?;
        }
        Ok(())
    }
    fn write_all(&mut self, buf: &[u8]) -> Result<(), Self::Error> {
        self.written.extend_from_slice(buf);
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dir {
    Out,
    In,
}

#[derive(Debug, Clone)]
struct UrbEvent {
    dir: Dir,
    ep_key: String, // "Bi:1:056:1" — used to pick the BROM device
    bytes: Vec<u8>,
}

/// Parse one usbmon line and return an event if it carries data on a bulk
/// endpoint. Format (from `/sys/kernel/debug/usb/usbmon/Nt`):
///
///     <urb_id> <ts_us> <S|C> <type>:<bus>:<dev>:<ep> <status> <len> [= <hex bytes...>]
///
/// We only care about lines with `=` (carry data), and only on bulk
/// endpoints. For `Bo` (host→device), data is on `S` (submission). For
/// `Bi` (device→host), data is on `C` (completion).
fn parse_line(line: &str) -> Option<UrbEvent> {
    let mut parts = line.split_whitespace();
    let _urb_id = parts.next()?;
    let _ts = parts.next()?;
    let stage = parts.next()?; // "S" or "C"
    let ep = parts.next()?; // e.g. "Bi:1:056:1"
    if !ep.starts_with("Bi:") && !ep.starts_with("Bo:") {
        return None;
    }
    let dir = if ep.starts_with("Bi:") {
        Dir::In
    } else {
        Dir::Out
    };
    match (stage, dir) {
        ("S", Dir::Out) | ("C", Dir::In) => {}
        _ => return None,
    }
    // Skip status, length.
    let _status = parts.next()?;
    let _len = parts.next()?;
    let eq = parts.next()?;
    if eq != "=" {
        return None;
    }
    // Remaining tokens are space-separated hex words; concatenate.
    let mut bytes = Vec::new();
    for token in parts {
        if token.len() % 2 != 0 {
            return None;
        }
        for i in (0..token.len()).step_by(2) {
            let b = u8::from_str_radix(&token[i..i + 2], 16).ok()?;
            bytes.push(b);
        }
    }
    if bytes.is_empty() {
        return None;
    }
    Some(UrbEvent {
        dir,
        ep_key: ep.to_string(),
        bytes,
    })
}

/// Pick the bulk endpoint pair carrying mtkclient's BROM traffic.
///
/// Heuristic: of all `B[io]:bus:dev:ep` keys seen, pick the (bus, dev)
/// with the most events. mtkclient's chatter dwarfs anything else on the
/// USB bus during a brom session.
fn find_brom_device(events: &[UrbEvent]) -> (u32, u32) {
    let mut counts: BTreeMap<(u32, u32), usize> = BTreeMap::new();
    for ev in events {
        if let Some((bus, dev)) = parse_bus_dev(&ev.ep_key) {
            *counts.entry((bus, dev)).or_default() += 1;
        }
    }
    counts
        .into_iter()
        .max_by_key(|(_, c)| *c)
        .map(|(k, _)| k)
        .expect("no bulk URBs in trace")
}

fn parse_bus_dev(ep_key: &str) -> Option<(u32, u32)> {
    // ep_key is "Bi:<bus>:<dev>:<ep>"
    let mut it = ep_key.split(':');
    let _ = it.next()?; // "Bi" or "Bo"
    let bus: u32 = it.next()?.parse().ok()?;
    let dev: u32 = it.next()?.parse().ok()?;
    Some((bus, dev))
}

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/usb")
}

#[derive(Debug)]
struct Trace {
    /// Chronological RX bytes (device→host) on the BROM endpoint, with
    /// the boot-time "READY" prologue stripped.
    rx: Vec<u8>,
}

fn load_trace(name: &str) -> Trace {
    let path = fixtures_dir().join(name);
    let text = fs::read_to_string(&path).expect("read fixture");
    let events: Vec<UrbEvent> = text.lines().filter_map(parse_line).collect();
    assert!(!events.is_empty(), "{}: no bulk URBs parsed", name);
    let (bus, dev) = find_brom_device(&events);

    let mut rx_full = Vec::new();
    for ev in events {
        if !ev.ep_key.contains(&format!(":{}:", bus)) {
            continue;
        }
        if parse_bus_dev(&ev.ep_key) != Some((bus, dev)) {
            continue;
        }
        if ev.dir == Dir::In {
            rx_full.extend_from_slice(&ev.bytes);
        }
    }
    // Strip the READY prologue: the device emits 0x52 ('R'), and a
    // "READA" packet (52 45 41 44 41 / sometimes "READY"), as it boots
    // into BROM. Drop bytes until we see the handshake echo 0x5f.
    let cut = rx_full
        .iter()
        .position(|&b| b == 0x5f)
        .unwrap_or_else(|| panic!("{}: no handshake echo (0x5f) in RX stream", name));
    Trace {
        rx: rx_full[cut..].to_vec(),
    }
}

#[test]
fn parser_picks_brom_device_in_each_fixture() {
    for name in [
        "brom-gettargetconfig.usbmon",
        "brom-peek.usbmon",
        "brom-dumpbrom.usbmon",
        "brom-peek-with-auth-slice.usbmon",
    ] {
        let path = fixtures_dir().join(name);
        let text = fs::read_to_string(&path).expect("read");
        let events: Vec<UrbEvent> = text.lines().filter_map(parse_line).collect();
        assert!(!events.is_empty(), "{}: no events parsed", name);
        let (bus, dev) = find_brom_device(&events);
        // Bus is always 1 for the preloader/BROM channel (bus 2 is the
        // operational modem).
        assert_eq!(bus, 1, "{}: expected BROM on bus 1, got bus {}", name, bus);
        // Sanity: dev is non-zero and reasonable.
        assert!(dev > 0 && dev < 256, "{}: implausible dev {}", name, dev);
    }
}

#[test]
fn handshake_echo_present_in_each_fixture() {
    for name in [
        "brom-gettargetconfig.usbmon",
        "brom-peek.usbmon",
        "brom-dumpbrom.usbmon",
        "brom-peek-with-auth-slice.usbmon",
    ] {
        let trace = load_trace(name);
        // After stripping prologue, the four-byte handshake echo
        // 5f f5 af fa must lead the RX stream.
        assert!(
            trace.rx.starts_with(&[0x5f, 0xf5, 0xaf, 0xfa]),
            "{}: handshake echo missing or out of order; first 8 bytes: {:02x?}",
            name,
            &trace.rx[..trace.rx.len().min(8)]
        );
    }
}

#[test]
fn handshake_drives_cleanly_against_captured_rx() {
    for name in [
        "brom-gettargetconfig.usbmon",
        "brom-peek.usbmon",
        "brom-dumpbrom.usbmon",
        "brom-peek-with-auth-slice.usbmon",
    ] {
        let trace = load_trace(name);
        let mut t = ReplayTransport::new(trace.rx);
        brom::drive(mediatek_brom::Brom::handshake(), &mut t)
            .unwrap_or_else(|e: Error<MockErr>| panic!("{}: handshake: {:?}", name, e));
        // Our crate should have written exactly 4 bytes for the handshake.
        assert_eq!(
            t.written,
            vec![0xa0, 0x0a, 0x50, 0x05],
            "{}: handshake TX",
            name
        );
    }
}

#[test]
fn hwcode_decodes_to_0x992_on_each_fixture() {
    // Known: every fixture is the same chip (FM350, MT6890), hw_code 0x992.
    for name in [
        "brom-gettargetconfig.usbmon",
        "brom-peek.usbmon",
        "brom-dumpbrom.usbmon",
        "brom-peek-with-auth-slice.usbmon",
    ] {
        let trace = load_trace(name);
        let mut t = ReplayTransport::new(trace.rx);
        let brom_proto = brom::drive(mediatek_brom::Brom::handshake(), &mut t)
            .unwrap_or_else(|e: Error<MockErr>| panic!("{}: handshake: {:?}", name, e));
        let hw = brom::drive(brom_proto.hwcode(), &mut t)
            .unwrap_or_else(|e: Error<MockErr>| panic!("{}: hwcode: {:?}", name, e));
        assert_eq!(hw.code, 0x0992, "{}: hwcode", name);
    }
}

/// Captured CDC class control-OUT setup. Just enough to verify our
/// open-dance constants stay aligned with what mtkclient actually sent
/// against a working preloader.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CtrlSetup {
    request_type: u8,
    request: u8,
    value: u16,
    index: u16,
    length: u16,
    data: Vec<u8>,
}

/// Parse `Co:bus:dev:0` setup lines from a usbmon trace. Format:
///
///     <urb_id> <ts> S Co:<bus>:<dev>:<ep> s <bmRT> <bRq> <wValue> <wIdx> <wLen> <dataLen> [= <data>]
///
/// The `s` token marks a setup packet; we collect everything for class
/// requests (bmRequestType high bits == `0b01`).
fn parse_ctrl_setups(text: &str, bus: u32, dev: u32) -> Vec<CtrlSetup> {
    let mut out = Vec::new();
    for line in text.lines() {
        let mut it = line.split_whitespace();
        let _urb = it.next();
        let _ts = it.next();
        if it.next() != Some("S") {
            continue;
        }
        let ep = match it.next() {
            Some(e) => e,
            None => continue,
        };
        if !ep.starts_with("Co:") {
            continue;
        }
        if parse_bus_dev(ep) != Some((bus, dev)) {
            continue;
        }
        if it.next() != Some("s") {
            continue;
        }
        // 5 hex tokens for the setup packet.
        let bm = u8::from_str_radix(it.next().unwrap_or(""), 16).ok();
        let rq = u8::from_str_radix(it.next().unwrap_or(""), 16).ok();
        let val = u16::from_str_radix(it.next().unwrap_or(""), 16).ok();
        let idx = u16::from_str_radix(it.next().unwrap_or(""), 16).ok();
        let len = u16::from_str_radix(it.next().unwrap_or(""), 16).ok();
        let (Some(bm), Some(rq), Some(val), Some(idx), Some(len)) = (bm, rq, val, idx, len) else {
            continue;
        };
        // Consume <dataLen> token, then optional `=` and hex words.
        let _data_len = it.next();
        let mut data: Vec<u8> = Vec::new();
        if it.next() == Some("=") {
            for tok in it {
                if tok.len() % 2 != 0 {
                    break;
                }
                for i in (0..tok.len()).step_by(2) {
                    if let Ok(b) = u8::from_str_radix(&tok[i..i + 2], 16) {
                        data.push(b);
                    }
                }
            }
        }
        out.push(CtrlSetup {
            request_type: bm,
            request: rq,
            value: val,
            index: idx,
            length: len,
            data,
        });
    }
    out
}

/// Other replay tests strip the pre-handshake setup so the open-dance
/// constants (`CDC_LINE_CODING_*`, `CDC_CONTROL_LINE_STATE_VALUE`) are
/// not exercised. This test pins them against the captured trace so a
/// drift fires here before shipping a binary that EPROTOs on real
/// hardware.
#[test]
fn cdc_open_dance_matches_captured_trace() {
    let path = fixtures_dir().join("brom-gettargetconfig.usbmon");
    let text = fs::read_to_string(&path).expect("read fixture");
    let events: Vec<UrbEvent> = text.lines().filter_map(parse_line).collect();
    let (bus, dev) = find_brom_device(&events);

    let setups = parse_ctrl_setups(&text, bus, dev);
    let class_setups: Vec<&CtrlSetup> = setups
        .iter()
        .filter(|s| s.request_type & 0x60 == 0x20) // bmRequestType: class
        .collect();

    // Two SET_LINE_CODING + one SET_CONTROL_LINE_STATE, in that order.
    assert!(
        class_setups.len() >= 3,
        "captured trace missing CDC open dance: only {} class setups found",
        class_setups.len()
    );

    let lc1 = class_setups[0];
    assert_eq!(
        lc1.request, 0x20,
        "1st CDC class req should be SET_LINE_CODING"
    );
    assert_eq!(
        lc1.data, CDC_LINE_CODING_9600,
        "SET_LINE_CODING #1 payload drifted from captured 9600 8N1"
    );

    let lc2 = class_setups[1];
    assert_eq!(
        lc2.request, 0x20,
        "2nd CDC class req should be SET_LINE_CODING"
    );
    assert_eq!(
        lc2.data, CDC_LINE_CODING_921600,
        "SET_LINE_CODING #2 payload drifted from captured 921600 8N1"
    );

    let cls = class_setups[2];
    assert_eq!(
        cls.request, 0x22,
        "3rd CDC class req should be SET_CONTROL_LINE_STATE"
    );
    assert_eq!(
        cls.value, CDC_CONTROL_LINE_STATE_VALUE,
        "SET_CONTROL_LINE_STATE wValue drifted from captured DTR=0/RTS=1"
    );
    assert_eq!(cls.length, 0, "SET_CONTROL_LINE_STATE has no payload");
}

/// The READY-banner drain is what unblocks the bulk endpoint before the
/// handshake echo appears. The strip-prologue helper in [`load_trace`]
/// already encodes that "drain until 0x5f" rule for the protocol-layer
/// tests; this test makes the requirement explicit so a future change to
/// the drain logic in `UsbfsBulk::open` can't silently regress.
#[test]
fn ready_banner_present_before_handshake_echo() {
    let path = fixtures_dir().join("brom-gettargetconfig.usbmon");
    let text = fs::read_to_string(&path).expect("read fixture");
    let events: Vec<UrbEvent> = text.lines().filter_map(parse_line).collect();
    let (bus, dev) = find_brom_device(&events);

    let mut rx = Vec::new();
    for ev in events {
        if parse_bus_dev(&ev.ep_key) == Some((bus, dev)) && ev.dir == Dir::In {
            rx.extend_from_slice(&ev.bytes);
        }
    }

    let echo_pos = rx
        .iter()
        .position(|&b| b == 0x5f)
        .expect("trace has no 0x5f handshake echo");
    let prologue = &rx[..echo_pos];
    assert!(
        prologue
            .iter()
            .any(|&b| b == b'R' || b == b'E' || b == b'A' || b == b'D' || b == b'Y'),
        "expected READY banner bytes before 0x5f; prologue was {:02x?}",
        prologue
    );
}

/// Drive the full identify on the largest, cleanest capture: the
/// peek-with-auth slice. Verifies all decoded fields match the values
/// mtkclient printed for this exact device (ME_ID 354A...).
///
/// This test is the canary for wire-format drift: if mtkclient or the
/// device firmware changes how a field is laid out, this test fires.
#[test]
fn full_identify_replay_against_peek_with_auth() {
    let trace = load_trace("brom-peek-with-auth-slice.usbmon");
    let mut t = ReplayTransport::new(trace.rx);
    // Drive the upstream handshake + hwcode through the captured stream.
    let brom_proto = brom::drive(mediatek_brom::Brom::handshake(), &mut t).unwrap();
    let hw = brom::drive(brom_proto.hwcode(), &mut t).unwrap();
    assert_eq!(hw.code, 0x0992);
    assert_eq!(hw.version, 0x0000);

    // After hwcode, the captured trace shows mtkclient issuing a `d4`
    // (read32) of the WDT register at 0x10007000 and then `d8`
    // (target_config). To exercise our wrapper, we need to follow the
    // same opcode order. The trace then continues: read32(0x10007000,1),
    // target_config, bl_ver, version, hw_sw_ver, bl_ver again, me_id.
    //
    // We replay that exact sequence and assert each value.
    let wdt_words = ext::read32(&mut t, 0x10007000, 1).expect("read32 wdt");
    assert_eq!(wdt_words, vec![0x22000064], "WDT register read");

    let cfg = ext::target_config(&mut t).expect("target_config");
    assert_eq!(cfg.bits(), 0x5, "target_config flags");
    assert!(cfg.sbc_enabled());
    assert!(!cfg.sla_enabled());
    assert!(cfg.daa_enabled());

    // mtkclient queries bl_ver next; on this device it's 0x03.
    let bl = ext::bl_ver(&mut t).expect("bl_ver");
    assert_eq!(bl, Some(0x03), "bl_ver on this device");

    // `version` returns 0xff here, which equals the cmd byte — the
    // documented "not supported" sentinel, surfaced as None.
    let v = ext::version(&mut t).expect("version");
    assert_eq!(v, None, "version");

    // hw_sw_ver: device emits 4 be u16 — hw_sub, hw_ver, sw_ver, status.
    // Our wrapper drains all four (the trailing status was a missing
    // read until the replay test caught it).
    let v = ext::hw_sw_ver(&mut t).expect("hw_sw_ver");
    assert_eq!(v.hw_sub, 0x8a00);
    assert_eq!(v.hw_ver, 0xca01);
    assert_eq!(v.sw_ver, 0x0001);

    // mtkclient calls bl_ver a second time here.
    let bl2 = ext::bl_ver(&mut t).expect("bl_ver #2");
    assert_eq!(bl2, Some(0x03));

    let me_id = ext::me_id(&mut t).expect("me_id");
    assert_eq!(
        me_id.as_slice(),
        &[
            0x35, 0x4a, 0x24, 0xbc, 0x8f, 0x6d, 0x15, 0x2b, 0x34, 0x7f, 0xa8, 0xb3, 0xd8, 0x5c,
            0x57, 0xfb,
        ],
        "me_id bytes"
    );
}
