//! `cellctl bringup` — drive the FM350 from "freshly enumerated" to
//! "PDN connection up with IP".
//!
//! Spec mapping: what we call a "session" is a PDN connection in EPS
//! (3GPP TS 24.301) and a PDU session in 5G (TS 23.501) — see
//! `engine::bringup::state::SessionState` for the long form.
//!
//! Current invocations:
//!
//!   cellctl bringup --usb-port=2-1.1 --apn=internet
//!   cellctl bringup --usb-port=2-1.1 --apn=internet --dry-run
//!   cellctl bringup --tty=/dev/ttyUSB12 --apn=internet
//!   cellctl bringup --tty=/dev/ttyUSB12 --apn=internet --capture=session.dump
//!
//! `--capture=<file>` records every TX/RX byte the engine exchanges with
//! the modem during the recipe, in the line-oriented format `cellctl
//! capture` produces. The recording is suitable as a fixture for
//! `cellctl dump cut|grep|redact` and the replay machinery in
//! `at_engine::replay`.
//!
//! Output: exactly one NDJSON line on stdout describing the final
//! session result. In the common case it's a JSON object matching
//! `SessionState`, e.g.:
//!
//!   `{"state":"up","addr1":"10.0.0.5","addr2":null,"dns":["8.8.8.8"], …}`
//!   `{"state":"failed","kind":"sim_locked","detail":"CPIN: SimPin"}`
//!
//! On the discovery-failure paths (USB resolve / sysfs IO before the AT
//! loop is even open), the same line carries the canonical `SessionState`
//! plus a sibling `_io_detail` field with a human-readable transport
//! diagnostic — e.g.
//! `{"state":"skipped","reason":"usb_not_present","_io_detail":"usb port 2-1.1 not enumerated"}`.
//! The `_io_detail` key is part of the public output contract (consumers
//! can rely on it not to appear except on the discovery path), and is
//! emitted via `serde(flatten)` so the JSON stays a single object.
//!
//! Exit codes (per the plan):
//!   0 — Up or Skipped
//!   1 — transient failure (timeout, CME)
//!   2 — config / usage / I/O
//!   3 — permanent failure (SIM locked, hardware fault)

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use nolibc_rt::{eprintln, println};

use at_engine::recording::RecordingTransport;
use at_engine::transport::Transport;

use crate::at::commands::cgdcont::PdpType;
use crate::cli::modem_io::{self, ModemIoArgs, ParseOutcome};
use crate::collector::config::SessionConfig;
use crate::engine::bringup::recipe::{fm350_default, Recipe, Step};
use crate::engine::bringup::state::{FailureKind, SessionState};
use crate::engine::bringup::{BringupOrchestrator, PlatformClock};
use crate::engine::session::cellctl_session;
use crate::platform::netdev_resolve::{self, NetdevError};
use crate::platform::tty::TtyTransport;
use crate::platform::usb_resolve::{self, ResolveError};

const DEFAULT_BAUD: u32 = 115_200;

#[derive(Debug, Default, Eq, PartialEq)]
pub struct Args {
    /// `--usb-port=<bus-port>` — bringup-specific literal port path
    /// (`2-1.1`, …). When set, bringup walks sysfs from this port to
    /// resolve both the AT TTY and the sibling netdev. Mutually
    /// exclusive with `io.tty` / `io.modem`.
    pub usb_port: Option<String>,
    /// Shared modem-IO bundle (`--tty` / `--modem` / `--baud` /
    /// `--capture`). When `usb_port` is `None`, the selector here
    /// picks the AT TTY; netdev resolution is skipped because we
    /// don't have a port path to walk.
    pub io: ModemIoArgs,
    pub session: SessionConfig,
    pub dry_run: bool,
}

impl Args {
    /// Effective baud for opening the TTY: caller-supplied `--baud=`
    /// wins, otherwise the FM350 default. Single accessor so the
    /// fallback isn't repeated at every call site.
    pub fn baud(&self) -> u32 {
        self.io.baud.unwrap_or(DEFAULT_BAUD)
    }
}

#[derive(Debug)]
pub enum BringupCliError {
    Usage(String),
    Io(String),
}

