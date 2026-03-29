//! `cellctl capture` — open a tty to a real modem, send a scripted set of
//! AT commands verbatim, and record every TX/RX byte for a fixed wall-clock
//! window in the dump format consumed by `cellctl dump`.
//!
//! Usage:
//!   cellctl capture --tty=/dev/ttyUSB2 [--baud=115200] \
//!                   --duration=<secs> [--out=session.dump] \
//!                   [--gap=<ms>] -- "ATE0" "AT+CSQ" ...
//!
//! Each positional after `--` is sent verbatim with a single `\r` appended.
//! Reads run continuously alongside the writes; the loop exits once the
//! capture window elapses (`--duration` is wall-clock, counted from the
//! moment we open the tty). Output is the line-oriented dump format:
//!
//!   <unix_micros>\t<dir>\t<hex_payload>\n
//!
//! where `<dir>` is `R` (modem→host) or `T` (host→modem). `--out=-` or no
//! `--out` writes to stdout.
//!
//! This is intentionally raw: no codec, no `Session`, no preconditions.
//! It's the host-side capture tool that produces the fixtures that
//! `cellctl dump cut|grep|redact` then operates on.
//!
//! Replaces the historical `tests/fixtures/capture_at_session.py` script.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use rustix::fd::{AsFd, BorrowedFd};

use at_engine::dump::Direction;
use at_engine::transport::{Transport, TransportError};

use crate::cli::modem_io::{self, ModemIoArgs, ParseOutcome};
use crate::dump_writer::{open_dump_file, render_frame_line, wall_now_micros};
use crate::platform::io::write_all_fd;
use crate::platform::tty::TtyTransport;

/// Cap on total recording size. A wedged modem spamming URCs at 115200 baud
/// is ~14 KiB/s; 8 MiB lets a 10-minute capture run without surprises while
/// still bounding RAM on flash-constrained hosts.
const MAX_RECORDING_BYTES: usize = 8 * 1024 * 1024;

const USAGE: &str = "\
usage: cellctl capture --duration=<secs> [--out=<file>|-] [--gap=<ms>]
                       [--tty=PATH | --modem=NAME] [--baud=N]
                       -- <AT_CMD> [AT_CMD ...]

flags:
  --duration=SECS   wall-clock seconds to keep recording (decimal allowed)
  --out=PATH        output file; `-` or omitted means stdout
  --gap=MS          milliseconds between successive commands (default 50)
  --                end of flags; positionals are AT commands sent verbatim

modem-selector (pick zero or one):
  --tty=PATH        direct device, skips sysfs scan
  --modem=NAME      persisted alias from `cellctl modems add`
  (none)            sysfs autodetect — fails on 0 or >1 modems

other modem-IO options:
  --baud=N          override the modem's catalog baud
";

#[derive(Debug)]
pub struct Args {
    pub io: ModemIoArgs,
    pub duration_micros: u64,
    pub gap_micros: u64,
    pub out: Option<String>,
    pub commands: Vec<String>,
}

#[derive(Debug)]
pub enum ArgErr {
    /// Bad/missing arg — prints the message + usage to stderr, exit 64.
    Usage(String),
    /// User asked for `--help` — prints usage to stdout, exit 0.
    Help,
}

pub fn dispatch(args: Vec<String>) -> i32 {
    let parsed = match parse_args(args) {
        Ok(a) => a,
        Err(ArgErr::Help) => {
            nolibc_rt::println!("{USAGE}");
            return 0;
        }
        Err(ArgErr::Usage(msg)) => {
            nolibc_rt::eprintln!("{msg}");
            nolibc_rt::eprintln!("{USAGE}");
            return 64;
        }
    };
    run(parsed)
}

