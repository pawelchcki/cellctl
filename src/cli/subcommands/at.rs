//! `cellctl at` — open a tty to a modem and run AT commands.
//!
//! Selection precedence is encoded in the [`Selector`] enum's
//! variants — illegal combinations like "both `--tty` and `--modem`
//! at once" are unrepresentable rather than caught at runtime:
//!
//!   --tty PATH         → [`Selector::Tty`]    (direct local tty)
//!   --modem NAME       → [`Selector::Alias`]  (persisted alias)
//!   (no selector)      → [`Selector::Auto`]   (sysfs autodetect)
//!
//! ```text
//! cellctl at --list
//! cellctl at --tty=/dev/ttyUSB2 [--baud=115200] +CSQ
//! cellctl at --modem bench +CSQ
//! cellctl at +CSQ                        # local autodetect
//! cellctl at --tty=/dev/ttyUSB2 --capture=/tmp/csq.dump +CSQ
//! ```
//!
//! Output: one NDJSON record on stdout per command.
//!
//! `--capture=<file>` wraps the tty transport in
//! [`at_engine::recording::RecordingTransport`] so every TX/RX byte
//! streams into a file in the same wire format `cellctl capture` and
//! `cellctl bringup --capture` produce — the dump is a drop-in fixture
//! for `cellctl dump cut|grep|redact` and `at_engine::replay`.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use nolibc_rt::{eprintln, println};

use at_engine::recording::RecordingTransport;

use crate::at::commands::{cli_dispatch_json, CLI_COMMANDS};
use crate::cli::discovery::{self, DetectionResult, DetectionWarning};
use crate::collector::config::{self, LoadError, ModemConfig, ModemLocator};
use crate::dump_writer::FileDumpSink;
use crate::engine::session::cellctl_session;
use crate::engine::transport::Transport;
use crate::platform::tty::TtyTransport;

/// Default baud rate for FM350 / Quectel-class modems. Override with --baud.
pub const DEFAULT_BAUD: u32 = 115_200;

#[derive(Debug, Eq, PartialEq)]
pub enum Action {
    /// Print the wire-format command list and exit (`--list`).
    List,
    /// Run one named command, e.g. `+CSQ`.
    One(String),
}

/// Which modem the user picked. Encoded as a 3-variant enum so
/// "both `--tty` and `--modem`" is unrepresentable, not a runtime
/// check.
#[derive(Debug, Default, Eq, PartialEq, Clone)]
pub enum Selector {
    /// No selector flag passed; resolve via sysfs autodetect.
    #[default]
    Auto,
    /// `--tty PATH` — open the device directly.
    Tty(crate::topology::TtyDevPath),
    /// `--modem NAME` — look up the persisted alias.
    Alias(String),
}

/// Resolved transport target — what `run` actually opens.
#[derive(Debug, Eq, PartialEq, Clone)]
pub struct Target {
    pub path: crate::topology::TtyDevPath,
    pub baud: u32,
}

#[derive(Debug)]
pub struct Args {
    pub selector: Selector,
    /// Explicit `--baud` override. Catalog/alias defaults fill in
    /// otherwise; see [`ModemConfig::resolved_baud`].
    pub baud: Option<u32>,
    /// Optional `--capture=<file>` dump path. When set, the tty is
    /// wrapped in [`at_engine::recording::RecordingTransport`] so every
    /// TX/RX byte streams to the file in the same wire format
    /// `cellctl capture` and `cellctl bringup --capture` produce.
    pub capture: Option<String>,
    pub action: Action,
}

