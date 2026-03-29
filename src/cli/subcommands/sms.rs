//! `cellctl sms` subcommand. Hand-rolled arg parsing in the style of
//! `cellctl at`. NDJSON output for `list`, plain text for `read`,
//! single-record JSON for `send`/`sync`/`wait`/`delete`/`move-from-modem`.

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::time::Duration;

use nolibc_rt::{eprintln, println};

use sms::{Filter, Message, MessageId, ModemBus, Storage, WaitStrategy};

use at_engine::recording::RecordingTransport;

use crate::cli::modem_io::{self, ModemIoArgs, ParseOutcome};
use crate::platform::tty::TtyTransport;
use crate::sms::session_modem::SessionModemBus;
use crate::sms::telemetry_adapter::OBSERVE_SMS_TELEMETRY;
use crate::sms::JsonlStorage;

const DEFAULT_STATE_DIR: &str = "/var/lib/cellctl";

/// Subcommand-specific common flags (only `--state-dir` is unique to
/// `cellctl sms`; everything else lives in `cli::modem_io`).
const SMS_OPTIONS: &str = "\
sms-specific options:
  --state-dir=PATH default /var/lib/cellctl";

fn build_usage() -> alloc::string::String {
    alloc::format!(
        "\
usage: cellctl sms <subcommand> [options...]

subcommands:
  list   [--from=+...] [--match=substr] [--since=<ms>] [--limit=N]
  read   <id>
  send   --to=+... --body=\"...\" [--ucs2]
  sync   [--delete]
  wait   [--from=+...] [--match=...] --timeout=30s
  delete <id> | --all-modem
  move-from-modem

{}

{}
",
        modem_io::HELP_LINES,
        SMS_OPTIONS,
    )
}

pub fn dispatch(args: Vec<String>) -> i32 {
    let mut iter = args.into_iter();
    let sub = match iter.next() {
        Some(s) => s,
        None => {
            eprintln!("{}", build_usage());
            return 64;
        }
    };
    let rest: Vec<String> = iter.collect();
    match sub.as_str() {
        "list" => list(rest),
        "read" => read_one(rest),
        "send" => send(rest),
        "sync" | "move-from-modem" => sync_inbox(rest),
        "wait" => wait(rest),
        "delete" => delete(rest),
        "--help" | "-h" | "help" => {
            println!("{}", build_usage());
            0
        }
        other => {
            eprintln!("sms: unknown subcommand: {other}");
            eprintln!("{}", build_usage());
            64
        }
    }
}

/// `cellctl sms`-local arg bundle: the shared modem-IO flags
/// (`--tty` / `--modem` / `--baud` / `--capture`) plus the SMS-only
/// `--state-dir`. `flag_error` latches the first malformed-flag
/// message (e.g. `--baud=0`) so the caller can surface it with the
/// right exit code instead of silently dropping the bad value.
#[derive(Default)]
struct Common {
    io: ModemIoArgs,
    state_dir: Option<String>,
    flag_error: Option<String>,
}

fn parse_common(arg: &str, c: &mut Common) -> bool {
    match modem_io::try_parse_arg(arg, &mut c.io) {
        ParseOutcome::Consumed => return true,
        ParseOutcome::Error(msg) => {
            if c.flag_error.is_none() {
                c.flag_error = Some(msg);
            }
            return true;
        }
        ParseOutcome::Unknown => {}
    }
    if let Some(v) = arg.strip_prefix("--state-dir=") {
        c.state_dir = Some(v.into());
        true
    } else {
        false
    }
}

fn open_store(c: &Common) -> Result<Arc<dyn Storage>, i32> {
    let dir = c.state_dir.as_deref().unwrap_or(DEFAULT_STATE_DIR);
    match JsonlStorage::open(dir) {
        Ok(s) => Ok(s),
        Err(e) => {
            eprintln!("sms: open storage at {dir}: {e}");
            Err(2)
        }
    }
}