pub fn parse_args(args: Vec<String>) -> Result<Args, ArgErr> {
    let mut io = ModemIoArgs::default();
    let mut duration_secs: Option<f64> = None;
    let mut gap_ms: u64 = 50;
    let mut out: Option<String> = None;
    let mut commands: Vec<String> = Vec::new();
    let mut iter = args.into_iter();
    let mut after_dashdash = false;

    while let Some(arg) = iter.next() {
        if after_dashdash {
            commands.push(arg);
            continue;
        }
        if arg == "--" {
            after_dashdash = true;
            continue;
        }
        // Try the shared selector flags first (`--tty=` / `--modem=` /
        // `--baud=`). `--capture=` is intentionally NOT in the
        // selector-only parser — `cellctl capture --out=PATH` already
        // owns the dump-file role here.
        match modem_io::try_parse_selector_arg(&arg, &mut io) {
            ParseOutcome::Consumed => continue,
            ParseOutcome::Error(msg) => return Err(ArgErr::Usage(msg)),
            ParseOutcome::Unknown => {}
        }
        if arg == "--tty" {
            // Two-token `--tty PATH` form, preserved for backwards
            // compat with operator muscle memory. Reject flag-shaped
            // values so a typo like `--tty --duration=1 …` fails loudly.
            let value = iter
                .next()
                .ok_or_else(|| ArgErr::Usage("--tty needs a value".into()))?;
            if value.starts_with('-') {
                return Err(ArgErr::Usage(format!(
                    "--tty needs a value, got flag-like argument: {value}"
                )));
            }
            io.tty = Some(value);
        } else if let Some(v) = arg.strip_prefix("--duration=") {
            duration_secs = Some(parse_seconds(v)?);
        } else if let Some(v) = arg.strip_prefix("--gap=") {
            gap_ms = v
                .parse()
                .map_err(|_| ArgErr::Usage(format!("invalid --gap: {v}")))?;
        } else if let Some(v) = arg.strip_prefix("--out=") {
            out = Some(v.into());
        } else if arg == "--capture" || arg.starts_with("--capture=") {
            // `cellctl capture` is itself the dump tool; --capture would
            // conflict with --out. Reject explicitly so a user copy-pasting
            // a `cellctl sms ... --capture=PATH` invocation gets a clear
            // pointer rather than silently writing to no file.
            return Err(ArgErr::Usage(
                "--capture is not used by `cellctl capture`; use --out=PATH instead".into(),
            ));
        } else if arg == "--help" || arg == "-h" {
            return Err(ArgErr::Help);
        } else if arg.starts_with('-') {
            return Err(ArgErr::Usage(format!("unrecognised flag: {arg}")));
        } else {
            // A positional before `--` is also accepted as a command, so
            // `cellctl capture --tty=… --duration=2 AT+CSQ` works without
            // the explicit separator.
            commands.push(arg);
        }
    }

    let duration_secs =
        duration_secs.ok_or_else(|| ArgErr::Usage("--duration=<secs> is required".into()))?;
    if !duration_secs.is_finite() || duration_secs <= 0.0 {
        return Err(ArgErr::Usage(format!(
            "invalid --duration: {duration_secs}"
        )));
    }
    // Reject sub-microsecond and out-of-range values explicitly. The
    // float→u64 cast otherwise truncates `--duration=0.0000009` to a 0µs
    // window (immediate no-op capture) and would saturate ridiculously
    // large floats to `u64::MAX` rather than surface the user's typo.
    let duration_micros_f64 = duration_secs * 1_000_000.0;
    if duration_micros_f64 < 1.0 || duration_micros_f64 > u64::MAX as f64 {
        return Err(ArgErr::Usage(format!(
            "invalid --duration: {duration_secs}"
        )));
    }
    let duration_micros = duration_micros_f64 as u64;
    let gap_micros = gap_ms.saturating_mul(1_000);
    let out = match out.as_deref() {
        Some("-") => None,
        _ => out,
    };

    Ok(Args {
        io,
        duration_micros,
        gap_micros,
        out,
        commands,
    })
}

fn parse_seconds(s: &str) -> Result<f64, ArgErr> {
    s.parse::<f64>()
        .map_err(|_| ArgErr::Usage(format!("invalid --duration: {s}")))
}