#[derive(Debug)]
pub enum AtError {
    Usage(String),
    /// Autodetect found no supported modems on this host. Distinct
    /// from [`AtError::Multiple`] so the CLI can suggest "is the
    /// modem plugged in?" vs "which one did you mean?" with
    /// different messages.
    NoModem,
    /// Autodetect found more than one supported modem; lists each
    /// modem's locator (USB port path or DevPath) so the operator can
    /// pick one with `--modem` or `cellctl modems add`.
    Multiple {
        locators: Vec<String>,
    },
    /// `--modem NAME` couldn't be resolved.
    AliasNotFound(String),
    /// `--modem NAME` referred to a `usb_port` that no detected
    /// modem currently sits at.
    AliasPortMissing {
        name: String,
        port: String,
    },
    /// Sysfs walk reported "we matched a modem we can't see"
    /// (typically EACCES on the interface dir). Different remedy
    /// from [`AtError::NoModem`] — usually means try `sudo` or
    /// adjust udev rules.
    DetectObscured {
        warnings: Vec<DetectionWarning>,
    },
    /// Config loader failed (`--modem` resolution). Carries the
    /// structured [`LoadError`] so the CLI can format it without
    /// information loss.
    Config(LoadError),
}

impl AtError {
    /// Render the error to a human-readable line. Distinct from
    /// `Display` because some variants carry advice the parser
    /// shouldn't be aware of.
    pub fn message(&self) -> String {
        match self {
            AtError::Usage(m) => m.clone(),
            AtError::NoModem => {
                "no supported modem detected — pass --tty or --modem to override".into()
            }
            AtError::Multiple { locators } => format!(
                "{} modems detected ({}) — pass --tty or persist with `cellctl modems add`",
                locators.len(),
                locators.join(", ")
            ),
            AtError::AliasNotFound(name) => format!("--modem: unknown alias `{name}`"),
            AtError::AliasPortMissing { name, port } => {
                format!("modem `{name}` configured at usb_port `{port}` not found in detect output")
            }
            AtError::DetectObscured { warnings } => {
                let detail = warnings
                    .iter()
                    .map(|w| format!("{:?} {} (errno {})", w.step, w.path, w.errno))
                    .collect::<Vec<_>>()
                    .join("; ");
                format!(
                    "modem detection blocked by IO errors — try sudo or check udev rules. \
                     details: {detail}"
                )
            }
            AtError::Config(e) => format!("config: {e}"),
        }
    }
}

/// Internal scratch state for argv parsing — exists only inside
/// `parse_args` so the public [`Selector`] never has the illegal
/// "both fields set" shape.
#[derive(Default)]
struct SelectorScratch {
    tty: Option<String>,
    alias: Option<String>,
}

impl SelectorScratch {
    fn into_selector(self) -> Result<Selector, AtError> {
        match (self.tty, self.alias) {
            (Some(p), None) => Ok(Selector::Tty(p.into())),
            (None, Some(n)) => Ok(Selector::Alias(n)),
            (None, None) => Ok(Selector::Auto),
            (Some(_), Some(_)) => Err(AtError::Usage("--tty is exclusive with --modem".into())),
        }
    }
}

/// Parse argv. Selectors and `+CMD` mix in any order.
pub fn parse_args<I, S>(args: I) -> Result<Args, AtError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut scratch = SelectorScratch::default();
    let mut baud: Option<u32> = None;
    let mut capture: Option<String> = None;
    let mut action: Option<Action> = None;
    let raw: Vec<String> = args.into_iter().map(|s| s.as_ref().to_string()).collect();
    let mut i = 0;
    while i < raw.len() {
        let arg = &raw[i];
        if let Some(v) = take(arg, "--tty", &raw, &mut i)? {
            scratch.tty = Some(v);
        } else if let Some(v) = take(arg, "--modem", &raw, &mut i)? {
            scratch.alias = Some(v);
        } else if let Some(v) = take(arg, "--baud", &raw, &mut i)? {
            let n: u32 = v
                .parse()
                .map_err(|_| AtError::Usage(format!("invalid --baud: {v}")))?;
            if n == 0 {
                return Err(AtError::Usage("--baud must be > 0".into()));
            }
            baud = Some(n);
        } else if let Some(v) = take(arg, "--capture", &raw, &mut i)? {
            if v.is_empty() {
                return Err(AtError::Usage("--capture: empty path".into()));
            }
            capture = Some(v);
        } else if arg == "--list" {
            action = Some(Action::List);
        } else if arg.starts_with('+') {
            action = Some(Action::One(arg.clone()));
        } else if arg == "--help" || arg == "-h" {
            return Err(AtError::Usage(usage()));
        } else {
            return Err(AtError::Usage(format!("unrecognised argument: {arg}")));
        }
        i += 1;
    }

    let action =
        action.ok_or_else(|| AtError::Usage("expected --list or a +COMMAND positional".into()))?;

    if matches!(action, Action::List) {
        return Ok(Args {
            selector: Selector::Auto,
            baud,
            capture,
            action,
        });
    }

    let selector = scratch.into_selector()?;
    Ok(Args {
        selector,
        baud,
        capture,
        action,
    })
}

