//! `cellctl modems` — catalog inspection, on-host detection, persisted
//! aliases.
//!
//! ```text
//! cellctl modems list                                            # supported catalog rows
//! cellctl modems detect                                          # present devices, NDJSON
//! cellctl modems add    <name>
//!                       (--usb-port 2-1.2 | --dev-path /dev/ttyUSB2)
//!                       [--baud 115200]
//! cellctl modems remove <name>
//! ```

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use nolibc_rt::{eprintln, println};

use crate::cli::discovery;
use crate::collector::config::{self, DaemonConfig, LoadError, ModemConfig, ModemLocator};
use crate::modems::SUPPORTED;

/// Parsed action for `cellctl modems …`. The CLI dispatch builds one
/// of these and hands it to [`run`]; pure parsing keeps argv handling
/// unit-testable.
#[derive(Debug, Eq, PartialEq)]
pub enum Action {
    List,
    Detect,
    Add(AddSpec),
    Remove(String),
}

#[derive(Debug, Eq, PartialEq)]
pub struct AddSpec {
    pub name: String,
    pub locator: ModemLocator,
    pub baud: Option<u32>,
}

#[derive(Debug)]
pub enum ModemsError {
    Usage(String),
    /// Config loader / persister failed. Carries the structured
    /// [`LoadError`] so the CLI can format it without information loss.
    Load(LoadError),
    /// `add` with a name that already exists in the user file.
    Exists(String),
    /// `remove` against a name not present in the user file.
    Unknown(String),
}

pub fn dispatch<I, S>(args: I) -> i32
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut iter = args.into_iter();
    let sub = match iter.next() {
        Some(s) => s.as_ref().to_string(),
        None => {
            eprintln!("{}", usage());
            return 64;
        }
    };
    let rest: Vec<String> = iter.map(|s| s.as_ref().to_string()).collect();
    let action = match parse_action(&sub, rest.iter().map(|s| s.as_str())) {
        Ok(a) => a,
        Err(ModemsError::Usage(m)) => {
            eprintln!("{m}");
            return 64;
        }
        Err(other) => {
            eprintln!("{}", error_message(&other));
            return 1;
        }
    };
    match run(action) {
        Ok(code) => code,
        Err(ModemsError::Usage(m)) => {
            eprintln!("{m}");
            64
        }
        Err(other) => {
            eprintln!("{}", error_message(&other));
            1
        }
    }
}

fn error_message(e: &ModemsError) -> String {
    match e {
        ModemsError::Usage(m) => m.clone(),
        ModemsError::Load(m) => format!("config: {m}"),
        ModemsError::Exists(n) => format!("modem `{n}` already exists in user config"),
        ModemsError::Unknown(n) => format!("no modem named `{n}` in user config"),
    }
}

/// Pure-logic parser used by tests.
pub fn parse_action<'a, I>(sub: &str, args: I) -> Result<Action, ModemsError>
where
    I: IntoIterator<Item = &'a str>,
{
    match sub {
        "list" => {
            let any = args.into_iter().next();
            if any.is_some() {
                return Err(ModemsError::Usage(
                    "modems list: no arguments expected".into(),
                ));
            }
            Ok(Action::List)
        }
        "detect" => {
            let any = args.into_iter().next();
            if any.is_some() {
                return Err(ModemsError::Usage(
                    "modems detect: no arguments expected".into(),
                ));
            }
            Ok(Action::Detect)
        }
        "add" => parse_add(args).map(Action::Add),
        "remove" | "rm" => {
            let mut iter = args.into_iter();
            let name = iter
                .next()
                .ok_or_else(|| ModemsError::Usage("modems remove: <name> required".into()))?;
            if iter.next().is_some() {
                return Err(ModemsError::Usage(
                    "modems remove: too many arguments".into(),
                ));
            }
            Ok(Action::Remove(name.to_string()))
        }
        "--help" | "-h" | "help" => Err(ModemsError::Usage(usage())),
        other => Err(ModemsError::Usage(format!(
            "unknown `modems` action: {other}\n{}",
            usage()
        ))),
    }
}