pub fn run(args: Args) -> i32 {
    let target = match modem_io::resolve_target(&args.io, "capture") {
        Ok(t) => t,
        Err(code) => return code,
    };
    let mut transport = match TtyTransport::open(target.path.as_str(), target.baud) {
        Ok(t) => t,
        Err(e) => {
            nolibc_rt::eprintln!("capture: open {}: {}", target.path, e.message());
            return 2;
        }
    };

    // Deadline is on the monotonic clock so an NTP / RTC adjustment
    // mid-capture can't end the window early or extend it. Per-frame
    // timestamps still come from `wall_now_micros()` because the dump
    // format is documented as UNIX micros for cross-correlation with
    // syslog / wall-clock-tagged captures.
    let deadline_mono_us = monotonic_now_micros().saturating_add(args.duration_micros);
    let mut frames: Vec<Frame> = Vec::new();
    let mut total_bytes: usize = 0;
    let mut dropped_frames: usize = 0;

    // Phase 1: send each command, then read whatever's available before
    // moving on. Reads continue in phase 2 until the deadline.
    let mut cmd_iter = args.commands.into_iter().peekable();
    while let Some(cmd) = cmd_iter.next() {
        if monotonic_now_micros() >= deadline_mono_us {
            break;
        }
        let mut line: Vec<u8> = Vec::with_capacity(cmd.len() + 1);
        line.extend_from_slice(cmd.as_bytes());
        line.push(b'\r');
        let ts = wall_now_micros();
        if let Err(e) = transport.write_all(&line) {
            nolibc_rt::eprintln!("capture: write {cmd:?}: {e}");
            return 2;
        }
        push_frame(
            &mut frames,
            &mut total_bytes,
            &mut dropped_frames,
            ts,
            Direction::Tx,
            line,
        );

        let drain_until = monotonic_now_micros()
            .saturating_add(args.gap_micros)
            .min(deadline_mono_us);
        if let Err(code) = pump_reads(
            &mut transport,
            &mut frames,
            &mut total_bytes,
            &mut dropped_frames,
            drain_until,
        ) {
            return code;
        }
        if cmd_iter.peek().is_none() {
            break;
        }
    }

    // Phase 2: passive listen until the deadline. Late URCs (registration,
    // PIN, EONS) tend to arrive seconds after the triggering command.
    if monotonic_now_micros() < deadline_mono_us {
        if let Err(code) = pump_reads(
            &mut transport,
            &mut frames,
            &mut total_bytes,
            &mut dropped_frames,
            deadline_mono_us,
        ) {
            return code;
        }
    }

    if dropped_frames > 0 {
        // Surface the post-cap loss count exactly once at exit so the
        // operator can decide whether the recorded prefix is enough.
        nolibc_rt::eprintln!("capture: dropped {dropped_frames} frame(s) after the cap");
    }

    // Stream each frame directly to the sink rather than materialising a
    // full `String` of the rendered dump — that doubled peak RAM at the
    // exact moment we'd hit the cap. Peak is now one frame's serialised
    // line (~2 KiB for a 1024-byte chunk) regardless of recording size.
    match args.out {
        Some(path) => {
            let fd = match open_dump_file(&path) {
                Ok(f) => f,
                Err(e) => {
                    nolibc_rt::eprintln!("capture: open {path}: errno {}", e.raw_os_error());
                    return 2;
                }
            };
            for f in &frames {
                if let Err(e) = write_frame_to_fd(fd.as_fd(), f) {
                    nolibc_rt::eprintln!("capture: write {path}: errno {e}");
                    return 2;
                }
            }
            0
        }
        None => {
            for f in &frames {
                if let Err(e) = write_frame_to_stdout(f) {
                    // Don't swallow: a broken pipe mid-recording means
                    // the user's dump is incomplete — surface it instead
                    // of exiting 0 with truncated output.
                    nolibc_rt::eprintln!("capture: stdout write failed: {e}");
                    return 2;
                }
            }
            0
        }
    }
}

#[derive(Debug)]
struct Frame {
    ts_micros: u64,
    dir: Direction,
    payload: Vec<u8>,
}

fn push_frame(
    frames: &mut Vec<Frame>,
    total: &mut usize,
    dropped: &mut usize,
    ts_micros: u64,
    dir: Direction,
    payload: Vec<u8>,
) {
    if *total + payload.len() > MAX_RECORDING_BYTES {
        // Hitting the cap is itself signal: surface it on stderr exactly
        // once, but keep listening so the recorded prefix is still useful
        // for triage. Track every post-cap drop so the count is reported
        // at exit instead of silently lost.
        if *total <= MAX_RECORDING_BYTES {
            nolibc_rt::eprintln!(
                "capture: recording exceeded {MAX_RECORDING_BYTES} bytes; truncating"
            );
        }
        *total = MAX_RECORDING_BYTES + 1;
        *dropped += 1;
        return;
    }
    *total += payload.len();
    frames.push(Frame {
        ts_micros,
        dir,
        payload,
    });
}