fn open_modem(c: &Common) -> Result<alloc::boxed::Box<dyn ModemBus>, i32> {
    if let Some(msg) = &c.flag_error {
        eprintln!("sms: {msg}");
        return Err(64);
    }
    let target = modem_io::resolve_target(&c.io, "sms")?;
    let transport = TtyTransport::open(target.path.as_str(), target.baud).map_err(|e| {
        eprintln!("sms: open {}: {}", target.path, e.message());
        2
    })?;
    let sink = modem_io::open_capture_sink(&c.io, "sms")?;
    let mut bus: alloc::boxed::Box<dyn ModemBus> = if let Some(sink) = sink {
        let recording = RecordingTransport::new(transport, sink);
        let session = crate::engine::session::cellctl_session(recording);
        alloc::boxed::Box::new(SessionModemBus::new(session))
    } else {
        let session = crate::engine::session::cellctl_session(transport);
        alloc::boxed::Box::new(SessionModemBus::new(session))
    };
    // Every CLI invocation hits a fresh modem session whose state we
    // can't inherit from a prior run — reconcile up front so the
    // subcommand body can assume PDU mode + ME storage + URC routing.
    if let Err(e) = bus.reconcile() {
        eprintln!("sms: reconcile: {e}");
        return Err(reconcile_exit_code(&e));
    }
    Ok(bus)
}

fn reconcile_exit_code(e: &sms::SmsErr) -> i32 {
    // SimNotReady is a configuration / hardware state, not a transient
    // failure — exit 75 (EX_TEMPFAIL) so retry loops don't busy-spin
    // against a wedged eUICC, and so it's distinguishable from the
    // generic "modem said no" code 1.
    match e {
        sms::SmsErr::SimNotReady { .. } => 75,
        _ => 1,
    }
}

fn list(args: Vec<String>) -> i32 {
    let mut c = Common::default();
    let mut filter = Filter::default();
    let mut limit: Option<usize> = None;
    for a in args {
        if parse_common(&a, &mut c) {
            continue;
        }
        if let Some(v) = a.strip_prefix("--from=") {
            filter.from = Some(v.into());
        } else if let Some(v) = a.strip_prefix("--match=") {
            filter.body_contains = Some(v.into());
        } else if let Some(v) = a.strip_prefix("--since=") {
            match v.parse::<u64>() {
                Ok(n) => filter.since_ms = Some(n),
                Err(_) => {
                    eprintln!("sms list: invalid --since value: {v}");
                    return 64;
                }
            }
        } else if let Some(v) = a.strip_prefix("--limit=") {
            limit = v.parse().ok();
        } else {
            eprintln!("sms list: unknown arg: {a}");
            return 64;
        }
    }
    let store = match open_store(&c) {
        Ok(s) => s,
        Err(c) => return c,
    };
    let mut items = match sms::api::inbox(store.as_ref(), &filter) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("sms list: {e}");
            return 1;
        }
    };
    if let Some(n) = limit {
        items.truncate(n);
    }
    for m in items {
        emit_message(&m);
    }
    0
}

fn read_one(args: Vec<String>) -> i32 {
    let mut c = Common::default();
    let mut id_arg: Option<String> = None;
    for a in args {
        if parse_common(&a, &mut c) {
            continue;
        }
        if id_arg.is_none() && !a.starts_with("--") {
            id_arg = Some(a);
        } else {
            eprintln!("sms read: unknown arg: {a}");
            return 64;
        }
    }
    let id_str = match id_arg {
        Some(s) => s,
        None => {
            eprintln!("sms read: <id> required");
            return 64;
        }
    };
    let id = match id_str.parse::<u64>() {
        Ok(n) => MessageId(n),
        Err(_) => {
            eprintln!("sms read: invalid id: {id_str}");
            return 64;
        }
    };
    let store = match open_store(&c) {
        Ok(s) => s,
        Err(c) => return c,
    };
    match sms::api::read(store.as_ref(), id) {
        Ok(m) => {
            emit_message(&m);
            0
        }
        Err(e) => {
            eprintln!("sms read: {e}");
            1
        }
    }
}