/// Take a `--flag VAL` or `--flag=VAL`. Sets `idx` to the index of
/// the last consumed token; the caller's loop bumps once at the
/// end. Returns `Ok(None)` when the arg doesn't match.
fn take(arg: &str, flag: &str, raw: &[String], idx: &mut usize) -> Result<Option<String>, AtError> {
    let prefix_eq = format!("{flag}=");
    if let Some(v) = arg.strip_prefix(&prefix_eq) {
        return Ok(Some(v.to_string()));
    }
    if arg == flag {
        let next = raw
            .get(*idx + 1)
            .ok_or_else(|| AtError::Usage(format!("{flag} needs a value")))?;
        if next.starts_with('-') || next.starts_with('+') {
            return Err(AtError::Usage(format!(
                "{flag} needs a value (got `{next}`, looks like another argument)"
            )));
        }
        *idx += 1;
        return Ok(Some(next.clone()));
    }
    Ok(None)
}

fn usage() -> String {
    "\
usage:
  cellctl at --list
  cellctl at [--baud=N] [--capture=<file>]
            [--tty=/dev/ttyUSB2 | --modem NAME]
            +COMMAND"
        .into()
}

/// Resolve a [`Selector`] into a concrete [`Target`].
///
/// The autodetect / alias-lookup branches do sysfs IO, hence the
/// dedicated entry point — `parse_args` stays IO-free. Returns the
/// target plus any obscuring detection warnings so `run` can surface
/// them on the happy path; without this, a host with one visible
/// modem plus another hidden behind EACCES would silently use the
/// visible one with no clue that detection was incomplete.
pub fn resolve(
    selector: &Selector,
    baud_override: Option<u32>,
) -> Result<(Target, Vec<DetectionWarning>), AtError> {
    match selector {
        Selector::Tty(path) => Ok((
            Target {
                path: path.as_str().into(),
                baud: baud_override.unwrap_or(DEFAULT_BAUD),
            },
            Vec::new(),
        )),
        Selector::Alias(name) => {
            let cfg = config::load_cli().map_err(AtError::Config)?;
            let m: &ModemConfig = cfg
                .modems
                .iter()
                .find(|m| m.name == *name)
                .ok_or_else(|| AtError::AliasNotFound(name.clone()))?;
            // Sysfs is only consulted for the UsbPortPath branch, which
            // needs to map the port to a tty and may want catalog
            // baud. DevPath aliases already carry the tty, so skip the
            // walk entirely — both faster and quieter on hosts where
            // /sys/bus/usb is unreadable.
            match &m.locator {
                ModemLocator::UsbPortPath(_) => {
                    let detection = discovery::detect_local();
                    let target = resolve_alias_with(m, baud_override, &detection)?;
                    Ok((target, obscuring_warnings(&detection)))
                }
                ModemLocator::DevPath(_) => {
                    let target = resolve_alias_with(m, baud_override, &DetectionResult::default())?;
                    Ok((target, Vec::new()))
                }
            }
        }
        Selector::Auto => {
            let detection = discovery::detect_local();
            let target = pick_one(&detection, baud_override)?;
            Ok((target, obscuring_warnings(&detection)))
        }
    }
}

