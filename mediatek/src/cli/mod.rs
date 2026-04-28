//! CLI dispatch.
//!
//! Parses argv via the inline `argparse` module (no `lexopt`, which would
//! pull in `std` — see CLAUDE.md). Returns a libc-style exit code.

use crate::argparse::{collect_args, parse_bus_dev, parse_hex_u16, Arg, ParseError, Parser};
use alloc::string::String;
use alloc::vec::Vec;

pub mod subcommands;

pub struct Globals {
    pub device: Option<(u16, u16)>,
    pub vid_override: Option<u16>,
    pub pid_override: Option<u16>,
    pub timeout_ms: u32,
}

/// Default per-bulk-transfer timeout. The FM350 preloader echoes the
/// handshake byte in <10 ms and a full 128 KiB BROM dump completes in
/// well under 1 s, so 1.5 s leaves headroom for a wedged transfer to
/// fail fast instead of stalling wedge recovery in `with_retry`.
const DEFAULT_TIMEOUT_MS: u32 = 1_500;

impl Default for Globals {
    fn default() -> Self {
        Self {
            device: None,
            vid_override: None,
            pid_override: None,
            timeout_ms: DEFAULT_TIMEOUT_MS,
        }
    }
}

impl Globals {
    fn new() -> Self {
        Self::default()
    }
}

