//! Differential UCI parser coverage with a deliberately scoped oracle.
//!
//! The random gate only emits shapes that cellctl claims to support, then
//! compares them with the real `uci export` parser.  The edge-case arm instead
//! gives every out-of-subset shape a defined cellctl outcome: an error or a
//! visible metric, never a silent misparse.  Two former divergences
//! (double-quote backslash escapes, multi-token bare-value rejection) were
//! fixed in cellctl's parser and are now pinned as strict parity by
//! `uci_promoted_escape_and_multitoken_parity`.

#![cfg(feature = "testing")]

use std::fmt::Display;
use std::fs;
use std::path::{Path, PathBuf};

use cellctl::collector::uci::{load, UciErr};
use cellctl::observe::owned::OwnedEvent;
use cellctl::observe::testing::{Recorder, GLOBAL_OBSERVER_LOCK};
use ubus_testkit::{skip, UciCli, UciEntry, UciSection};

const SEEDS: u64 = 256;

// ---- deterministic PRNG (SplitMix64) --------------------------------

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed ^ 0xA076_1D64_78BD_642F)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u32) -> u32 {
        (self.next_u64() % u64::from(n)) as u32
    }

    fn chance(&mut self, numerator: u32, denominator: u32) -> bool {
        self.below(denominator) < numerator
    }
}

fn write_config(seed_or_label: impl Display, text: &str) -> (PathBuf, PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "cellctl-uci-parity-{}-{seed_or_label}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create UCI parity confdir");
    let file = dir.join("cellctl");
    fs::write(&file, text).expect("write UCI parity config");
    (dir, file)
}

fn remove_config(dir: &Path) {
    let _ = fs::remove_dir_all(dir);
}

fn locate_or_skip(test: &str) -> Option<UciCli> {
    let cli = UciCli::locate();
    if cli.is_none() {
        skip::or_skip(test, "uci CLI binary not reachable");
    }
    cli
}

fn load_file(file: &Path) -> Result<cellctl::collector::uci::CellctlUci, UciErr> {
    load(file.to_str().expect("temporary path must be UTF-8"))
}

fn metric_seen(recorder: &Recorder, name: &str) -> bool {
    recorder
        .drain()
        .iter()
        .any(|event| matches!(event, OwnedEvent::Metric(metric) if metric.name == name))
}

fn install_recorder(recorder: &'static Recorder) {
    let _ = recorder.drain();
    cellctl::observe::set_global(recorder);
}

fn option<'a>(section: &'a UciSection, key: &str) -> Option<&'a str> {
    section
        .entries
        .iter()
        .find_map(|(entry_key, entry)| match (entry_key == key, entry) {
            (true, UciEntry::Option(value)) => Some(value.as_str()),
            _ => None,
        })
}

fn list(section: &UciSection, key: &str) -> Vec<String> {
    section
        .entries
        .iter()
        .find_map(|(entry_key, entry)| match (entry_key == key, entry) {
            (true, UciEntry::List(values)) => Some(values.clone()),
            _ => None,
        })
        .unwrap_or_default()
}

fn reference_bool(value: &str) -> bool {
    matches!(value, "1" | "true" | "yes" | "on")
}

fn indent(rng: &mut Rng) -> &'static str {
    match rng.below(4) {
        0 => "",
        1 => "\t",
        2 => "  ",
        _ => "    ",
    }
}

fn random_token(rng: &mut Rng, min_len: u32, max_len: u32) -> String {
    const ALPHABET: &[u8] =
        b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789/._:,=+-";
    let len = min_len + rng.below(max_len - min_len + 1);
    let mut value = String::new();
    for _ in 0..len {
        value.push(char::from(
            ALPHABET[rng.below(ALPHABET.len() as u32) as usize],
        ));
    }
    value
}

fn modem_name(rng: &mut Rng) -> String {
    const FIRST: &[u8] = b"abcdefghijklmnopqrstuvwxyz";
    const REST: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789_";
    let len = 1 + rng.below(8);
    let mut name = String::new();
    name.push(char::from(FIRST[rng.below(FIRST.len() as u32) as usize]));
    for _ in 1..len {
        name.push(char::from(REST[rng.below(REST.len() as u32) as usize]));
    }
    name
}

fn list_value(rng: &mut Rng) -> String {
    let mut value = format!("AT+{}", random_token(rng, 2, 7));
    if rng.chance(3, 4) {
        value.push('=');
        value.push_str(&random_token(rng, 1, 5));
    }
    if rng.chance(1, 2) {
        value.push(' ');
        value.push_str(&random_token(rng, 1, 4));
    }
    if rng.chance(1, 3) {
        value.push(',');
        value.push_str(&random_token(rng, 1, 4));
    }
    if rng.chance(1, 5) {
        value.push('"');
        value.push_str(&random_token(rng, 1, 3));
        value.push('"');
    }
    value
}