pub fn parse_args<I, S>(args: I) -> Result<Args, BringupCliError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut io = ModemIoArgs::default();
    let mut usb_port: Option<String> = None;
    let mut apn: Option<String> = None;
    let mut pdp_type: Option<String> = None;
    let mut dry_run = false;

    let mut iter = args.into_iter();
    while let Some(raw) = iter.next() {
        let arg = raw.as_ref();
        // Try the shared modem-IO bundle first (`=`-form
        // `--tty` / `--modem` / `--baud` / `--capture`). On
        // Unknown, fall through to the bringup-specific flags and
        // the two-token `--flag VAL` form for the bundle's flags
        // (preserved for backwards compat with operator muscle memory).
        match modem_io::try_parse_arg(arg, &mut io) {
            ParseOutcome::Consumed => continue,
            ParseOutcome::Error(msg) => return Err(BringupCliError::Usage(msg)),
            ParseOutcome::Unknown => {}
        }
        if let Some(v) = arg.strip_prefix("--usb-port=") {
            usb_port = Some(v.into());
        } else if arg == "--usb-port" {
            usb_port = Some(take_value(&mut iter, "--usb-port")?);
        } else if arg == "--tty" {
            io.tty = Some(take_value(&mut iter, "--tty")?);
        } else if arg == "--modem" {
            io.modem = Some(take_value(&mut iter, "--modem")?);
        } else if arg == "--baud" {
            let v = take_value(&mut iter, "--baud")?;
            io.baud = Some(
                v.parse()
                    .map_err(|_| BringupCliError::Usage(format!("invalid --baud: {v}")))?,
            );
        } else if arg == "--capture" {
            io.capture = Some(take_value(&mut iter, "--capture")?);
        } else if let Some(v) = arg.strip_prefix("--apn=") {
            apn = Some(v.into());
        } else if arg == "--apn" {
            apn = Some(take_value(&mut iter, "--apn")?);
        } else if let Some(v) = arg.strip_prefix("--pdp-type=") {
            pdp_type = Some(v.into());
        } else if arg == "--pdp-type" {
            pdp_type = Some(take_value(&mut iter, "--pdp-type")?);
        } else if arg == "--dry-run" {
            dry_run = true;
        } else if arg == "--help" || arg == "-h" {
            return Err(BringupCliError::Usage(usage()));
        } else {
            return Err(BringupCliError::Usage(format!(
                "unrecognised argument: {arg}"
            )));
        }
    }

    // `--usb-port` is the only locator that does sysfs walk + netdev
    // resolution. The bundle's `--tty` / `--modem` / autodetect all
    // reach the modem via `at::resolve` with no netdev side-channel,
    // so combining them with `--usb-port` would silently throw away
    // one set of inputs. Reject the combination at parse time. The
    // no-selector case (`--usb-port` unset and `io.tty`/`io.modem`
    // both unset) is intentionally legal — it lands in the bundle's
    // autodetect path at run time.
    if usb_port.is_some() && (io.tty.is_some() || io.modem.is_some()) {
        return Err(BringupCliError::Usage(
            "--usb-port is exclusive with --tty / --modem".into(),
        ));
    }

    let mut session = SessionConfig::default();
    if let Some(a) = apn {
        session.apn = a;
    }
    if let Some(p) = pdp_type {
        session.pdp_type = PdpType::parse(&p).ok_or_else(|| {
            BringupCliError::Usage(format!(
                "invalid --pdp-type: {p} (expected IP, IPV6, IPV4V6, or Non-IP)"
            ))
        })?;
    }

    Ok(Args {
        usb_port,
        io,
        session,
        dry_run,
    })
}

fn take_value<I, S>(iter: &mut I, flag: &str) -> Result<String, BringupCliError>
where
    I: Iterator<Item = S>,
    S: AsRef<str>,
{
    let v = iter
        .next()
        .ok_or_else(|| BringupCliError::Usage(format!("{flag} needs a value")))?;
    let v = v.as_ref();
    if v.starts_with('-') {
        return Err(BringupCliError::Usage(format!(
            "{flag} needs a value (got `{v}`, which looks like another flag)"
        )));
    }
    Ok(v.into())
}

