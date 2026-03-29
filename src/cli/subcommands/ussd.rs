//! `cellctl ussd send <*100#>` — fire one USSD round-trip.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::time::Duration;

use nolibc_rt::{eprintln, println};

use at_engine::recording::RecordingTransport;

use crate::cli::modem_io::{self, ModemIoArgs, ParseOutcome};
use crate::platform::tty::TtyTransport;
use crate::sms::session_modem::SessionModemBus;
use crate::sms::telemetry_adapter::OBSERVE_SMS_TELEMETRY;

fn build_usage() -> alloc::string::String {
    alloc::format!(
        "\
usage: cellctl ussd send <*CODE#> [--timeout=30s]

{}
",
        modem_io::HELP_LINES,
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
    if sub == "--help" || sub == "-h" || sub == "help" {
        println!("{}", build_usage());
        return 0;
    }
    if sub != "send" {
        eprintln!("ussd: unknown subcommand: {sub}");
        eprintln!("{}", build_usage());
        return 64;
    }
    let mut code: Option<String> = None;
    let mut io = ModemIoArgs::default();
    let mut timeout_ms: u64 = 30_000;
    for a in iter {
        match modem_io::try_parse_arg(&a, &mut io) {
            ParseOutcome::Consumed => continue,
            ParseOutcome::Error(msg) => {
                eprintln!("ussd send: {msg}");
                return 64;
            }
            ParseOutcome::Unknown => {}
        }
        if let Some(v) = a.strip_prefix("--timeout=") {
            timeout_ms = parse_duration_ms(v).unwrap_or(30_000);
        } else if code.is_none() && !a.starts_with("--") {
            code = Some(a);
        } else {
            eprintln!("ussd send: unknown arg: {a}");
            return 64;
        }
    }
    let code = match code {
        Some(c) => c,
        None => {
            eprintln!("ussd send: <*CODE#> required");
            return 64;
        }
    };
    let target = match modem_io::resolve_target(&io, "ussd send") {
        Ok(t) => t,
        Err(code) => return code,
    };
    let transport = match TtyTransport::open(target.path.as_str(), target.baud) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("open {}: {}", target.path, e.message());
            return 2;
        }
    };
    let sink = match modem_io::open_capture_sink(&io, "ussd send") {
        Ok(s) => s,
        Err(code) => return code,
    };
    let mut bus: alloc::boxed::Box<dyn sms::ModemBus> = if let Some(sink) = sink {
        let recording = RecordingTransport::new(transport, sink);
        let session = crate::engine::session::cellctl_session(recording);
        alloc::boxed::Box::new(SessionModemBus::new(session))
    } else {
        let session = crate::engine::session::cellctl_session(transport);
        alloc::boxed::Box::new(SessionModemBus::new(session))
    };
    // USSD doesn't use the SMS message-format / storage settings, but
    // shares the SIM-readiness precondition; the redundant CMGF/CPMS/CNMI
    // SETs cost ~3 round-trips and aren't worth a second reconcile path.
    if let Err(e) = bus.reconcile() {
        eprintln!("ussd send: reconcile: {e}");
        return match e {
            sms::SmsErr::SimNotReady { .. } => 75,
            _ => 1,
        };
    }
    match sms::api::ussd_send(
        bus.as_mut(),
        &OBSERVE_SMS_TELEMETRY,
        &code,
        Duration::from_millis(timeout_ms),
    ) {
        Ok(r) => {
            let json = serde_json::to_string(&r).unwrap_or_else(|_| "{}".into());
            println!("{json}");
            0
        }
        Err(sms::SmsErr::Timeout { .. }) => {
            eprintln!("ussd send: timeout");
            124
        }
        Err(e) => {
            println!(
                "{{\"ok\":false,\"error\":{}}}",
                serde_json::to_string(&format!("{e}")).unwrap_or_else(|_| "\"\"".into())
            );
            1
        }
    }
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