fn render_value(rng: &mut Rng, value: &str) -> (String, bool) {
    let bare_allowed =
        !value.contains(|c: char| c.is_whitespace() || matches!(c, '\'' | '"' | '#' | '\\'));
    if value.contains('"') {
        return (format!("'{value}'"), true);
    }
    let form = if bare_allowed {
        rng.below(3)
    } else {
        rng.below(2)
    };
    match form {
        0 => (format!("'{value}'"), true),
        1 => (format!("\"{value}\""), true),
        _ => (value.to_owned(), false),
    }
}

fn push_entry(lines: &mut Vec<String>, rng: &mut Rng, directive: &str, key: &str, value: &str) {
    let (rendered, quoted) = render_value(rng, value);
    let trailing_comment = quoted && rng.chance(1, 5);
    let suffix = if trailing_comment {
        " # trailing comment"
    } else {
        ""
    };
    lines.push(format!(
        "{}{directive} {key} {rendered}{suffix}",
        indent(rng)
    ));
}

fn maybe_comment(lines: &mut Vec<String>, rng: &mut Rng) {
    if rng.chance(1, 4) {
        lines.push("# full-line comment".into());
    }
}

fn generate_config(seed: u64) -> String {
    let mut rng = Rng::new(seed);
    let mut lines = Vec::new();
    maybe_comment(&mut lines, &mut rng);

    if rng.chance(4, 5) {
        if rng.chance(1, 2) {
            lines.push("config daemon 'main'".into());
        } else {
            lines.push("config daemon".into());
        }
        if rng.chance(1, 2) {
            let state_dir = format!("/var/lib/cellctl/{}", random_token(&mut rng, 1, 8));
            push_entry(&mut lines, &mut rng, "option", "state_dir", &state_dir);
        }
        if rng.chance(1, 2) {
            let socket = format!("/var/run/{}.sock", random_token(&mut rng, 1, 8));
            push_entry(&mut lines, &mut rng, "option", "ubus_socket", &socket);
        }
        maybe_comment(&mut lines, &mut rng);
        if rng.chance(1, 2) {
            lines.push(String::new());
        }
    }

    for index in 0..rng.below(5) {
        if rng.chance(3, 5) {
            lines.push(format!("config modem '{}'", modem_name(&mut rng)));
        } else {
            lines.push("config modem".into());
        }

        if rng.chance(1, 2) {
            let device = if rng.chance(1, 2) {
                format!("/dev/ttyUSB{}", rng.below(16))
            } else {
                format!("2-1.{}", rng.below(8))
            };
            push_entry(&mut lines, &mut rng, "option", "device", &device);
        }
        if rng.chance(1, 2) {
            let apn = format!("{}{}", random_token(&mut rng, 2, 6), rng.below(10));
            push_entry(&mut lines, &mut rng, "option", "apn", &apn);
        }
        if rng.chance(1, 2) {
            let netdev = format!("wwan{}", rng.below(8));
            push_entry(&mut lines, &mut rng, "option", "netdev", &netdev);
        }
        if rng.chance(1, 2) {
            let reconcile =
                ["0", "1", "true", "false", "yes", "no", "on", "off"][rng.below(8) as usize];
            push_entry(&mut lines, &mut rng, "option", "reconcile", reconcile);
        }
        for _ in 0..rng.below(4) {
            let value = list_value(&mut rng);
            push_entry(&mut lines, &mut rng, "list", "override_pre_pdp", &value);
        }
        for _ in 0..rng.below(4) {
            let value = list_value(&mut rng);
            push_entry(
                &mut lines,
                &mut rng,
                "list",
                "override_post_register",
                &value,
            );
        }
        maybe_comment(&mut lines, &mut rng);
        if index + 1 < 4 && rng.chance(1, 2) {
            lines.push(String::new());
        }
    }

    let newline = if rng.chance(1, 2) { "\r\n" } else { "\n" };
    format!("{}{newline}", lines.join(newline))
}

macro_rules! assert_seed_eq {
    ($actual:expr, $expected:expr, $seed:expr, $text:expr, $label:expr) => {
        assert_eq!(
            $actual, $expected,
            "seed {}: {} mismatch\nconfig:\n{}",
            $seed, $label, $text
        )
    };
}