fn usage() -> String {
    format!(
        "usage: cellctl bringup [--usb-port=<bus-port>] [--apn=<apn>] [--pdp-type=IPV4V6] \
         [--dry-run]\n\n{}\n\nNote: `--usb-port=<bus-port>` is bringup-specific (sysfs walk + \
         netdev resolution); when omitted, the modem-IO bundle picks the AT TTY but the \
         resulting up-state will report `netdev: null`.",
        modem_io::HELP_LINES,
    )
}

/// Map a `SessionState` to the documented exit code. Up/Skipped are 0;
/// failures split by kind so callers can distinguish "retry me later"
/// from "stop trying, this isn't going to work".
pub fn exit_code_for(state: &SessionState) -> i32 {
    match state {
        SessionState::Up(_) | SessionState::Skipped(_) => 0,
        SessionState::Failed(f) => match f.kind {
            // Permanent on the affected host.
            FailureKind::SimLocked | FailureKind::NoUsableSim | FailureKind::UsbResolve => 3,
            // Transient — caller should retry.
            FailureKind::RegistrationTimeout
            | FailureKind::EiaapnNotApplied
            | FailureKind::PdpActivationFailed
            | FailureKind::Transport => 1,
            // AtLayer covers encode/decode/precondition/logic bugs — see
            // `classify_dispatch_err` in the orchestrator. Retrying won't
            // fix any of them, so map to 2 (file it) like the mid-recipe
            // fallthrough below rather than 1 (transient).
            FailureKind::AtLayer => 2,
        },
        // Mid-recipe state: the orchestrator returned without entering a
        // terminal variant. That's a logic bug, not a runtime condition;
        // surface as exit 2 so the operator files it instead of retrying.
        _ => 2,
    }
}

/// Run the parsed args. Returns the process exit code.
pub fn run(args: Args) -> i32 {
    if args.session.apn.is_empty() {
        // Blank APN means "use the default APN advertised by the network".
        // Works on most pay-as-you-go SIMs, typically not on MVNOs — call
        // it out so an operator who left it unset gets one obvious clue
        // before bringup fails on `+CGACT`.
        eprintln!(
            "warn: --apn empty; falling back to network-default APN \
             (works for pay-as-you-go, often fails on MVNOs)"
        );
    }
    let recipe = fm350_default(&args.session);

    if args.dry_run {
        return run_dry(&args, &recipe);
    }

    // Resolve TTY (and netdev only when --usb-port was given —
    // bundle paths don't have a USB topology handle to walk).
    let (tty_path, baud, netdev) = if let Some(port) = args.usb_port.as_deref() {
        let tty = match usb_resolve::resolve_at_tty(port, usb_resolve::DEFAULT_WAIT) {
            Ok(t) => t,
            Err(e) => {
                let state = state_from_usb_resolve_error(&e);
                print_state_with_detail(&state, &e.message());
                return exit_code_for(&state);
            }
        };
        let netdev = match netdev_resolve::resolve_netdev(port) {
            Ok(n) => Some(n),
            Err(NetdevError::NotFound { .. }) => None,
            Err(e @ NetdevError::Sysfs { .. }) => {
                // Real sysfs IO error — log so the operator can see
                // why netdev came back empty even though the modem's
                // bearer is up. Bringup itself still runs.
                eprintln!("netdev resolve: {}", e.message());
                None
            }
        };
        (tty, args.baud(), netdev)
    } else {
        // `--tty` / `--modem` / autodetect via the shared bundle. No
        // USB topology handle to walk for netdev, so the up-state
        // will report `netdev: null`.
        let target = match modem_io::resolve_target(&args.io, "bringup") {
            Ok(t) => t,
            Err(code) => return code,
        };
        (target.path.as_str().into(), target.baud, None)
    };

    let transport = match TtyTransport::open(&tty_path, baud) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("open {}: {}", tty_path, e.message());
            return 2;
        }
    };
    // `cellctl_session` wires the platform monotonic clock and the
    // observe-backed Telemetry sink — `Session::new` would resolve to a
    // no-op telemetry/clock pair in production and silently drop the
    // bringup metrics. When `--capture=<file>` is set, wrap the TTY in
    // `RecordingTransport` first so every TX/RX byte streams through the
    // same dump format `cellctl capture` produces; the engine sees no
    // difference because both transports satisfy the same `Transport`
    // trait.
    let sink = match modem_io::open_capture_sink(&args.io, "bringup") {
        Ok(s) => s,
        Err(code) => return code,
    };
    let outcome_state = match sink {
        Some(sink) => run_orchestrator(&recipe, RecordingTransport::new(transport, sink)),
        None => run_orchestrator(&recipe, transport),
    };
    let state = augment_with_netdev(outcome_state, netdev.as_deref());
    print_state(&state);
    exit_code_for(&state)
}