enum Action {
    StoreNow(ValueDest, String),
    TakeValue(&'static str, ValueDest),
    Help,
    Positional(String),
    Unexpected(String),
}

enum ValueDest {
    Device,
    Vid,
    Pid,
    TimeoutMs,
}

/// # Safety
///
/// `argc`/`argv` must satisfy [`collect_args`]'s contract.
pub unsafe fn run(argc: isize, argv: *const *const u8) -> isize {
    let args = match unsafe { collect_args(argc, argv) } {
        Ok(a) => a,
        Err(_) => {
            nolibc_rt::eprintln!("mediatek: bad argv");
            return 2;
        }
    };
    let mut iter = Parser::new(args);
    let mut globals = Globals::new();
    let mut subcommand: Option<String> = None;
    let mut positional: Vec<String> = Vec::new();

    loop {
        let next_arg = match iter.next() {
            Ok(Some(a)) => a,
            Ok(None) => break,
            Err(e) => {
                report_parse_err(&e);
                return 2;
            }
        };
        // Borrow scope: extract everything we need from `Arg` in one
        // match, then drop the borrow before calling `iter.value()`.
        let action = match next_arg {
            Arg::Long("device", Some(v)) => Action::StoreNow(ValueDest::Device, v),
            Arg::Long("device", None) => Action::TakeValue("device", ValueDest::Device),
            Arg::Long("vid", Some(v)) => Action::StoreNow(ValueDest::Vid, v),
            Arg::Long("vid", None) => Action::TakeValue("vid", ValueDest::Vid),
            Arg::Long("pid", Some(v)) => Action::StoreNow(ValueDest::Pid, v),
            Arg::Long("pid", None) => Action::TakeValue("pid", ValueDest::Pid),
            Arg::Long("timeout-ms", Some(v)) => Action::StoreNow(ValueDest::TimeoutMs, v),
            Arg::Long("timeout-ms", None) => Action::TakeValue("timeout-ms", ValueDest::TimeoutMs),
            Arg::Long("help", _) | Arg::Short('h') => Action::Help,
            Arg::Value(v) => Action::Positional(v),
            Arg::Long(name, _) => {
                let mut m = String::from("--");
                m.push_str(name);
                Action::Unexpected(m)
            }
            Arg::Short(c) => {
                let mut m = String::from("-");
                m.push(c);
                Action::Unexpected(m)
            }
        };
        match action {
            Action::StoreNow(dest, v) => {
                if store(&mut globals, dest, v).is_err() {
                    return 2;
                }
            }
            Action::TakeValue(name, dest) => {
                let v = match iter.value() {
                    Ok(v) => v,
                    Err(_) => {
                        nolibc_rt::eprintln!("mediatek: --{}: missing value", name);
                        return 2;
                    }
                };
                if store(&mut globals, dest, v).is_err() {
                    return 2;
                }
            }
            Action::Help => {
                print_usage();
                return 0;
            }
            Action::Positional(s) => {
                if subcommand.is_none() {
                    subcommand = Some(s);
                } else {
                    positional.push(s);
                }
            }
            Action::Unexpected(name) => {
                nolibc_rt::eprintln!("mediatek: unexpected: {}", name);
                return 2;
            }
        }
    }

    // `--vid` and `--pid` only mean something together; rejecting half-set
    // here means `open_transport` doesn't have to silently fall back to
    // `open_first` (which ignores both halves).
    if globals.vid_override.is_some() != globals.pid_override.is_some() {
        nolibc_rt::eprintln!("mediatek: --vid and --pid must be used together");
        return 2;
    }

    match subcommand.as_deref() {
        Some("identify") => subcommands::identify(&globals),
        Some("gettargetconfig") => subcommands::gettargetconfig(&globals),
        Some("info") => subcommands::info(&globals),
        Some("selftest") => subcommands::selftest(&globals),
        Some("peek") => subcommands::peek(&globals, &positional),
        Some("peek16") => subcommands::peek16(&globals, &positional),
        Some("dumpbrom") => subcommands::dumpbrom(&globals, &positional),
        Some(other) => {
            nolibc_rt::eprintln!("mediatek: unknown subcommand: {}", other);
            print_usage();
            2
        }
        None => {
            print_usage();
            2
        }
    }
}

fn report_parse_err(e: &ParseError) {
    match e {
        ParseError::MissingValue(name) => {
            nolibc_rt::eprintln!("mediatek: --{}: missing value", name);
        }
        ParseError::BadShort(s) => {
            nolibc_rt::eprintln!("mediatek: bad short: {}", s);
        }
    }
}

/// Store a parsed-from-argv value into `Globals`. Returns `Err(())` and
/// prints the diagnostic on parse failure; the caller aborts dispatch
/// rather than silently keeping the previous (likely default) value —
/// `mediatek --vid notahex identify` should not connect to the wrong
/// device.
fn store(g: &mut Globals, dest: ValueDest, s: String) -> Result<(), ()> {
    match dest {
        ValueDest::Device => match parse_bus_dev(&s) {
            Some(p) => {
                g.device = Some(p);
                Ok(())
            }
            None => {
                nolibc_rt::eprintln!("mediatek: --device: expected BUS:DEV");
                Err(())
            }
        },
        ValueDest::Vid => match parse_hex_u16(&s) {
            Ok(v) => {
                g.vid_override = Some(v);
                Ok(())
            }
            Err(_) => {
                nolibc_rt::eprintln!("mediatek: --vid: invalid hex u16");
                Err(())
            }
        },
        ValueDest::Pid => match parse_hex_u16(&s) {
            Ok(v) => {
                g.pid_override = Some(v);
                Ok(())
            }
            Err(_) => {
                nolibc_rt::eprintln!("mediatek: --pid: invalid hex u16");
                Err(())
            }
        },
        ValueDest::TimeoutMs => match s.parse::<u32>() {
            Ok(v) => {
                g.timeout_ms = v;
                Ok(())
            }
            Err(_) => {
                nolibc_rt::eprintln!("mediatek: --timeout-ms: invalid u32");
                Err(())
            }
        },
    }
}

fn print_usage() {
    nolibc_rt::println!(
        "usage: mediatek [--device BUS:DEV] [--vid HEX --pid HEX] [--timeout-ms N] <subcommand> [args]"
    );
    nolibc_rt::println!("subcommands:");
    nolibc_rt::println!("  identify");
    nolibc_rt::println!("  gettargetconfig");
    nolibc_rt::println!("  info");
    nolibc_rt::println!("  selftest");
    nolibc_rt::println!("  peek <addr-hex> <count>");
    nolibc_rt::println!("  peek16 <addr-hex> <count>");
    nolibc_rt::println!("  dumpbrom <path>");
}