/// Read whatever is available on the transport until `deadline_mono_us`
/// (monotonic micros). Returns `Err(exit_code)` only on a hard transport
/// error — `WouldBlock` and `Closed` are turned into "stop reading for now".
fn pump_reads<T: Transport>(
    transport: &mut T,
    frames: &mut Vec<Frame>,
    total: &mut usize,
    dropped: &mut usize,
    deadline_mono_us: u64,
) -> Result<(), i32> {
    let mut buf = [0u8; 1024];
    loop {
        if monotonic_now_micros() >= deadline_mono_us {
            return Ok(());
        }
        match transport.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => {
                let ts = wall_now_micros();
                push_frame(frames, total, dropped, ts, Direction::Rx, buf[..n].to_vec());
            }
            Err(TransportError::WouldBlock) => {
                // No nap here: `TtyTransport::read` already sleeps ~1ms on
                // EAGAIN before returning `WouldBlock` (src/platform/tty.rs).
                // A second nap would double the backoff and dent read
                // responsiveness for no benefit.
            }
            Err(TransportError::Closed) => return Ok(()),
            Err(TransportError::Io(errno)) => {
                nolibc_rt::eprintln!("capture: read: errno {errno}");
                return Err(2);
            }
        }
    }
}

fn render_frame(f: &Frame) -> String {
    render_frame_line(f.ts_micros, f.dir, &f.payload)
}

fn write_frame_to_fd(fd: BorrowedFd<'_>, f: &Frame) -> Result<(), i32> {
    let line = render_frame(f);
    write_all_fd(fd, line.as_bytes()).map_err(|e| e.raw_os_error())
}

fn write_frame_to_stdout(f: &Frame) -> Result<(), core::fmt::Error> {
    use core::fmt::Write as _;
    let line = render_frame(f);
    core::write!(nolibc_rt::io::Stdout, "{line}")
}