/// Run the bringup recipe against an arbitrary `Transport`. Generic so
/// the caller can hand in either a bare `TtyTransport` or one wrapped in
/// `RecordingTransport<TtyTransport, FileDumpSink>` without forcing a
/// dyn-dispatch boundary on the AT loop.
fn run_orchestrator<T: Transport>(recipe: &Recipe, transport: T) -> SessionState {
    let mut session = cellctl_session(transport);
    let mut orch = BringupOrchestrator::new(recipe, PlatformClock);
    orch.run(&mut session).state
}

fn run_dry(args: &Args, recipe: &Recipe) -> i32 {
    println!("{{");
    let locator_json = if let Some(p) = args.usb_port.as_deref() {
        format!("\"usb_port\":{}", json_str(p))
    } else if let Some(t) = args.io.tty.as_deref() {
        format!("\"tty\":{}", json_str(t))
    } else if let Some(m) = args.io.modem.as_deref() {
        format!("\"modem\":{}", json_str(m))
    } else {
        "\"modem\":\"<autodetect>\"".into()
    };
    println!("  {locator_json},");
    println!("  \"baud\":{},", args.baud());
    println!("  \"apn\":{},", json_str(&args.session.apn));
    println!(
        "  \"pdp_type\":{},",
        json_str(args.session.pdp_type.as_str())
    );
    println!("  \"cid\":{},", recipe.cid);
    println!(
        "  \"registration_timeout_secs\":{},",
        recipe.registration_timeout_secs
    );
    println!(
        "  \"force_sub1_on_empty_euicc\":{},",
        recipe.force_sub1_on_empty_euicc
    );
    println!("  \"steps\":[");
    let n = recipe.steps.len();
    for (i, step) in recipe.steps.iter().enumerate() {
        let comma = if i + 1 < n { "," } else { "" };
        println!("    {}{comma}", json_str(&describe_step(step)));
    }
    println!("  ]");
    println!("}}");
    0
}

fn describe_step(step: &Step) -> String {
    match step {
        Step::CheckSim => {
            "AT+CPIN?  (branch on READY / EMPTY_EUICC / NOT INSERTED / locked)".into()
        }
        Step::ForceSub1 => "AT+GTDUALSIM=0; AT+CFUN=4; AT+CFUN=1  (eUICC -> SUB1 recovery)".into(),
        Step::CheckExistingPdp { cid } => {
            format!("AT+CGACT?  (fast-path: skip if cid={cid} already active)")
        }
        Step::ConfigurePdp { cid, pdp_type, apn } => {
            format!("AT+CGDCONT={cid},\"{}\",\"{apn}\"", pdp_type.as_str())
        }
        Step::SetEiaApn { pdp_type, apn } => format!(
            "AT+EIAAPN=\"{apn}\",{} (initial-attach hint, FM350)",
            pdp_type.as_eiaapn_num()
        ),
        Step::CycleRadio => "AT+CFUN=4 ; AT+CFUN=1".into(),
        Step::WaitRegistration { timeout_secs } => {
            format!("AT+CEREG?  (poll until stat in {{1, 5}}, up to {timeout_secs}s)")
        }
        Step::ActivatePdp { cid } => {
            format!("AT+CGACT=1,{cid}  (retry once on +CME ERROR: 3383)")
        }
        Step::EnableRndis { cid } => {
            format!("AT+GTRNDIS=1,{cid}  (bind kernel rndis_host netdev; degrade-gracefully on ERROR/CME)")
        }
        Step::ExtractNet { cid } => {
            format!("AT+CGPADDR={cid} ; AT+GTDNS={cid}")
        }
        Step::Raw(s) => format!(
            "RAW {} (expect={:?}, on_error={:?})",
            s.body, s.expect, s.on_error
        ),
    }
}

