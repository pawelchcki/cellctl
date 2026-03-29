//! Shared CLI-arg bundle for any subcommand that opens a modem and
//! optionally records the AT traffic.
//!
//! `cellctl at`, `cellctl sms`, and `cellctl ussd` all need the same
//! three things on the way in:
//!   --tty=PATH | --modem=NAME    — modem selector (or autodetect)
//!   --baud=N                     — optional baud override
//!   --capture=PATH               — optional dump-format recording
//!
//! Centralising the parser, the resolver wrapper, and the dump-sink
//! opener here keeps the help text, error phrasing, and selector
//! precedence rules identical across subcommands without each
//! subcommand reinventing them.

use alloc::string::String;

use crate::cli::subcommands::at::{self as at_cli, AtError, Selector, Target};
use crate::dump_writer::FileDumpSink;

/// `--tty` / `--modem` / `--baud` / `--capture`. Subcommands embed
/// this in their own `Args` shape, call [`try_parse_arg`] for each
/// argv token, and then [`resolve_target`] / [`open_capture_sink`]
/// when they're ready to open the modem.
#[derive(Debug, Default, Eq, PartialEq)]
pub struct ModemIoArgs {
    pub tty: Option<String>,
    pub modem: Option<String>,
    pub baud: Option<u32>,
    pub capture: Option<String>,
}

/// Outcome of feeding one argv token to [`try_parse_arg`].
#[derive(Debug, Eq, PartialEq)]
pub enum ParseOutcome {
    /// The token was a recognised modem-IO flag and has been recorded.
    Consumed,
    /// The token didn't look like any modem-IO flag — caller should
    /// try its own parser.
    Unknown,
    /// The token looked like a modem-IO flag but the value was
    /// malformed (e.g. `--baud=abc`). Caller prints the message and
    /// exits 64.
    Error(String),
}

/// `=`-form parser for the modem-selector flags only
/// (`--tty=` / `--modem=` / `--baud=`). Useful for subcommands like
/// `cellctl capture` that already own a dump-output flag of their own
/// (`--out=`) and shouldn't accept `--capture=`.
pub fn try_parse_selector_arg(arg: &str, m: &mut ModemIoArgs) -> ParseOutcome {
    if let Some(v) = arg.strip_prefix("--tty=") {
        m.tty = Some(v.into());
        ParseOutcome::Consumed
    } else if let Some(v) = arg.strip_prefix("--modem=") {
        m.modem = Some(v.into());
        ParseOutcome::Consumed
    } else if let Some(v) = arg.strip_prefix("--baud=") {
        match v.parse::<u32>() {
            Ok(0) => ParseOutcome::Error("--baud must be > 0".into()),
            Ok(n) => {
                m.baud = Some(n);
                ParseOutcome::Consumed
            }
            Err(_) => ParseOutcome::Error(alloc::format!("invalid --baud: {v}")),
        }
    } else {
        ParseOutcome::Unknown
    }
}

/// `=`-form parser for `--capture=PATH` only. Split out so a
/// subcommand whose own output flag is the dump file (e.g.
/// `cellctl capture --out=PATH`) can skip this parser and reject
/// `--capture` upstream rather than silently absorb it into the bundle.
pub fn try_parse_capture_arg(arg: &str, m: &mut ModemIoArgs) -> ParseOutcome {
    if let Some(v) = arg.strip_prefix("--capture=") {
        if v.is_empty() {
            ParseOutcome::Error("--capture: empty path".into())
        } else {
            m.capture = Some(v.into());
            ParseOutcome::Consumed
        }
    } else {
        ParseOutcome::Unknown
    }
}

/// Composite parser: tries selector flags first, then `--capture`. The
/// stateless `=`-only shape lines up with how `cellctl sms`,
/// `cellctl ussd`, and `cellctl bringup` consume argv; subcommands
/// with a richer parser (`cellctl at`, two-token `--tty PATH` form)
/// stay on their own implementation.
pub fn try_parse_arg(arg: &str, m: &mut ModemIoArgs) -> ParseOutcome {
    match try_parse_selector_arg(arg, m) {
        ParseOutcome::Consumed => return ParseOutcome::Consumed,
        ParseOutcome::Error(e) => return ParseOutcome::Error(e),
        ParseOutcome::Unknown => {}
    }
    try_parse_capture_arg(arg, m)
}