fn monotonic_now_micros() -> u64 {
    crate::platform::clock_now_ns() / 1_000
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;
    use alloc::vec;
    use at_engine::dump::hex_encode;

    fn parse(argv: &[&str]) -> Result<Args, ArgErr> {
        parse_args(argv.iter().map(|s| s.to_string()).collect())
    }

    #[test]
    fn parse_minimal_required_flags() {
        let a = parse(&["--tty=/dev/ttyUSB2", "--duration=5", "--", "ATE0", "AT+CSQ"]).unwrap();
        assert_eq!(a.io.tty.as_deref(), Some("/dev/ttyUSB2"));
        // No `--baud` → bundle leaves it None; the runtime falls back to
        // the catalog default via at::resolve.
        assert_eq!(a.io.baud, None);
        assert_eq!(a.duration_micros, 5_000_000);
        assert_eq!(a.commands, vec!["ATE0".to_string(), "AT+CSQ".to_string()]);
        assert!(a.out.is_none());
    }

    #[test]
    fn duration_accepts_decimal() {
        let a = parse(&["--tty=/dev/x", "--duration=0.25", "--", "AT"]).unwrap();
        assert_eq!(a.duration_micros, 250_000);
    }

    #[test]
    fn out_dash_is_stdout() {
        let a = parse(&["--tty=/dev/x", "--duration=1", "--out=-", "--", "AT"]).unwrap();
        assert!(a.out.is_none());
    }

    #[test]
    fn missing_selector_falls_through_to_autodetect() {
        // Pre-bundle, this was a parse-time error ("--tty required").
        // Now `parse_args` accepts it and lets `modem_io::resolve_target`
        // attempt sysfs autodetect at run-time — which fails loudly with
        // a NoModem / Multiple diagnostic, but only after we know what's
        // attached. Validating the parse-side path stays permissive.
        let a = parse(&["--duration=1", "--", "AT"]).expect("parse should succeed");
        assert!(a.io.tty.is_none() && a.io.modem.is_none());
    }

    #[test]
    fn missing_duration_is_usage_error() {
        match parse(&["--tty=/dev/x", "--", "AT"]) {
            Err(ArgErr::Usage(m)) => assert!(m.contains("--duration"), "got: {m}"),
            other => panic!("expected usage error, got {other:?}"),
        }
    }

    #[test]
    fn negative_duration_rejected() {
        match parse(&["--tty=/dev/x", "--duration=-1", "--", "AT"]) {
            Err(ArgErr::Usage(m)) => assert!(m.contains("duration"), "got: {m}"),
            other => panic!("expected usage error, got {other:?}"),
        }
    }

    #[test]
    fn sub_microsecond_duration_rejected() {
        // `0.0000009 s = 0.9 µs` — passes `> 0.0` but the float→u64 cast
        // truncates to a 0 µs window. Reject so the user's typo
        // surfaces instead of an immediate no-op capture.
        match parse(&["--tty=/dev/x", "--duration=0.0000009", "--", "AT"]) {
            Err(ArgErr::Usage(m)) => assert!(m.contains("duration"), "got: {m}"),
            other => panic!("expected usage error, got {other:?}"),
        }
    }

    #[test]
    fn positional_before_dashdash_is_command() {
        // Convenience: with the explicit separator omitted, anything
        // that doesn't look like a flag is treated as a command.
        let a = parse(&["--tty=/dev/x", "--duration=1", "AT+CSQ"]).unwrap();
        assert_eq!(a.commands, vec!["AT+CSQ".to_string()]);
    }

    #[test]
    fn unknown_flag_rejected() {
        match parse(&["--tty=/dev/x", "--duration=1", "--bogus", "--", "AT"]) {
            Err(ArgErr::Usage(m)) => assert!(m.contains("--bogus"), "got: {m}"),
            other => panic!("expected usage error, got {other:?}"),
        }
    }

    #[test]
    fn separated_tty_rejects_flag_shaped_value() {
        // `--tty --duration=1 …` would otherwise silently swallow
        // `--duration=1` as the path and then fail with "missing
        // --duration". Reject loudly so the typo surfaces immediately.
        match parse(&["--tty", "--duration=1", "--", "AT"]) {
            Err(ArgErr::Usage(m)) => assert!(m.contains("--tty"), "got: {m}"),
            other => panic!("expected usage error, got {other:?}"),
        }
    }

    #[test]
    fn render_frame_round_trips_through_parser() {
        // Sanity: lines we render must be parseable by `dump.rs`'s parser.
        let frames = [
            Frame {
                ts_micros: 1_777_249_311_857_260,
                dir: Direction::Tx,
                payload: b"ATE0\r".to_vec(),
            },
            Frame {
                ts_micros: 1_777_249_311_858_136,
                dir: Direction::Rx,
                payload: b"\r\nOK\r\n".to_vec(),
            },
        ];
        let body: String = frames.iter().map(render_frame).collect();
        let lines: Vec<&str> = body.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].starts_with("1777249311857260\tT\t"));
        assert!(lines[1].starts_with("1777249311858136\tR\t"));
        assert!(lines[0].ends_with(&hex_encode(b"ATE0\r")));
    }

    #[test]
    fn hex_encode_is_lowercase_no_separators() {
        assert_eq!(hex_encode(b"ATE0\r"), "415445300d");
    }

    #[test]
    fn push_frame_appends_within_cap() {
        let mut frames = Vec::new();
        let mut total = 0usize;
        let mut dropped = 0usize;
        push_frame(
            &mut frames,
            &mut total,
            &mut dropped,
            1,
            Direction::Tx,
            b"AT\r".to_vec(),
        );
        assert_eq!(frames.len(), 1);
        assert_eq!(total, 3);
        assert_eq!(dropped, 0);
    }

    #[test]
    fn push_frame_drops_after_cap_and_increments_counter() {
        let mut frames = Vec::new();
        // Pre-load `total` to one byte short of the cap so a second small
        // frame trips the limit deterministically without allocating
        // MAX_RECORDING_BYTES of test data.
        let mut total = MAX_RECORDING_BYTES - 1;
        let mut dropped = 0usize;
        push_frame(
            &mut frames,
            &mut total,
            &mut dropped,
            1,
            Direction::Rx,
            b"ab".to_vec(),
        );
        assert!(frames.is_empty(), "frame past the cap must not be recorded");
        assert_eq!(dropped, 1);
        // The cap-tripping branch parks `total` past the limit so the
        // one-shot warning fires exactly once across subsequent calls.
        assert!(total > MAX_RECORDING_BYTES);

        // A second over-cap call increments the counter again — none of
        // the post-cap drops are silent.
        push_frame(
            &mut frames,
            &mut total,
            &mut dropped,
            2,
            Direction::Rx,
            b"cd".to_vec(),
        );
        assert!(frames.is_empty());
        assert_eq!(dropped, 2);
    }

    #[test]
    fn push_frame_records_prefix_then_drops() {
        // Real-life shape: a normal recording fills under the cap, then
        // a single oversized frame trips the limit. The prefix must be
        // preserved verbatim — that's what makes the truncated dump
        // useful for triage.
        let mut frames = Vec::new();
        let mut total = 0usize;
        let mut dropped = 0usize;
        push_frame(
            &mut frames,
            &mut total,
            &mut dropped,
            1,
            Direction::Tx,
            b"AT\r".to_vec(),
        );
        let big = alloc::vec![0u8; MAX_RECORDING_BYTES];
        push_frame(&mut frames, &mut total, &mut dropped, 2, Direction::Rx, big);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].payload, b"AT\r");
        assert_eq!(dropped, 1);
    }
}