fn augment_with_netdev(mut state: SessionState, netdev: Option<&str>) -> SessionState {
    if let (SessionState::Up(up), Some(n)) = (&mut state, netdev) {
        up.netdev = Some(n.to_string());
    }
    state
}

/// Map a USB-resolve failure to the right `SessionState`. The two failure
/// modes carry different operational meanings: `UsbNotPresent` means the
/// modem just isn't enumerated yet (skip this run, retry later);
/// `NoTtyAtInterface` means the modem enumerated but the AT TTY is missing
/// (permanent on this firmware revision); `Sysfs` means the host's sysfs
/// is broken (permanent until the host is fixed).
fn state_from_usb_resolve_error(e: &ResolveError) -> SessionState {
    use crate::engine::bringup::state::{SessionFailed, SessionSkipped, SkipReason};
    match e {
        ResolveError::UsbNotPresent { .. } => SessionState::Skipped(SessionSkipped {
            reason: SkipReason::UsbNotPresent,
        }),
        ResolveError::NoTtyAtInterface { .. } => SessionState::Failed(SessionFailed {
            kind: FailureKind::UsbResolve,
            detail: e.message(),
        }),
        ResolveError::Sysfs { .. } => SessionState::Failed(SessionFailed {
            kind: FailureKind::UsbResolve,
            detail: e.message(),
        }),
    }
}

fn print_state(state: &SessionState) {
    let json =
        serde_json::to_string(state).unwrap_or_else(|_| "{\"state\":\"serialize_error\"}".into());
    println!("{json}");
}

fn print_state_with_detail(state: &SessionState, detail: &str) {
    // Emit the canonical state plus a sibling `_io_detail` so ops can see
    // why discovery skipped without parsing logs separately. Wrapper
    // struct + flatten keeps serde in charge of escaping; previously this
    // string-poked `}` -> `,"_io_detail":...}` which would have broken
    // the moment SessionState grew an adjunct serialiser.
    #[derive(serde::Serialize)]
    struct WithDetail<'a> {
        #[serde(flatten)]
        state: &'a SessionState,
        _io_detail: &'a str,
    }
    let json = serde_json::to_string(&WithDetail {
        state,
        _io_detail: detail,
    })
    .unwrap_or_else(|_| "{\"state\":\"serialize_error\"}".into());
    println!("{json}");
}

fn json_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