fn parse_add<'a, I>(args: I) -> Result<AddSpec, ModemsError>
where
    I: IntoIterator<Item = &'a str>,
{
    let mut iter = args.into_iter();
    let name = iter
        .next()
        .ok_or_else(|| ModemsError::Usage("modems add: <name> required".into()))?
        .to_string();
    if name.starts_with('-') {
        return Err(ModemsError::Usage(format!(
            "modems add: <name> required (got `{name}`, looks like a flag)"
        )));
    }

    let mut usb_port: Option<String> = None;
    let mut dev_path: Option<String> = None;
    let mut baud: Option<u32> = None;

    while let Some(a) = iter.next() {
        if let Some(v) = take_value(a, "--usb-port", &mut iter)? {
            if usb_port.is_some() || dev_path.is_some() {
                return Err(ModemsError::Usage(
                    "modems add: only one of --usb-port / --dev-path".into(),
                ));
            }
            usb_port = Some(v);
        } else if let Some(v) = take_value(a, "--dev-path", &mut iter)? {
            if usb_port.is_some() || dev_path.is_some() {
                return Err(ModemsError::Usage(
                    "modems add: only one of --usb-port / --dev-path".into(),
                ));
            }
            dev_path = Some(v);
        } else if let Some(v) = take_value(a, "--baud", &mut iter)? {
            // Mirror the parser's `1..=4_000_000` range so we can't
            // write a config the loader will reject on next run.
            let n: u32 = v
                .parse()
                .map_err(|_| ModemsError::Usage(format!("modems add: invalid --baud: {v}")))?;
            if !(1..=4_000_000).contains(&n) {
                return Err(ModemsError::Usage(format!(
                    "modems add: --baud {v} out of range (expected 1..=4000000)"
                )));
            }
            baud = Some(n);
        } else {
            return Err(ModemsError::Usage(format!(
                "modems add: unrecognised argument: {a}"
            )));
        }
    }

    let locator = match (usb_port, dev_path) {
        (Some(p), None) => ModemLocator::UsbPortPath(p.into()),
        (None, Some(d)) => ModemLocator::DevPath(d.into()),
        (None, None) => {
            return Err(ModemsError::Usage(
                "modems add: --usb-port or --dev-path required".into(),
            ))
        }
        (Some(_), Some(_)) => unreachable!("guarded above"),
    };

    Ok(AddSpec {
        name,
        locator,
        baud,
    })
}

/// Take a value for a flag — handles both `--flag=value` and `--flag value`.
/// Returns `Ok(None)` when `arg` doesn't match `flag` at all.
fn take_value<'a, I>(arg: &str, flag: &str, iter: &mut I) -> Result<Option<String>, ModemsError>
where
    I: Iterator<Item = &'a str>,
{
    let prefix_eq = format!("{flag}=");
    if let Some(v) = arg.strip_prefix(&prefix_eq) {
        return Ok(Some(v.to_string()));
    }
    if arg == flag {
        let v = iter
            .next()
            .ok_or_else(|| ModemsError::Usage(format!("{flag} needs a value")))?;
        if v.starts_with('-') {
            return Err(ModemsError::Usage(format!(
                "{flag} needs a value (got `{v}`)"
            )));
        }
        return Ok(Some(v.to_string()));
    }
    Ok(None)
}

fn usage() -> String {
    "\
usage:
  cellctl modems list
  cellctl modems detect
  cellctl modems add NAME (--usb-port PORT | --dev-path PATH) [--baud N]
  cellctl modems remove NAME"
        .into()
}

/// Execute a parsed [`Action`].
pub fn run(action: Action) -> Result<i32, ModemsError> {
    match action {
        Action::List => run_list(),
        Action::Detect => run_detect(),
        Action::Add(spec) => run_add(spec),
        Action::Remove(name) => run_remove(name),
    }
}

fn run_list() -> Result<i32, ModemsError> {
    println!("vendor\tmodel\tvid\tpids\tat_iface\tdefault_baud");
    for m in SUPPORTED {
        let pids: Vec<String> = m.pids.iter().map(|p| format!("{p:04x}")).collect();
        println!(
            "{}\t{}\t{:04x}\t{}\t:1.{}\t{}",
            m.vendor,
            m.model,
            m.vid,
            pids.join(","),
            m.at_iface_descriptor,
            m.default_baud
        );
    }
    Ok(0)
}

fn run_detect() -> Result<i32, ModemsError> {
    let result = discovery::detect_local();
    for d in &result.found {
        println!("{}", discovery::to_ndjson(d));
    }
    // Surface obscuring warnings (matched modem we couldn't see)
    // on stderr so an empty stdout doesn't get mistaken for "no
    // modems plugged in" when the real cause is permissions.
    for w in &result.warnings {
        eprintln!("warning: {:?} {} (errno {})", w.step, w.path, w.errno);
    }
    // Exit 2 when the walker hit a permission/IO wall on a candidate
    // device — "no modem found" and "modem present but unreadable" must
    // be distinguishable to scripted health checks. Other (informational)
    // warnings keep exit 0 so that NDJSON pipelines stay friendly.
    if result.has_obscuring_errors() {
        return Ok(2);
    }
    Ok(0)
}

fn run_add(spec: AddSpec) -> Result<i32, ModemsError> {
    // Edit only the user layer. A name that exists *in the system file*
    // is allowed — that's the documented way to override a system entry
    // with a user one. Conflict detection is scoped to the user layer
    // so a second add of the same name still fails.
    let mut layer = config::load_user_layer().map_err(ModemsError::Load)?;
    if layer.modems.iter().any(|m| m.name == spec.name) {
        return Err(ModemsError::Exists(spec.name));
    }
    layer.modems.push(ModemConfig {
        name: spec.name.clone(),
        locator: spec.locator,
        baud: spec.baud,
        session: Default::default(),
    });
    let path = config::save_user_config(&layer).map_err(ModemsError::Load)?;
    println!("added {} → {}", spec.name, path);
    Ok(0)
}

