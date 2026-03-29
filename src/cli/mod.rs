//! CLI dispatch.
//!
//! Parses argv (no clap; lightweight inline parser) and routes to a
//! subcommand handler. The first positional argument selects the
//! subcommand; remaining arguments are passed through.

pub mod discovery;
pub mod modem_io;
pub mod ssh;
pub mod subcommands;

use alloc::string::String;
use alloc::vec::Vec;

/// Entrypoint called from `main.rs`.
///
/// Returns a process exit code. The argc/argv shape matches the libc `main`
/// signature so we can wire it without `std::env::args`.
///
/// # Safety
/// The caller must pass the libc-provided `argc`/`argv` pair: `argv` must be
/// a pointer to `argc` valid C strings followed by a null sentinel.
pub unsafe fn run(argc: isize, argv: *const *const u8) -> isize {
    let args = read_argv(argc, argv);
    let mut iter = args.into_iter();
    let _argv0 = iter.next();

    let subcmd = match iter.next() {
        Some(s) => s,
        None => {
            nolibc_rt::eprintln!("{USAGE}");
            return 64;
        }
    };

    let rest: Vec<String> = iter.collect();
    let code: i32 = match subcmd.as_str() {
        "at" => subcommands::at::dispatch(rest),
        "bringup" => subcommands::bringup::dispatch(rest),
        "capture" => subcommands::capture::dispatch(rest),
        "modems" => subcommands::modems::dispatch(rest),
        "dump" => subcommands::dump::dispatch(rest),
        "sms" => subcommands::sms::dispatch(rest),
        "ussd" => subcommands::ussd::dispatch(rest),
        "daemon" => subcommands::daemon::cli_dispatch(rest),
        #[cfg(feature = "cli-operator")]
        "operator" => {
            nolibc_rt::eprintln!(
                "warning: `cellctl operator` is EXPERIMENTAL and unfinished — it drives \
                 reverse-engineered carrier endpoints that can change without notice"
            );
            // The subcommand lives in `experimental/operator-subcommand` and
            // owns no transport of its own; hand it a factory over our
            // reqwless client so the crate stays free of `crate::telemetry`.
            operator_subcommand::dispatch(rest, &|bind: Option<core::net::Ipv4Addr>| {
                let http = crate::telemetry::http_oneshot::ReqwlessClient::new();
                match bind {
                    Some(ip) => http.with_bind(ip),
                    None => http,
                }
            })
        }
        "ctl" => subcommands::ctl::cli_dispatch(rest),
        // `metrics-once` still needs the unimplemented platform glue.
        "metrics-once" => {
            nolibc_rt::eprintln!("{subcmd}: not yet implemented; platform glue lands in M3");
            75 // EX_TEMPFAIL — feature exists, can't run yet
        }
        "--help" | "-h" | "help" => {
            nolibc_rt::println!("{USAGE}");
            0
        }
        other => {
            nolibc_rt::eprintln!("unknown subcommand: {other}");
            nolibc_rt::eprintln!("{USAGE}");
            64
        }
    };
    code as isize
}

const USAGE: &str = "\
usage: cellctl <subcommand> [options...]

subcommands:
  at             open a transport to a modem and run AT commands (see `cellctl at --help`)
  bringup        bring up a modem's data session (PDN connection / PDU session)
  capture        send raw AT commands and record TX/RX into a dump file (see `cellctl capture --help`)
  modems         list, detect, add, or remove modem aliases (see `cellctl modems --help`)
  dump           cut/grep/redact recorded AT-traffic dump files (see `cellctl dump --help`)
  sms            list / read / send / sync / wait / delete SMS (see `cellctl sms --help`)
  ussd           run a USSD short code (see `cellctl ussd --help`)
  daemon         run the cellctl daemon (SMS role + future periodic metrics)
  ctl            invoke a method on the running daemon's ubus object (see `cellctl ctl --help`)
  metrics-once   run one sweep against one modem and dump metrics (not yet implemented)
  operator       EXPERIMENTAL (cli-operator feature) query a cellular operator self-care API
";

/// Read raw `argc`/`argv` (libc `main` shape) into owned UTF-8 strings.
/// Non-UTF-8 arguments are replaced with empty strings so downstream parsing
/// surfaces a usage error rather than panicking.
///
/// # Safety
/// The caller must pass the libc-provided `argc`/`argv` pair: `argv` must be
/// a pointer to `argc` valid C strings followed by a null sentinel.
unsafe fn read_argv(argc: isize, argv: *const *const u8) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(argc.max(0) as usize);
    if argv.is_null() {
        return out;
    }
    for i in 0..argc.max(0) as usize {
        let ptr = *argv.add(i);
        if ptr.is_null() {
            break;
        }
        // Walk until the trailing NUL — argv strings are conventionally short.
        let mut len = 0usize;
        while *ptr.add(len) != 0 {
            len += 1;
        }
        let slice = core::slice::from_raw_parts(ptr, len);
        out.push(core::str::from_utf8(slice).unwrap_or("").into());
    }
    out
}