/// Top-level entry from `cli::run`.
pub fn dispatch(args: Vec<String>) -> i32 {
    match parse_args(args) {
        // Usage and IO both surface as exit 2 ("config / usage / I/O")
        // per the documented exit-code table at the top of this file.
        Err(BringupCliError::Usage(msg)) | Err(BringupCliError::Io(msg)) => {
            eprintln!("{msg}");
            2
        }
        Ok(a) => run(a),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(argv: &[&str]) -> Result<Args, BringupCliError> {
        parse_args(argv.iter().copied())
    }

    #[test]
    fn parses_usb_port_with_apn() {
        let a = parse(&["--usb-port=2-1.1", "--apn=internet"]).unwrap();
        assert_eq!(a.usb_port.as_deref(), Some("2-1.1"));
        assert!(a.io.tty.is_none() && a.io.modem.is_none());
        assert_eq!(a.session.apn, "internet");
        assert!(!a.dry_run);
    }

    #[test]
    fn parses_tty_form() {
        let a = parse(&["--tty=/dev/ttyUSB12", "--apn=internet", "--dry-run"]).unwrap();
        assert!(a.usb_port.is_none());
        assert_eq!(a.io.tty.as_deref(), Some("/dev/ttyUSB12"));
        assert!(a.dry_run);
    }

    #[test]
    fn parses_modem_alias() {
        // New shape: bundle's `--modem=NAME` selects via persisted alias.
        let a = parse(&["--modem=play", "--apn=internet"]).unwrap();
        assert!(a.usb_port.is_none() && a.io.tty.is_none());
        assert_eq!(a.io.modem.as_deref(), Some("play"));
    }

    #[test]
    fn parses_autodetect_when_no_selector() {
        // Empty selector → bundle autodetect path.
        let a = parse(&["--apn=internet"]).unwrap();
        assert!(a.usb_port.is_none() && a.io.tty.is_none() && a.io.modem.is_none());
        assert_eq!(a.session.apn, "internet");
    }

    #[test]
    fn rejects_usb_port_with_tty() {
        let err = parse(&["--usb-port=2-1.1", "--tty=/dev/ttyUSB12"]).unwrap_err();
        match err {
            BringupCliError::Usage(m) => assert!(m.contains("--usb-port is exclusive"), "got: {m}"),
            other => panic!("expected Usage, got {other:?}"),
        }
    }

    #[test]
    fn rejects_usb_port_with_modem() {
        let err = parse(&["--usb-port=2-1.1", "--modem=play"]).unwrap_err();
        match err {
            BringupCliError::Usage(m) => assert!(m.contains("--usb-port is exclusive"), "got: {m}"),
            other => panic!("expected Usage, got {other:?}"),
        }
    }

    #[test]
    fn rejects_invalid_pdp_type() {
        let err = parse(&["--usb-port=2-1.1", "--pdp-type=bogus"]).unwrap_err();
        match err {
            BringupCliError::Usage(m) => assert!(m.contains("--pdp-type"), "got: {m}"),
            other => panic!("expected Usage, got {other:?}"),
        }
    }

    #[test]
    fn parses_capture_path() {
        let a = parse(&["--usb-port=2-1.1", "--capture=/tmp/bringup.dump"]).unwrap();
        assert_eq!(a.io.capture.as_deref(), Some("/tmp/bringup.dump"));

        let a = parse(&["--tty=/dev/ttyUSB12", "--capture", "/tmp/x.dump"]).unwrap();
        assert_eq!(a.io.capture.as_deref(), Some("/tmp/x.dump"));
    }

    #[test]
    fn capture_default_is_none() {
        let a = parse(&["--usb-port=2-1.1"]).unwrap();
        assert!(a.io.capture.is_none());
    }

    #[test]
    fn exit_code_table() {
        use crate::at::commands::cereg::CeregInfo;
        use crate::engine::bringup::state::{SessionFailed, SessionSkipped, SessionUp, SkipReason};
        use core::net::{IpAddr, Ipv4Addr};
        let up = SessionState::Up(SessionUp {
            addr1: IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)),
            addr2: None,
            dns: alloc::vec::Vec::new(),
            netdev: Some("wwan0".into()),
            registered: Some(CeregInfo {
                n: 0,
                stat: 1,
                tac: None,
                cell_id: None,
                act: None,
            }),
        });
        assert_eq!(exit_code_for(&up), 0);
        assert_eq!(
            exit_code_for(&SessionState::Skipped(SessionSkipped {
                reason: SkipReason::NoSim
            })),
            0
        );
        assert_eq!(
            exit_code_for(&SessionState::Failed(SessionFailed {
                kind: FailureKind::SimLocked,
                detail: "x".into(),
            })),
            3
        );
        assert_eq!(
            exit_code_for(&SessionState::Failed(SessionFailed {
                kind: FailureKind::UsbResolve,
                detail: "x".into(),
            })),
            3
        );
        assert_eq!(
            exit_code_for(&SessionState::Failed(SessionFailed {
                kind: FailureKind::RegistrationTimeout,
                detail: "x".into(),
            })),
            1
        );
        // AtLayer covers encode/decode/precondition/logic bugs — exit 2
        // (file it) rather than 1 (transient), since retrying won't fix them.
        assert_eq!(
            exit_code_for(&SessionState::Failed(SessionFailed {
                kind: FailureKind::AtLayer,
                detail: "x".into(),
            })),
            2
        );
        // Mid-recipe state must be exit 2 (internal bug), not 1 (transient).
        assert_eq!(exit_code_for(&SessionState::CheckingSim), 2);
    }

    #[test]
    fn usb_resolve_error_mapping_table() {
        use crate::engine::bringup::state::{SessionFailed, SessionSkipped, SkipReason};
        match state_from_usb_resolve_error(&ResolveError::UsbNotPresent { port: "x".into() }) {
            SessionState::Skipped(SessionSkipped {
                reason: SkipReason::UsbNotPresent,
            }) => {}
            other => panic!("expected Skipped(UsbNotPresent), got {other:?}"),
        }
        match state_from_usb_resolve_error(&ResolveError::NoTtyAtInterface {
            port: "x".into(),
            interface: "1.6".into(),
        }) {
            SessionState::Failed(SessionFailed {
                kind: FailureKind::UsbResolve,
                ..
            }) => {}
            other => panic!("expected Failed(UsbResolve), got {other:?}"),
        }
        match state_from_usb_resolve_error(&ResolveError::Sysfs {
            errno: 13,
            path: "/sys/...".into(),
        }) {
            SessionState::Failed(SessionFailed {
                kind: FailureKind::UsbResolve,
                ..
            }) => {}
            other => panic!("expected Failed(UsbResolve), got {other:?}"),
        }
    }

    #[test]
    fn ndjson_up_snapshot() {
        // The bringup NDJSON contract is what the daemon reconciler reads;
        // pin the full key set so a serde rename is loud.
        use crate::at::commands::cereg::CeregInfo;
        use crate::engine::bringup::state::SessionUp;
        use core::net::{IpAddr, Ipv4Addr};
        let s = SessionState::Up(SessionUp {
            addr1: IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)),
            addr2: None,
            dns: alloc::vec!["8.8.8.8".to_string()],
            netdev: Some("eth3".into()),
            registered: Some(CeregInfo {
                n: 2,
                stat: 1,
                tac: Some(0x01A4),
                cell_id: Some(0x00B7C901),
                act: Some(7),
            }),
        });
        let j = serde_json::to_string(&s).unwrap();
        assert!(j.contains("\"state\":\"up\""));
        assert!(j.contains("\"addr1\":\"10.0.0.5\""));
        assert!(j.contains("\"addr2\":null"));
        assert!(j.contains("\"dns\":[\"8.8.8.8\"]"));
        assert!(j.contains("\"netdev\":\"eth3\""));
        assert!(j.contains("\"registered\":"));
        assert!(j.contains("\"stat\":1"));
    }

    #[test]
    fn ndjson_failed_snapshot() {
        use crate::engine::bringup::state::SessionFailed;
        let s = SessionState::Failed(SessionFailed {
            kind: FailureKind::SimLocked,
            detail: "CPIN: SimPin".into(),
        });
        let j = serde_json::to_string(&s).unwrap();
        assert!(j.contains("\"state\":\"failed\""));
        assert!(j.contains("\"kind\":\"sim_locked\""));
        assert!(j.contains("\"detail\":\"CPIN: SimPin\""));
    }

    #[test]
    fn ndjson_skipped_with_io_detail_snapshot() {
        use crate::engine::bringup::state::{SessionSkipped, SkipReason};
        // print_state_with_detail uses a flattened wrapper struct rather
        // than string-poking the produced JSON. Re-derive the same shape
        // here and assert it parses as a single object with the expected
        // keys.
        #[derive(serde::Serialize)]
        struct WithDetail<'a> {
            #[serde(flatten)]
            state: &'a SessionState,
            _io_detail: &'a str,
        }
        let s = SessionState::Skipped(SessionSkipped {
            reason: SkipReason::UsbNotPresent,
        });
        let j = serde_json::to_string(&WithDetail {
            state: &s,
            _io_detail: "usb port 2-1.1 not enumerated",
        })
        .unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&j).expect("valid json");
        assert_eq!(parsed["state"], "skipped");
        assert_eq!(parsed["reason"], "usb_not_present");
        assert_eq!(parsed["_io_detail"], "usb port 2-1.1 not enumerated");
    }

    #[test]
    fn describe_step_table() {
        assert!(describe_step(&Step::CheckSim).contains("AT+CPIN"));
        assert!(describe_step(&Step::CycleRadio).contains("CFUN=1"));
        assert_eq!(
            describe_step(&Step::ConfigurePdp {
                cid: 1,
                pdp_type: PdpType::Ipv4V6,
                apn: "internet".into(),
            }),
            "AT+CGDCONT=1,\"IPV4V6\",\"internet\""
        );
        assert!(describe_step(&Step::ActivatePdp { cid: 1 }).contains("CGACT=1,1"));
    }
}