fn run_remove(name: String) -> Result<i32, ModemsError> {
    // Edit only the user layer. Removing a name that exists only in
    // `/etc/cellctl/config.toml` would silently no-op (the entry would
    // reappear on the next merge), so we error instead — operators can
    // shadow a system entry by `add`-ing a user one of the same name.
    let mut layer = config::load_user_layer().map_err(ModemsError::Load)?;
    let before = layer.modems.len();
    layer.modems.retain(|m| m.name != name);
    if layer.modems.len() == before {
        return Err(ModemsError::Unknown(name));
    }
    let path = config::save_user_config(&layer).map_err(ModemsError::Load)?;
    println!("removed {} from {}", name, path);
    Ok(0)
}

/// Resolve a name in the merged CLI config to its `ModemConfig`. Used
/// by the `at` subcommand for `--modem NAME`.
pub fn resolve_alias<'a>(cfg: &'a DaemonConfig, name: &str) -> Option<&'a ModemConfig> {
    cfg.modems.iter().find(|m| m.name == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(sub: &str, args: &[&str]) -> Result<Action, ModemsError> {
        parse_action(sub, args.iter().copied())
    }

    #[test]
    fn list_takes_no_args() {
        assert_eq!(parse("list", &[]).unwrap(), Action::List);
        assert!(matches!(
            parse("list", &["foo"]),
            Err(ModemsError::Usage(_))
        ));
    }

    #[test]
    fn detect_takes_no_args() {
        assert_eq!(parse("detect", &[]).unwrap(), Action::Detect);
        assert!(matches!(
            parse("detect", &["--ssh", "x"]),
            Err(ModemsError::Usage(_))
        ));
    }

    #[test]
    fn add_minimal() {
        let a = parse("add", &["bench", "--usb-port", "2-1.2"]).unwrap();
        let spec = match a {
            Action::Add(s) => s,
            _ => panic!("expected add"),
        };
        assert_eq!(spec.name, "bench");
        assert_eq!(spec.locator, ModemLocator::UsbPortPath("2-1.2".into()));
        assert!(spec.baud.is_none());
    }

    #[test]
    fn add_with_baud() {
        let a = parse("add", &["bench", "--usb-port", "2-1.2", "--baud", "230400"]).unwrap();
        let spec = match a {
            Action::Add(s) => s,
            _ => panic!("expected add"),
        };
        assert_eq!(spec.baud, Some(230_400));
    }

    #[test]
    fn add_baud_out_of_range_rejected() {
        // The config parser rejects `modem.baud = 0` and `> 4_000_000`;
        // mirror the same range at the CLI boundary so we can't write
        // a config the loader will refuse on next run.
        for bad in &["0", "4000001", "9999999999"] {
            let err = parse("add", &["bench", "--usb-port", "2-1.2", "--baud", bad]).unwrap_err();
            assert!(
                matches!(err, ModemsError::Usage(m) if m.contains("--baud")),
                "baud={bad}"
            );
        }
    }

    #[test]
    fn add_dev_path_form() {
        let a = parse("add", &["bench", "--dev-path", "/dev/ttyUSB2"]).unwrap();
        match a {
            Action::Add(s) => {
                assert_eq!(s.locator, ModemLocator::DevPath("/dev/ttyUSB2".into()));
            }
            _ => panic!(),
        }
    }

    #[test]
    fn add_rejects_both_locators() {
        assert!(matches!(
            parse(
                "add",
                &["bench", "--usb-port", "2-1.2", "--dev-path", "/dev/x"],
            ),
            Err(ModemsError::Usage(_))
        ));
    }

    #[test]
    fn add_requires_locator() {
        assert!(matches!(
            parse("add", &["bench"]),
            Err(ModemsError::Usage(_))
        ));
    }

    #[test]
    fn equals_form_on_flags() {
        let a = parse("add", &["bench", "--usb-port=2-1.2", "--baud=9600"]).unwrap();
        if let Action::Add(s) = a {
            assert_eq!(s.baud, Some(9600));
            assert_eq!(s.locator, ModemLocator::UsbPortPath("2-1.2".into()));
        } else {
            panic!();
        }
    }

    #[test]
    fn remove_requires_name() {
        assert!(matches!(parse("remove", &[]), Err(ModemsError::Usage(_))));
    }

    #[test]
    fn remove_works() {
        match parse("remove", &["bench"]).unwrap() {
            Action::Remove(n) => assert_eq!(n, "bench"),
            _ => panic!(),
        }
    }

    #[test]
    fn unknown_subcommand() {
        assert!(matches!(parse("zzz", &[]), Err(ModemsError::Usage(_))));
    }
}