#[test]
fn uci_parity_in_subset_random_configs() {
    let Some(cli) = locate_or_skip("uci_parity_in_subset_random_configs") else {
        return;
    };

    for seed in 0..SEEDS {
        let text = generate_config(seed);
        let (dir, file) = write_config(seed, &text);
        let sections = cli
            .export_sections(&dir, "cellctl")
            .unwrap_or_else(|err| panic!("seed {seed}: uci export failed: {err}\nconfig:\n{text}"));
        let config = load_file(&file).unwrap_or_else(|err| {
            panic!("seed {seed}: cellctl load failed: {err}\nconfig:\n{text}")
        });

        assert!(
            sections
                .iter()
                .all(|section| matches!(section.kind.as_str(), "daemon" | "modem")),
            "seed {seed}: unexpected reference section kind\nconfig:\n{text}\nsections: {sections:?}"
        );
        let daemon = sections.iter().find(|section| section.kind == "daemon");
        assert_seed_eq!(
            config.daemon.state_dir(),
            daemon.and_then(|section| option(section, "state_dir")),
            seed,
            text,
            "daemon state_dir"
        );

        let modems: Vec<&UciSection> = sections
            .iter()
            .filter(|section| section.kind == "modem")
            .collect();
        assert_seed_eq!(config.modems.len(), modems.len(), seed, text, "modem count");
        for (index, (actual, reference)) in config.modems.iter().zip(modems).enumerate() {
            let anonymous_name = format!("modem{index}");
            let expected_name = reference.name.as_deref().unwrap_or(&anonymous_name);
            assert_seed_eq!(actual.name(), expected_name, seed, text, "modem name");
            assert_seed_eq!(
                actual.device(),
                option(reference, "device"),
                seed,
                text,
                "modem device"
            );
            assert_seed_eq!(
                actual.apn(),
                option(reference, "apn"),
                seed,
                text,
                "modem apn"
            );
            assert_seed_eq!(
                actual.netdev(),
                option(reference, "netdev"),
                seed,
                text,
                "modem netdev"
            );
            assert_seed_eq!(
                actual.reconcile(),
                option(reference, "reconcile").map(reference_bool),
                seed,
                text,
                "modem reconcile"
            );
            assert_seed_eq!(
                actual.override_pre_pdp(),
                list(reference, "override_pre_pdp").as_slice(),
                seed,
                text,
                "pre-PDP overrides"
            );
            assert_seed_eq!(
                actual.override_post_register(),
                list(reference, "override_post_register").as_slice(),
                seed,
                text,
                "post-register overrides"
            );
        }
        remove_config(&dir);
    }
}

#[test]
fn uci_edge_quoted_section_type_is_counted_outside_section() {
    let Some(cli) = locate_or_skip("uci_edge_quoted_section_type_is_counted_outside_section")
    else {
        return;
    };
    let _guard = GLOBAL_OBSERVER_LOCK.lock();
    static REC: Recorder = Recorder::new();
    install_recorder(&REC);
    let text = "config 'modem' 'x'\n\toption apn 'internet'\n";
    let (dir, file) = write_config("quoted-section-type", text);

    let reference = cli
        .export_sections(&dir, "cellctl")
        .expect("reference accepts quoted type");
    assert_eq!(reference.len(), 1);
    assert_eq!(reference[0].kind, "modem");
    assert_eq!(reference[0].name.as_deref(), Some("x"));
    let config = load_file(&file).expect("cellctl accepts unrecognized section shape");
    assert!(config.modems.is_empty());
    assert!(metric_seen(&REC, "cellctl.uci.option_outside_section"));
    remove_config(&dir);
}

#[test]
fn uci_edge_orphan_option_is_counted_while_reference_rejects() {
    let Some(cli) = locate_or_skip("uci_edge_orphan_option_is_counted_while_reference_rejects")
    else {
        return;
    };
    let _guard = GLOBAL_OBSERVER_LOCK.lock();
    static REC: Recorder = Recorder::new();
    install_recorder(&REC);
    let text = "option apn 'internet'\n";
    let (dir, file) = write_config("orphan-option", text);

    assert!(cli.export_sections(&dir, "cellctl").is_err());
    assert!(load_file(&file).is_ok());
    assert!(metric_seen(&REC, "cellctl.uci.option_outside_section"));
    remove_config(&dir);
}

#[test]
fn uci_edge_missing_option_value_is_parse_error() {
    let Some(cli) = locate_or_skip("uci_edge_missing_option_value_is_parse_error") else {
        return;
    };
    let text = "config modem 'm'\n\toption apn\n";
    let (dir, file) = write_config("missing-option-value", text);

    let reference = cli
        .export_sections(&dir, "cellctl")
        .expect("reference accepts missing option value");
    assert_eq!(reference.len(), 1);
    assert!(option(&reference[0], "apn").is_none());
    assert!(matches!(load_file(&file), Err(UciErr::Parse { .. })));
    remove_config(&dir);
}