/// Pull just the obscuring warnings out of a detection so callers can
/// nudge the operator toward `sudo` even when a usable modem was
/// resolved. Filters to `ReadIface` warnings specifically — `ReadId`
/// failures on unrelated devices are not a "modem hidden behind
/// permissions" signal and would mislead the operator if surfaced
/// under the "other modems may be present" phrasing.
fn obscuring_warnings(detection: &DetectionResult) -> Vec<DetectionWarning> {
    detection
        .warnings
        .iter()
        .filter(|w| {
            matches!(
                w.step,
                crate::platform::usb_resolve::DetectionStep::ReadIface
            )
        })
        .cloned()
        .collect()
}

/// Pure-logic alias resolver: takes a pre-computed
/// [`DetectionResult`] so callers (and tests) can inject a fixture
/// instead of touching real sysfs.
pub fn resolve_alias_with(
    m: &ModemConfig,
    baud_override: Option<u32>,
    detection: &DetectionResult,
) -> Result<Target, AtError> {
    match &m.locator {
        ModemLocator::DevPath(p) => {
            // No way to consult the catalog without the port path.
            let baud = m.resolved_baud(baud_override, None);
            Ok(Target {
                path: p.clone(),
                baud,
            })
        }
        ModemLocator::UsbPortPath(port_path) => {
            let port = port_path.as_str();
            let hit = detection.found.iter().find(|d| match &d.locator {
                ModemLocator::UsbPortPath(p) => p.as_str() == port,
                _ => false,
            });
            match hit {
                Some(d) => {
                    let baud = m.resolved_baud(baud_override, Some(d.modem));
                    Ok(Target {
                        path: d.tty.clone(),
                        baud,
                    })
                }
                None => {
                    // Detection ran but didn't see this port. If the
                    // walk hit obscuring errors, that's the more
                    // useful diagnostic; otherwise the alias is
                    // genuinely stale.
                    if detection.has_obscuring_errors() {
                        Err(AtError::DetectObscured {
                            warnings: detection.warnings.clone(),
                        })
                    } else {
                        Err(AtError::AliasPortMissing {
                            name: m.name.clone(),
                            port: port.into(),
                        })
                    }
                }
            }
        }
    }
}

/// Pure-logic autodetect picker: takes a pre-computed
/// [`DetectionResult`] so the 0/1/many branching is unit-testable.
pub fn pick_one(
    detection: &DetectionResult,
    baud_override: Option<u32>,
) -> Result<Target, AtError> {
    match detection.found.len() {
        0 => {
            if detection.has_obscuring_errors() {
                Err(AtError::DetectObscured {
                    warnings: detection.warnings.clone(),
                })
            } else {
                Err(AtError::NoModem)
            }
        }
        1 => {
            let only = &detection.found[0];
            // Synthesize a transient ModemConfig from the catalog
            // hit so resolved_baud applies the same precedence as
            // the alias path. The catalog's default_baud beats the
            // 115_200 floor; --baud overrides everything.
            let synthetic = ModemConfig {
                name: only.modem.model.into(),
                locator: only.locator.clone(),
                baud: None,
                session: Default::default(),
            };
            let baud = synthetic.resolved_baud(baud_override, Some(only.modem));
            Ok(Target {
                path: only.tty.clone(),
                baud,
            })
        }
        _ => Err(AtError::Multiple {
            locators: detection
                .found
                .iter()
                .map(|d| match &d.locator {
                    ModemLocator::UsbPortPath(p) => p.as_str().into(),
                    ModemLocator::DevPath(p) => p.as_str().into(),
                })
                .collect(),
        }),
    }
}