fn send(args: Vec<String>) -> i32 {
    let mut c = Common::default();
    let mut to: Option<String> = None;
    let mut body: Option<String> = None;
    let mut ucs2 = false;
    for a in args {
        if parse_common(&a, &mut c) {
            continue;
        }
        if let Some(v) = a.strip_prefix("--to=") {
            to = Some(v.into());
        } else if let Some(v) = a.strip_prefix("--body=") {
            body = Some(v.into());
        } else if a == "--ucs2" {
            ucs2 = true;
        } else {
            eprintln!("sms send: unknown arg: {a}");
            return 64;
        }
    }
    let to = match to {
        Some(s) => s,
        None => {
            eprintln!("sms send: --to=+... required");
            return 64;
        }
    };
    let body = match body {
        Some(s) => s,
        None => {
            eprintln!("sms send: --body=\"...\" required");
            return 64;
        }
    };
    let store = match open_store(&c) {
        Ok(s) => s,
        Err(c) => return c,
    };
    let mut bus = match open_modem(&c) {
        Ok(b) => b,
        Err(c) => return c,
    };
    let now = crate::platform::clock_now_unix_ms();
    let concat_ref = (now & 0xFF) as u8;
    match sms::api::send_with(
        store.as_ref(),
        bus.as_mut(),
        &OBSERVE_SMS_TELEMETRY,
        now,
        concat_ref,
        &to,
        &body,
        ucs2,
    ) {
        Ok(id) => {
            println!("{{\"ok\":true,\"id\":{}}}", id.0);
            0
        }
        Err(e) => {
            println!("{{\"ok\":false,\"error\":{}}}", json_str(&format!("{e}")));
            1
        }
    }
}

fn sync_inbox(args: Vec<String>) -> i32 {
    let mut c = Common::default();
    let mut delete_after = false;
    for a in args {
        if parse_common(&a, &mut c) {
            continue;
        }
        if a == "--delete" {
            delete_after = true;
        } else {
            eprintln!("sms sync: unknown arg: {a}");
            return 64;
        }
    }
    let store = match open_store(&c) {
        Ok(s) => s,
        Err(c) => return c,
    };
    let mut bus = match open_modem(&c) {
        Ok(b) => b,
        Err(c) => return c,
    };
    let now = crate::platform::clock_now_unix_ms();
    match sms::api::move_from_modem(
        store.as_ref(),
        bus.as_mut(),
        &OBSERVE_SMS_TELEMETRY,
        now,
        delete_after,
    ) {
        Ok(n) => {
            println!("{{\"ok\":true,\"moved\":{n}}}");
            0
        }
        Err(e) => {
            println!("{{\"ok\":false,\"error\":{}}}", json_str(&format!("{e}")));
            1
        }
    }
}