#[test]
fn uci_edge_empty_quoted_value_is_parse_error() {
    let Some(cli) = locate_or_skip("uci_edge_empty_quoted_value_is_parse_error") else {
        return;
    };
    let text = "config modem 'm'\n\toption apn ''\n\toption device '/dev/x'\n";
    let (dir, file) = write_config("empty-quoted-value", text);

    // Real `uci` silently DROPS an empty-valued option (it never reaches
    // export); cellctl instead surfaces it as an explicit parse error.
    // Both are defined out-of-subset outcomes — neither is a silent
    // misparse of a field cellctl claims to own.
    let reference = cli
        .export_sections(&dir, "cellctl")
        .expect("reference accepts config with an empty value");
    assert_eq!(option(&reference[0], "apn"), None);
    assert_eq!(option(&reference[0], "device"), Some("/dev/x"));
    assert!(matches!(load_file(&file), Err(UciErr::Parse { .. })));
    remove_config(&dir);
}

#[test]
fn uci_edge_unknown_modem_option_is_counted() {
    let Some(cli) = locate_or_skip("uci_edge_unknown_modem_option_is_counted") else {
        return;
    };
    let _guard = GLOBAL_OBSERVER_LOCK.lock();
    static REC: Recorder = Recorder::new();
    install_recorder(&REC);
    let text = "config modem 'm'\n\toption future_key 'kept-by-uci'\n";
    let (dir, file) = write_config("unknown-modem-option", text);

    let reference = cli
        .export_sections(&dir, "cellctl")
        .expect("reference accepts unknown option");
    assert_eq!(option(&reference[0], "future_key"), Some("kept-by-uci"));
    assert!(load_file(&file).is_ok());
    assert!(metric_seen(&REC, "cellctl.uci.unknown_option"));
    remove_config(&dir);
}

#[test]
fn uci_edge_device_on_daemon_is_counted_as_legacy() {
    let _guard = GLOBAL_OBSERVER_LOCK.lock();
    static REC: Recorder = Recorder::new();
    install_recorder(&REC);
    let (dir, file) = write_config(
        "device-on-daemon",
        "config daemon 'main'\n\toption device '/dev/ttyUSB0'\n",
    );

    assert!(load_file(&file).is_ok());
    assert!(metric_seen(
        &REC,
        "cellctl.uci.legacy_modem_field_on_daemon"
    ));
    remove_config(&dir);
}

#[test]
fn uci_edge_multiple_daemons_are_last_wins() {
    let Some(cli) = locate_or_skip("uci_edge_multiple_daemons_are_last_wins") else {
        return;
    };
    let text = "config daemon 'first'\n\toption state_dir '/one'\n\nconfig daemon 'second'\n\toption state_dir '/two'\n";
    let (dir, file) = write_config("multiple-daemons", text);

    let reference = cli
        .export_sections(&dir, "cellctl")
        .expect("reference exports both daemons");
    let daemons: Vec<&UciSection> = reference
        .iter()
        .filter(|section| section.kind == "daemon")
        .collect();
    assert_eq!(daemons.len(), 2);
    assert_eq!(option(daemons[1], "state_dir"), Some("/two"));
    assert_eq!(
        load_file(&file)
            .expect("cellctl accepts multiple daemon sections")
            .daemon
            .state_dir(),
        Some("/two")
    );
    remove_config(&dir);
}

/// Promoted from the `#[ignore]` discovery arm once cellctl's parser was
/// fixed to match `uci`: double-quoted backslash escapes and multi-token
/// bare-value rejection are now strict in-subset parity, not divergences.
#[test]
fn uci_promoted_escape_and_multitoken_parity() {
    let Some(cli) = locate_or_skip("uci_promoted_escape_and_multitoken_parity") else {
        return;
    };

    // Double-quote escape: cellctl now unescapes `\"` -> `"` exactly like
    // the reference, which re-emits it as a single-quoted `'a"b'`.
    let (dir, file) = write_config(
        "promote-dq-escape",
        "config modem 'm'\n\toption apn \"a\\\"b\"\n",
    );
    let reference = cli
        .export_sections(&dir, "cellctl")
        .expect("reference exports escaped value");
    assert_eq!(option(&reference[0], "apn"), Some("a\"b"));
    let cfg = load_file(&file).expect("cellctl parses escaped value");
    assert_eq!(cfg.modems[0].apn(), Some("a\"b"));
    remove_config(&dir);

    // Multi-token bare value: the reference rejects the whole file ("too
    // many arguments"); cellctl now also errors instead of taking `foo`.
    let (dir, file) = write_config(
        "promote-multitoken",
        "config modem 'm'\n\toption apn foo bar\n",
    );
    assert!(
        cli.export_sections(&dir, "cellctl").is_err(),
        "reference must reject a multi-token bare value"
    );
    assert!(matches!(load_file(&file), Err(UciErr::Parse { .. })));
    remove_config(&dir);
}