/// Run the parsed `Args`. Returns the process exit code.
pub fn run(args: Args) -> i32 {
    if matches!(args.action, Action::List) {
        for n in CLI_COMMANDS {
            println!("{n}");
        }
        return 0;
    }
    let (target, obscuring) = match resolve(&args.selector, args.baud) {
        Ok(t) => t,
        Err(e @ AtError::Usage(_)) => {
            eprintln!("{}", e.message());
            return 64;
        }
        Err(e) => {
            eprintln!("{}", e.message());
            return 2;
        }
    };
    for w in &obscuring {
        eprintln!(
            "warning: detection blocked at {:?} {} (errno {}); other modems may be present",
            w.step, w.path, w.errno
        );
    }

    let transport = match TtyTransport::open(target.path.as_str(), target.baud) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("open {}: {}", target.path, e.message());
            return 2;
        }
    };

    // `--capture=<file>` wraps the tty in `RecordingTransport` so the
    // engine sees the same `Transport` trait whether or not we're
    // recording. The dump file uses the same wire format `cellctl
    // capture` and `cellctl bringup --capture` produce, so it's a
    // drop-in fixture for `cellctl dump` / `at_engine::replay`.
    match args.capture.as_deref() {
        Some(path) => match FileDumpSink::create(path) {
            Ok(sink) => run_one(args.action, RecordingTransport::new(transport, sink)),
            Err(e) => {
                eprintln!("open {}: errno {}", path, e.raw_os_error());
                2
            }
        },
        None => run_one(args.action, transport),
    }
}

fn run_one<T: Transport>(action: Action, transport: T) -> i32 {
    let mut session = cellctl_session(transport);
    let Action::One(name) = action else {
        unreachable!("List handled above");
    };
    match cli_dispatch_json(&name, &mut session) {
        Ok(json) => {
            println!(
                "{{\"name\":{},\"ok\":true,\"response\":{}}}",
                json_escape(&name),
                json
            );
            0
        }
        Err(msg) => {
            println!(
                "{{\"name\":{},\"ok\":false,\"error\":{}}}",
                json_escape(&name),
                json_escape(&msg)
            );
            1
        }
    }
}

fn json_escape(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| String::from("\"\""))
}