/// Resolve the selector flags into a concrete tty path + baud.
///
/// Delegates to `at::resolve` so the autodetect / alias-lookup
/// precedence and the obscured-detection warnings are identical
/// across `cellctl at`, `cellctl sms`, and `cellctl ussd`.
///
/// `prog` is the subcommand name (`"sms"`, `"ussd"`, …) used as the
/// prefix on the human-readable error / warning lines, so an operator
/// looking at stderr can tell which subcommand emitted the diagnostic.
/// Returns the exit code on the error branch (64 for usage / parse,
/// 2 for everything else) so the caller can `?` straight back out.
pub fn resolve_target(m: &ModemIoArgs, prog: &str) -> Result<Target, i32> {
    let selector = match (m.tty.as_deref(), m.modem.as_deref()) {
        (Some(_), Some(_)) => {
            nolibc_rt::eprintln!("{prog}: --tty is exclusive with --modem");
            return Err(64);
        }
        (Some(p), None) => Selector::Tty(p.into()),
        (None, Some(name)) => Selector::Alias(name.into()),
        (None, None) => Selector::Auto,
    };
    match at_cli::resolve(&selector, m.baud) {
        Ok((target, obscuring)) => {
            for w in &obscuring {
                nolibc_rt::eprintln!(
                    "{prog}: warning: detection blocked at {:?} {} (errno {}); other modems may be present",
                    w.step,
                    w.path,
                    w.errno
                );
            }
            Ok(target)
        }
        Err(AtError::Usage(msg)) => {
            nolibc_rt::eprintln!("{prog}: {msg}");
            Err(64)
        }
        Err(e) => {
            nolibc_rt::eprintln!("{prog}: {}", e.message());
            Err(2)
        }
    }
}

/// Open the capture sink if `--capture=PATH` was set, otherwise
/// return `Ok(None)`. Errors print a `{prog}: open capture {path}`
/// line on stderr and return exit code 2.
pub fn open_capture_sink(m: &ModemIoArgs, prog: &str) -> Result<Option<FileDumpSink>, i32> {
    let Some(path) = m.capture.as_deref() else {
        return Ok(None);
    };
    match FileDumpSink::create(path) {
        Ok(sink) => Ok(Some(sink)),
        Err(e) => {
            nolibc_rt::eprintln!("{prog}: open capture {path}: errno {}", e.raw_os_error());
            Err(2)
        }
    }
}

/// Canonical help text for the four shared flags. Subcommands
/// concatenate this into their own usage strings so the docs don't
/// drift between subcommands as flags evolve.
pub const HELP_LINES: &str = "\
modem-selector (pick zero or one):
  --tty=PATH       direct device, skips sysfs scan
  --modem=NAME     persisted alias from `cellctl modems add`
  (none)           sysfs autodetect — fails on 0 or >1 modems

other modem-IO options:
  --baud=N         override the modem's catalog baud
  --capture=PATH   tee every TX/RX byte into PATH (cellctl-dump format)";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_each_flag() {
        let mut m = ModemIoArgs::default();
        assert_eq!(
            try_parse_arg("--tty=/dev/ttyUSB2", &mut m),
            ParseOutcome::Consumed
        );
        assert_eq!(m.tty.as_deref(), Some("/dev/ttyUSB2"));

        let mut m = ModemIoArgs::default();
        assert_eq!(
            try_parse_arg("--modem=play", &mut m),
            ParseOutcome::Consumed
        );
        assert_eq!(m.modem.as_deref(), Some("play"));

        let mut m = ModemIoArgs::default();
        assert_eq!(try_parse_arg("--baud=9600", &mut m), ParseOutcome::Consumed);
        assert_eq!(m.baud, Some(9600));

        let mut m = ModemIoArgs::default();
        assert_eq!(
            try_parse_arg("--capture=/tmp/x.dump", &mut m),
            ParseOutcome::Consumed
        );
        assert_eq!(m.capture.as_deref(), Some("/tmp/x.dump"));
    }

    #[test]
    fn passes_through_unknown_flag() {
        let mut m = ModemIoArgs::default();
        assert_eq!(
            try_parse_arg("--from=+48555", &mut m),
            ParseOutcome::Unknown
        );
        // Unknown flag must NOT mutate the bundle.
        assert!(m.tty.is_none() && m.modem.is_none() && m.baud.is_none() && m.capture.is_none());
    }

    #[test]
    fn rejects_zero_baud() {
        let mut m = ModemIoArgs::default();
        match try_parse_arg("--baud=0", &mut m) {
            ParseOutcome::Error(_) => {}
            other => panic!("expected Error, got {other:?}"),
        }
    }

    #[test]
    fn rejects_non_numeric_baud() {
        let mut m = ModemIoArgs::default();
        match try_parse_arg("--baud=fast", &mut m) {
            ParseOutcome::Error(_) => {}
            other => panic!("expected Error, got {other:?}"),
        }
    }

    #[test]
    fn rejects_empty_capture_path() {
        let mut m = ModemIoArgs::default();
        match try_parse_arg("--capture=", &mut m) {
            ParseOutcome::Error(_) => {}
            other => panic!("expected Error, got {other:?}"),
        }
    }
}
