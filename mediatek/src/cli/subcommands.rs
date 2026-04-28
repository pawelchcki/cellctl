//! Read-only subcommand shims. Wire-format/invariant logic belongs in
//! `crate::brom`, not here — these are argv-parsing + retry + print.

use super::Globals;
use crate::argparse::parse_hex_u32;
use crate::brom::{self, Identity, Info, SelftestReport, TargetConfig, DEFAULT_BROM_REGION_LEN};
use crate::transport::usbfs::{self, UsbError, UsbfsBulk};
use alloc::string::String;
use alloc::vec::Vec;
use nolibc_rt::io::stdout_broken;
use rustix::fs::{fsync, open, Mode, OFlags};
use rustix::io::{write, Errno};
use rustix::thread::{nanosleep, Timespec};

/// Open the BROM device, run `op`, and on transport-level failure close the
/// fd and try again — mirroring mtkclient's `Preloader.init()` outer
/// reconnect loop. The FM350 BROM/preloader will EPROTO or stall on a stale
/// listen state from a prior open attempt; the only reliable recovery is
/// drop the file descriptor (releasing the claim), let the device settle,
/// and re-enumerate from scratch.
fn with_retry<F, R>(g: &Globals, op_name: &str, mut op: F) -> Result<R, ()>
where
    F: FnMut(&mut UsbfsBulk) -> Result<R, brom::Error<UsbError>>,
{
    // `find_first` pre-filters via sysfs (cached attribute reads, ~10 ms
    // per miss) instead of usbfs descriptor reads (~280 ms when the modem
    // is alive on the bus), so the loop is tight: 500 tries × 5 ms sleep
    // ≈ 2.5 s wall, plus whatever each failed open/transfer costs. That
    // comfortably spans the FM350 BROM listen window (which opens within
    // ~1 s of GPIO toggle) without burning multi-minute wall time when a
    // previous run left the USB endpoint half-wedged.
    const MAX_TRIES: u32 = 500;
    let mut last_op_err: Option<brom::Error<UsbError>> = None;
    let mut last_open_err: Option<UsbError> = None;
    for _ in 0..MAX_TRIES {
        let mut t = match open_transport(g) {
            Ok(t) => t,
            Err(e) => {
                last_open_err = Some(e);
                let req = Timespec {
                    tv_sec: 0,
                    tv_nsec: 5_000_000,
                };
                let _ = nanosleep(&req);
                continue;
            }
        };
        match op(&mut t) {
            Ok(r) => return Ok(r),
            Err(e) => {
                last_op_err = Some(e);
                drop(t);
                let req = Timespec {
                    tv_sec: 0,
                    tv_nsec: 5_000_000,
                };
                let _ = nanosleep(&req);
            }
        }
    }
    // Op-side failures are more diagnostic than open-side (they imply the
    // device opened at least once but spoke wrong). Prefer them.
    if let Some(e) = last_op_err {
        nolibc_rt::eprintln!(
            "mediatek: {} gave up after {} tries: {:?}",
            op_name,
            MAX_TRIES,
            e
        );
    } else if let Some(e) = last_open_err {
        nolibc_rt::eprintln!("mediatek: {} gave up: open failed: {:?}", op_name, e);
    } else {
        nolibc_rt::eprintln!("mediatek: {} gave up: device never appeared", op_name);
    }
    Err(())
}

fn open_transport(g: &Globals) -> Result<UsbfsBulk, UsbError> {
    // `--device` wins, then `--vid + --pid`, then auto-detect via
    // the `KNOWN_IDS` priority table. CLI parse already enforces that
    // `--vid` and `--pid` are set together (see `cli::run`), so reaching
    // this with only one of them set is impossible.
    match (g.device, g.vid_override, g.pid_override) {
        (Some((bus, dev)), _, _) => usbfs::open_address(bus, dev, g.timeout_ms),
        (None, Some(vid), Some(pid)) => usbfs::open_vid_pid(vid, pid, g.timeout_ms),
        (None, None, None) => usbfs::open_first(g.timeout_ms),
        (None, _, _) => unreachable!("cli::run validates --vid and --pid are paired"),
    }
}

pub fn identify(g: &Globals) -> isize {
    match with_retry(g, "identify", brom::identify) {
        Ok(id) => {
            print_identity(&id);
            0
        }
        Err(()) => 1,
    }
}