/// Top-level entry: parse args and run.
pub fn dispatch<I, S>(args: I) -> i32
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    match parse_args(args) {
        Ok(a) => run(a),
        Err(e @ AtError::Usage(_)) => {
            eprintln!("{}", e.message());
            64
        }
        Err(e) => {
            eprintln!("{}", e.message());
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::discovery::DetectedModem;
    use crate::modems::FM350_GL;
    use crate::platform::usb_resolve::{DetectionStep, DetectionWarning};

    fn parse(argv: &[&str]) -> Result<Args, AtError> {
        parse_args(argv.iter().copied())
    }

    #[test]
    fn list_does_not_require_selector() {
        let a = parse(&["--list"]).unwrap();
        assert_eq!(a.action, Action::List);
    }

    #[test]
    fn space_form_works_for_tty_and_baud() {
        let a = parse(&["--tty", "/dev/ttyUSB2", "--baud", "9600", "+CSQ"]).unwrap();
        assert_eq!(a.selector, Selector::Tty("/dev/ttyUSB2".into()));
        assert_eq!(a.baud, Some(9600));
        assert_eq!(a.action, Action::One("+CSQ".into()));
    }

    #[test]
    fn equals_form_works() {
        let a = parse(&["--tty=/dev/ttyUSB0", "--baud=460800", "+CESQ"]).unwrap();
        assert_eq!(a.selector, Selector::Tty("/dev/ttyUSB0".into()));
        assert_eq!(a.baud, Some(460_800));
    }

    #[test]
    fn modem_alias_selector() {
        let a = parse(&["--modem", "bench", "+CSQ"]).unwrap();
        assert_eq!(a.selector, Selector::Alias("bench".into()));
    }

    #[test]
    fn no_selector_means_auto() {
        let a = parse(&["+CSQ"]).unwrap();
        assert_eq!(a.selector, Selector::Auto);
    }

    #[test]
    fn tty_excludes_modem() {
        let err = parse(&["--tty", "/dev/x", "--modem", "bench", "+CSQ"]).unwrap_err();
        assert!(matches!(err, AtError::Usage(m) if m.contains("exclusive")));
    }

    #[test]
    fn tty_without_value_errors() {
        match parse(&["--tty", "+CSQ"]) {
            Err(AtError::Usage(m)) => assert!(m.contains("--tty"), "got: {m}"),
            other => panic!("expected --tty needs-a-value error, got {other:?}"),
        }
    }

    #[test]
    fn invalid_baud_errors() {
        match parse(&["--tty=/dev/x", "--baud=not_a_number", "+CSQ"]) {
            Err(AtError::Usage(m)) => assert!(m.contains("baud"), "got: {m}"),
            other => panic!("expected usage error, got {other:?}"),
        }
    }

    #[test]
    fn baud_zero_rejected() {
        assert!(matches!(
            parse(&["--tty=/dev/x", "--baud=0", "+CSQ"]),
            Err(AtError::Usage(m)) if m.contains("--baud must be > 0")
        ));
    }

    #[test]
    fn capture_path_parsed_equals_form() {
        let a = parse(&["--tty=/dev/x", "--capture=/tmp/at.dump", "+CSQ"]).unwrap();
        assert_eq!(a.capture.as_deref(), Some("/tmp/at.dump"));
    }

    #[test]
    fn capture_path_parsed_space_form() {
        let a = parse(&["--tty", "/dev/x", "--capture", "/tmp/at.dump", "+CSQ"]).unwrap();
        assert_eq!(a.capture.as_deref(), Some("/tmp/at.dump"));
    }

    #[test]
    fn capture_default_none() {
        let a = parse(&["--tty=/dev/x", "+CSQ"]).unwrap();
        assert!(a.capture.is_none());
    }

    #[test]
    fn capture_empty_path_rejected() {
        match parse(&["--tty=/dev/x", "--capture=", "+CSQ"]) {
            Err(AtError::Usage(m)) => assert!(m.contains("empty"), "got: {m}"),
            other => panic!("expected empty-path error, got {other:?}"),
        }
    }

    #[test]
    fn cli_commands_table_is_non_empty() {
        assert!(CLI_COMMANDS.contains(&"+CSQ"));
        assert!(CLI_COMMANDS.contains(&"+CESQ"));
        assert!(CLI_COMMANDS.contains(&"+CEREG?"));
        assert!(CLI_COMMANDS.len() >= 15);
    }

    #[test]
    fn resolve_explicit_tty() {
        let (t, warnings) = resolve(&Selector::Tty("/dev/ttyUSB2".into()), Some(115_200)).unwrap();
        assert_eq!(t.path, "/dev/ttyUSB2");
        assert_eq!(t.baud, 115_200);
        // The Tty selector skips detection entirely — no sysfs walk,
        // no warnings to surface.
        assert!(warnings.is_empty());
    }

    #[test]
    fn obscuring_warnings_returned_when_present() {
        let det = detection_with_obscuring();
        let warnings = obscuring_warnings(&det);
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].step, DetectionStep::ReadIface);
    }

    #[test]
    fn obscuring_warnings_empty_for_clean_detection() {
        let det = fixture_detection(alloc::vec![fm350_at("2-1.2", "/dev/ttyUSB2")]);
        assert!(obscuring_warnings(&det).is_empty());
    }

    fn fixture_detection(found: Vec<DetectedModem>) -> DetectionResult {
        DetectionResult {
            found,
            warnings: Vec::new(),
        }
    }

    fn detection_with_obscuring() -> DetectionResult {
        DetectionResult {
            found: Vec::new(),
            warnings: alloc::vec![DetectionWarning {
                step: DetectionStep::ReadIface,
                path: "/sys/.../2-1.2:1.6".into(),
                errno: 13,
            }],
        }
    }

    fn fm350_at(port: &str, tty: &str) -> DetectedModem {
        DetectedModem {
            modem: &FM350_GL,
            locator: ModemLocator::UsbPortPath(port.into()),
            tty: tty.into(),
        }
    }

    #[test]
    fn resolve_alias_dev_path_no_catalog() {
        let m = ModemConfig {
            name: "bench".into(),
            locator: ModemLocator::DevPath("/dev/ttyUSB2".into()),
            baud: Some(230_400),
            session: Default::default(),
        };
        let target = resolve_alias_with(&m, None, &fixture_detection(Vec::new())).unwrap();
        assert_eq!(target.path, "/dev/ttyUSB2");
        assert_eq!(target.baud, 230_400);
    }

    #[test]
    fn resolve_alias_usb_port_with_match_uses_catalog_baud() {
        let m = ModemConfig {
            name: "bench".into(),
            locator: ModemLocator::UsbPortPath("2-1.2".into()),
            baud: None,
            session: Default::default(),
        };
        let detection = fixture_detection(alloc::vec![fm350_at("2-1.2", "/dev/ttyUSB2")]);
        let target = resolve_alias_with(&m, None, &detection).unwrap();
        assert_eq!(target.path, "/dev/ttyUSB2");
        assert_eq!(target.baud, FM350_GL.default_baud);
    }

    #[test]
    fn resolve_alias_usb_port_missing_yields_alias_port_missing() {
        let m = ModemConfig {
            name: "bench".into(),
            locator: ModemLocator::UsbPortPath("2-1.2".into()),
            baud: None,
            session: Default::default(),
        };
        let detection = fixture_detection(Vec::new());
        let err = resolve_alias_with(&m, None, &detection).unwrap_err();
        match err {
            AtError::AliasPortMissing { name, port } => {
                assert_eq!(name, "bench");
                assert_eq!(port, "2-1.2");
            }
            other => panic!("got {other:?}"),
        }
    }

    #[test]
    fn resolve_alias_usb_port_obscured_yields_detect_obscured() {
        let m = ModemConfig {
            name: "bench".into(),
            locator: ModemLocator::UsbPortPath("2-1.2".into()),
            baud: None,
            session: Default::default(),
        };
        let err = resolve_alias_with(&m, None, &detection_with_obscuring()).unwrap_err();
        assert!(matches!(err, AtError::DetectObscured { .. }));
    }

    #[test]
    fn baud_override_beats_alias_and_catalog() {
        let m = ModemConfig {
            name: "x".into(),
            locator: ModemLocator::UsbPortPath("2-1.2".into()),
            baud: Some(115_200),
            session: Default::default(),
        };
        let detection = fixture_detection(alloc::vec![fm350_at("2-1.2", "/dev/ttyUSB2")]);
        let t = resolve_alias_with(&m, Some(9600), &detection).unwrap();
        assert_eq!(t.baud, 9600);
    }

    #[test]
    fn pick_one_no_modem() {
        let err = pick_one(&fixture_detection(Vec::new()), None).unwrap_err();
        assert!(matches!(err, AtError::NoModem));
    }

    #[test]
    fn pick_one_obscured() {
        let err = pick_one(&detection_with_obscuring(), None).unwrap_err();
        assert!(matches!(err, AtError::DetectObscured { .. }));
    }

    #[test]
    fn pick_one_single_uses_catalog_baud() {
        let detection = fixture_detection(alloc::vec![fm350_at("2-1.2", "/dev/ttyUSB2")]);
        let t = pick_one(&detection, None).unwrap();
        assert_eq!(t.path, "/dev/ttyUSB2");
        assert_eq!(t.baud, FM350_GL.default_baud);
    }

    #[test]
    fn pick_one_multiple_lists_locators() {
        let detection = fixture_detection(alloc::vec![
            fm350_at("2-1.2", "/dev/ttyUSB2"),
            fm350_at("2-1.4", "/dev/ttyUSB6"),
        ]);
        let err = pick_one(&detection, None).unwrap_err();
        match err {
            AtError::Multiple { locators } => {
                assert_eq!(locators, alloc::vec!["2-1.2".to_string(), "2-1.4".into()]);
            }
            other => panic!("got {other:?}"),
        }
    }
}