fn wait(args: Vec<String>) -> i32 {
    let mut c = Common::default();
    let mut filter = Filter::default();
    let mut timeout_ms: u64 = 30_000;
    for a in args {
        if parse_common(&a, &mut c) {
            continue;
        }
        if let Some(v) = a.strip_prefix("--from=") {
            filter.from_prefix = Some(v.into());
        } else if let Some(v) = a.strip_prefix("--match=") {
            filter.body_contains = Some(v.into());
        } else if let Some(v) = a.strip_prefix("--timeout=") {
            timeout_ms = parse_duration_ms(v).unwrap_or_else(|| {
                eprintln!("sms wait: invalid --timeout: {v}");
                30_000
            });
        } else {
            eprintln!("sms wait: unknown arg: {a}");
            return 64;
        }
    }
    let store = match open_store(&c) {
        Ok(s) => s,
        Err(c) => return c,
    };
    // Daemon detection: if pidfile present + pid alive, use TailWatch;
    // else fall back to Poll mode (requires --tty).
    let pidfile = format!(
        "{}/cellctl.pid",
        c.state_dir.as_deref().unwrap_or(DEFAULT_STATE_DIR)
    );
    let daemon_running = pidfile_alive(&pidfile);
    let now = crate::platform::clock_now_unix_ms();
    let res = if daemon_running {
        sms::api::wait_for(
            store.as_ref(),
            None,
            &OBSERVE_SMS_TELEMETRY,
            now,
            &filter,
            WaitStrategy::TailWatch,
            Duration::from_millis(timeout_ms),
            &|_d| {},
            &|| crate::platform::clock_now_unix_ms(),
        )
    } else {
        let mut bus = match open_modem(&c) {
            Ok(b) => b,
            Err(c) => return c,
        };
        sms::api::wait_for(
            store.as_ref(),
            Some(bus.as_mut()),
            &OBSERVE_SMS_TELEMETRY,
            now,
            &filter,
            WaitStrategy::Poll {
                interval: Duration::from_secs(2),
            },
            Duration::from_millis(timeout_ms),
            &|_d| {},
            &|| crate::platform::clock_now_unix_ms(),
        )
    };
    match res {
        Ok(m) => {
            emit_message(&m);
            0
        }
        Err(sms::SmsErr::Timeout { .. }) => {
            eprintln!("sms wait: timeout");
            124
        }
        Err(e) => {
            eprintln!("sms wait: {e}");
            1
        }
    }
}

fn delete(args: Vec<String>) -> i32 {
    let mut c = Common::default();
    let mut id_arg: Option<String> = None;
    let mut all_modem = false;
    for a in args {
        if parse_common(&a, &mut c) {
            continue;
        }
        if a == "--all-modem" {
            all_modem = true;
        } else if id_arg.is_none() && !a.starts_with("--") {
            id_arg = Some(a);
        } else {
            eprintln!("sms delete: unknown arg: {a}");
            return 64;
        }
    }
    if all_modem {
        let mut bus = match open_modem(&c) {
            Ok(b) => b,
            Err(c) => return c,
        };
        return match bus.delete(0, Some(4)) {
            Ok(_) => {
                println!("{{\"ok\":true}}");
                0
            }
            Err(e) => {
                println!("{{\"ok\":false,\"error\":{}}}", json_str(&format!("{e}")));
                1
            }
        };
    }
    let id_str = match id_arg {
        Some(s) => s,
        None => {
            eprintln!("sms delete: <id> or --all-modem required");
            return 64;
        }
    };
    let _ = id_str;
    eprintln!("sms delete: deleting individual stored records is not implemented in v1");
    75
}

fn emit_message(m: &Message) {
    let json = serde_json::to_string(m).unwrap_or_else(|_| "{}".into());
    println!("{json}");
}

fn json_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

fn parse_duration_ms(s: &str) -> Option<u64> {
    if let Some(num) = s.strip_suffix("ms") {
        num.parse().ok()
    } else if let Some(num) = s.strip_suffix('s') {
        num.parse::<u64>().ok().map(|n| n * 1000)
    } else if let Some(num) = s.strip_suffix('m') {
        num.parse::<u64>().ok().map(|n| n * 60_000)
    } else {
        s.parse().ok()
    }
}

fn pidfile_alive(path: &str) -> bool {
    use rustix::fs::{Mode, OFlags};
    let fd = match rustix::fs::open(path, OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty()) {
        Ok(f) => f,
        Err(_) => return false,
    };
    let mut buf = [0u8; 32];
    let n = match rustix::io::read(&fd, &mut buf) {
        Ok(n) => n,
        Err(_) => return false,
    };
    let s = match core::str::from_utf8(&buf[..n]) {
        Ok(s) => s.trim(),
        Err(_) => return false,
    };
    let raw = match s.parse::<i32>() {
        Ok(p) if p > 0 => p,
        _ => return false,
    };
    let pid = match rustix::process::Pid::from_raw(raw) {
        Some(p) => p,
        None => return false,
    };
    rustix::process::test_kill_process(pid).is_ok()
}