pub fn gettargetconfig(g: &Globals) -> isize {
    match with_retry(g, "gettargetconfig", brom::handshake_then_target_config) {
        Ok(cfg) => {
            print_target_config(&cfg);
            0
        }
        Err(()) => 1,
    }
}

/// `info` runs identify + gettargetconfig within a single open. The FM350
/// preloader disconnects shortly after the first handshake completes, so
/// invoking `identify` and `gettargetconfig` as separate processes only
/// works for the first one — by the second the device is gone. Bundling
/// keeps both reads inside one BROM listen window.
pub fn info(g: &Globals) -> isize {
    match with_retry(g, "info", brom::info) {
        Ok(info) => {
            print_info(&info);
            0
        }
        Err(()) => 1,
    }
}

/// `selftest` exercises every read-only opcode in one window and asserts
/// `read32` and `read16` agree on the same address. The cross-check logic
/// itself lives in [`brom::selftest`]; this function is just the print +
/// non-zero-exit shim.
pub fn selftest(g: &Globals) -> isize {
    let report = match with_retry(g, "selftest", brom::selftest) {
        Ok(r) => r,
        Err(()) => return 1,
    };
    print_selftest(&report)
}

/// Cap on `peek`/`peek16` reads. Sized so the response Vec stays under
/// half the 256 KiB heap (peek32 → 128 KiB at the cap, peek16 → 128 KiB
/// at the cap), leaving room for the rest of the BROM session. A typo
/// like `peek 0x0 4000000000` would otherwise OOM the bump allocator
/// before reaching the device.
const MAX_PEEK32_COUNT: u32 = DEFAULT_BROM_REGION_LEN / 4;
const MAX_PEEK16_COUNT: u32 = DEFAULT_BROM_REGION_LEN / 2;

pub fn peek(g: &Globals, args: &[String]) -> isize {
    let (addr, count) = match parse_addr_count(args, "peek") {
        Ok(p) => p,
        Err(code) => return code,
    };
    if count > MAX_PEEK32_COUNT {
        nolibc_rt::eprintln!(
            "mediatek: peek: count {} exceeds max {}",
            count,
            MAX_PEEK32_COUNT
        );
        return 2;
    }
    let words = match with_retry(g, "peek", |t| brom::handshake_then_read32(t, addr, count)) {
        Ok(w) => w,
        Err(()) => return 1,
    };
    for (i, w) in words.iter().enumerate() {
        if stdout_broken() {
            break;
        }
        let off = addr.wrapping_add((i as u32) * 4);
        nolibc_rt::println!("{:08x}: {:08x}", off, w);
    }
    0
}

pub fn peek16(g: &Globals, args: &[String]) -> isize {
    let (addr, count) = match parse_addr_count(args, "peek16") {
        Ok(p) => p,
        Err(code) => return code,
    };
    if count > MAX_PEEK16_COUNT {
        nolibc_rt::eprintln!(
            "mediatek: peek16: count {} exceeds max {}",
            count,
            MAX_PEEK16_COUNT
        );
        return 2;
    }
    let words = match with_retry(g, "peek16", |t| brom::handshake_then_read16(t, addr, count)) {
        Ok(w) => w,
        Err(()) => return 1,
    };
    for (i, w) in words.iter().enumerate() {
        if stdout_broken() {
            break;
        }
        let off = addr.wrapping_add((i as u32) * 2);
        nolibc_rt::println!("{:08x}: {:04x}", off, w);
    }
    0
}

pub fn dumpbrom(g: &Globals, args: &[String]) -> isize {
    if args.len() != 1 {
        nolibc_rt::eprintln!("mediatek: dumpbrom <path>");
        return 2;
    }
    let path = args[0].as_str();
    let len_words = DEFAULT_BROM_REGION_LEN / 4;
    let words = match with_retry(g, "dumpbrom", |t| {
        brom::handshake_then_read32(t, 0, len_words)
    }) {
        Ok(w) => w,
        Err(()) => return 1,
    };
    let mut bytes = Vec::with_capacity(words.len() * 4);
    for w in &words {
        bytes.extend_from_slice(&w.to_le_bytes());
    }
    let fd = match open(
        path,
        OFlags::WRONLY | OFlags::CREATE | OFlags::TRUNC | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR | Mode::RGRP | Mode::ROTH,
    ) {
        Ok(f) => f,
        Err(e) => {
            nolibc_rt::eprintln!("mediatek: open {}: {:?}", path, e);
            return 1;
        }
    };
    let mut off = 0;
    while off < bytes.len() {
        match write(&fd, &bytes[off..]) {
            Ok(0) => {
                nolibc_rt::eprintln!(
                    "mediatek: write {}: short write at {}/{}",
                    path,
                    off,
                    bytes.len()
                );
                return 1;
            }
            Ok(n) => off += n,
            Err(Errno::INTR) => continue,
            Err(e) => {
                nolibc_rt::eprintln!("mediatek: write {}: {:?}", path, e);
                return 1;
            }
        }
    }
    if let Err(e) = fsync(&fd) {
        nolibc_rt::eprintln!("mediatek: fsync {}: {:?}", path, e);
        return 1;
    }
    nolibc_rt::println!("wrote {} bytes to {}", off, path);
    0
}

fn parse_addr_count(args: &[String], cmd: &str) -> Result<(u32, u32), isize> {
    if args.len() != 2 {
        nolibc_rt::eprintln!("mediatek: {} <addr-hex> <count>", cmd);
        return Err(2);
    }
    let addr = parse_hex_u32(&args[0]).map_err(|_| {
        nolibc_rt::eprintln!("mediatek: {}: invalid hex addr", cmd);
        2isize
    })?;
    let count: u32 = args[1].parse().map_err(|_| {
        nolibc_rt::eprintln!("mediatek: {}: count must be u32", cmd);
        2isize
    })?;
    Ok((addr, count))
}

fn print_identity(id: &Identity) {
    nolibc_rt::println!("hw_code=0x{:04x}", id.hw_code.code);
    nolibc_rt::println!("hw_version=0x{:04x}", id.hw_code.version);
    nolibc_rt::println!("hw_sub=0x{:04x}", id.hw_sw_ver.hw_sub);
    nolibc_rt::println!("hw_ver=0x{:04x}", id.hw_sw_ver.hw_ver);
    nolibc_rt::println!("sw_ver=0x{:04x}", id.hw_sw_ver.sw_ver);
    match id.bl_ver {
        Some(v) => nolibc_rt::println!("bl_ver=0x{:02x}", v),
        None => nolibc_rt::println!("bl_ver=unsupported"),
    }
    match id.version {
        Some(v) => nolibc_rt::println!("version=0x{:02x}", v),
        None => nolibc_rt::println!("version=unsupported"),
    }
    nolibc_rt::println!("me_id={}", hex_string(&id.me_id));
    nolibc_rt::println!("soc_id={}", hex_string(&id.soc_id));
}

fn print_target_config(cfg: &TargetConfig) {
    nolibc_rt::println!("flags=0x{:08x}", cfg.bits());
    nolibc_rt::println!("sbc={}", cfg.sbc_enabled());
    nolibc_rt::println!("sla={}", cfg.sla_enabled());
    nolibc_rt::println!("daa={}", cfg.daa_enabled());
}

fn print_info(info: &Info) {
    print_identity(&info.identity);
    print_target_config(&info.target);
}

fn print_selftest(report: &SelftestReport) -> isize {
    print_info(&report.info);
    if report.cross_check_ok() {
        let n = report.words32.len() * 4;
        nolibc_rt::println!(
            "selftest: read32==read16 at 0x{:08x} ({} bytes) OK",
            report.addr,
            n
        );
    } else {
        nolibc_rt::eprintln!("selftest: read32 != read16 at 0x{:08x}", report.addr);
        nolibc_rt::eprintln!(
            "  read32 bytes: {}",
            hex_string(&report.bytes_from_read32())
        );
        nolibc_rt::eprintln!(
            "  read16 bytes: {}",
            hex_string(&report.bytes_from_read16())
        );
        return 1;
    }
    for (i, w) in report.words32.iter().enumerate() {
        if stdout_broken() {
            break;
        }
        let off = report.addr.wrapping_add((i as u32) * 4);
        nolibc_rt::println!("{:08x}: {:08x}", off, w);
    }
    0
}

fn hex_string(bytes: &[u8]) -> String {
    use core::fmt::Write;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{:02x}", b);
    }
    s
}
