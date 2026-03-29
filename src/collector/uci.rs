//! Minimal UCI parser for `/etc/config/cellctl`. Subset of the OpenWrt
//! UCI grammar: `config <type> [name]` headers and `option <key>
//! '<value>'` rows; values use `'…'` or `"…"` with no nested quotes.
//! Unknown keys and orphaned options outside any recognised section are
//! counted via the `cellctl.uci.*` metrics so a typo doesn't silently
//! fall back to defaults.
//!
//! Schema is one `config daemon 'main'` block carrying globals
//! (`state_dir`, `ubus_socket`) plus zero-or-more `config modem '<name>'`
//! blocks carrying per-modem fields (`device`, `apn`, `netdev`,
//! `reconcile`, override lists). Per-modem fields require an explicit
//! `config modem` section: the legacy single-modem shape that put them
//! directly on the daemon section is no longer synthesised into a
//! `modem0` — such fields are dropped and counted via
//! `cellctl.uci.legacy_modem_field_on_daemon` so a stale config produces
//! one visible warning instead of a silently-wrong modem.

use alloc::borrow::Cow;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use rustix::io::Errno;
use thiserror::Error;

const MAX_CONFIG_BYTES: usize = 64 * 1024;

#[derive(Debug, Default)]
pub struct CellctlUci {
    pub daemon: DaemonGlobals,
    pub modems: Vec<ModemUci>,
}

#[derive(Debug, Default)]
pub struct DaemonGlobals {
    state_dir: Option<String>,
    // ubus_socket is read by init.d, not the daemon parser, so no
    // accessor here — same as today.
}

impl DaemonGlobals {
    pub fn state_dir(&self) -> Option<&str> {
        self.state_dir.as_deref()
    }
}

#[derive(Debug, Default)]
pub struct ModemUci {
    /// Section name, e.g. `modem0`. Used as the operator-visible name on
    /// ubus calls (`{"modem":"modem0"}`).
    name: String,
    /// Modem device locator. Accepts either a filesystem path
    /// (`/dev/ttyUSB12`, opened directly) or a USB port locator
    /// (`2-1.1`, resolved to its current AT tty via sysfs at startup).
    /// Detection is by leading `/`. The USB-port form survives kernel
    /// ttyUSB enumeration shuffles across reboots; the path form does
    /// not.
    device: Option<String>,
    /// Operator APN. Empty default in `SessionConfig` means
    /// `AT+CGDCONT=1,"IPV4V6",""` which most carriers refuse — operators
    /// must set this for PDP activation to succeed.
    apn: Option<String>,
    /// Linux netdev the modem's RNDIS interface lands on (e.g. `eth2`,
    /// `eth3`). Optional — when unset, the daemon resolves it from the
    /// USB port via `netdev_resolve::resolve_netdev`. Operator-set
    /// only when the auto-resolve picks the wrong endpoint (rare on
    /// FM350 since RNDIS is always interface 1.0).
    netdev: Option<String>,
    reconcile: Option<bool>,
    /// Operator-supplied AT bodies spliced into the bringup recipe at
    /// the pre-PDP hook. UCI's flat shape can't carry the full
    /// [`OverrideStep`](crate::engine::bringup::recipe::OverrideStep)
    /// struct (timeout / expect / on_error); the daemon CLI applies
    /// sensible defaults (`expect=OK`, `on_error=Abort`,
    /// `timeout_ms=30_000`) when it builds the steps.
    ///
    /// **Foot-gun**: a misconfigured override (e.g. `AT+CFUN=0` to
    /// disable the radio) can brick the modem with no recovery from
    /// cellctl's side — the only out is procd respawn followed by a
    /// SIM-toggle. AT lines from this list are operator-trusted by
    /// definition; there is no code-level guardrail.
    override_pre_pdp: Vec<String>,
    /// Operator-supplied AT bodies spliced into the bringup recipe at
    /// the post-registration hook. Same caveats as `override_pre_pdp`.
    override_post_register: Vec<String>,
}

impl ModemUci {
    /// Build an empty `ModemUci` carrying just the name. Used by the
    /// daemon when CLI overrides (`--device=`, `--apn=`, …) need a
    /// synthesised entry because `/etc/config/cellctl` has no
    /// `config modem` blocks.
    pub fn with_name(name: String) -> Self {
        Self {
            name,
            ..Self::default()
        }
    }
    pub fn set_device(&mut self, v: String) {
        self.device = Some(v);
    }
    pub fn set_apn(&mut self, v: String) {
        self.apn = Some(v);
    }
    pub fn set_netdev(&mut self, v: String) {
        self.netdev = Some(v);
    }
    pub fn set_reconcile(&mut self, v: bool) {
        self.reconcile = Some(v);
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn device(&self) -> Option<&str> {
        self.device.as_deref()
    }
    pub fn apn(&self) -> Option<&str> {
        self.apn.as_deref()
    }
    pub fn netdev(&self) -> Option<&str> {
        self.netdev.as_deref()
    }
    /// Tristate: `Some(true)` to opt in, `Some(false)` to opt out, `None`
    /// to leave the [`SessionConfig`](crate::collector::config::SessionConfig)
    /// default in place.
    pub fn reconcile(&self) -> Option<bool> {
        self.reconcile
    }
    /// Operator-supplied AT bodies for the pre-PDP override hook. Each
    /// entry is one bare AT line as written in the UCI `list` directive.
    pub fn override_pre_pdp(&self) -> &[String] {
        &self.override_pre_pdp
    }
    /// Operator-supplied AT bodies for the post-registration override
    /// hook. Each entry is one bare AT line as written in the UCI
    /// `list` directive.
    pub fn override_post_register(&self) -> &[String] {
        &self.override_post_register
    }
}

#[derive(Debug, Error)]
pub enum UciErr {
    #[error("config file not found")]
    NotFound,
    #[error("config exceeds {}-byte cap", MAX_CONFIG_BYTES)]
    TooLarge,
    #[error("io: {0}")]
    Io(Errno),
    #[error("config is not UTF-8")]
    NonUtf8,
    #[error("line {line}: {msg}")]
    Parse { line: usize, msg: String },
}

pub fn load(path: &str) -> Result<CellctlUci, UciErr> {
    let bytes = read_all(path)?;
    let text = core::str::from_utf8(&bytes).map_err(|_| UciErr::NonUtf8)?;
    parse(text)
}

fn read_all(path: &str) -> Result<Vec<u8>, UciErr> {
    match crate::platform::io::read_path_capped(path, MAX_CONFIG_BYTES) {
        Ok(Some(b)) => Ok(b),
        Ok(None) => Err(UciErr::NotFound),
        Err(Errno::FBIG) => Err(UciErr::TooLarge),
        Err(e) => Err(UciErr::Io(e)),
    }
}

#[derive(Debug)]
enum Section {
    None,
    Daemon,
    Modem,
}

fn parse(text: &str) -> Result<CellctlUci, UciErr> {
    let mut out = CellctlUci::default();
    let mut section = Section::None;
    let mut saw_daemon = false;

    for (i, raw_line) in text.lines().enumerate() {
        let line = trim_line(raw_line);
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = strip_keyword(line, "config") {
            let head = rest.trim();
            if head == "daemon" || head.starts_with("daemon ") || head.starts_with("daemon\t") {
                section = Section::Daemon;
                saw_daemon = true;
                continue;
            }
            if head == "modem" || head.starts_with("modem ") || head.starts_with("modem\t") {
                let name = section_name(head, "modem");
                let modem_name = name
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| format!("modem{}", out.modems.len()));
                out.modems.push(ModemUci {
                    name: modem_name,
                    ..ModemUci::default()
                });
                section = Section::Modem;
                continue;
            }
            section = Section::None;
            continue;
        }
        if let Some(rest) = strip_keyword(line, "option") {
            let (key, val) = parse_kv(rest.trim_start()).ok_or_else(|| UciErr::Parse {
                line: i + 1,
                msg: "bad option syntax".into(),
            })?;
            if val.is_empty() {
                return Err(UciErr::Parse {
                    line: i + 1,
                    msg: format!("empty value for `{key}`"),
                });
            }
            match section {
                Section::None => {
                    crate::metric_counter!("cellctl.uci.option_outside_section", 1i64);
                }
                Section::Daemon => {
                    apply_option(i, key, val.as_ref(), &mut out.daemon)?;
                }
                Section::Modem => {
                    let last = out.modems.last_mut().expect("Modem section pushed entry");
                    apply_modem_option(i, key, val.as_ref(), last)?;
                }
            }
            continue;
        }
        if let Some(rest) = strip_keyword(line, "list") {
            let (key, val) = parse_kv(rest.trim_start()).ok_or_else(|| UciErr::Parse {
                line: i + 1,
                msg: "bad list syntax".into(),
            })?;
            if val.is_empty() {
                return Err(UciErr::Parse {
                    line: i + 1,
                    msg: format!("empty value for `{key}`"),
                });
            }
            match section {
                Section::None => {
                    crate::metric_counter!("cellctl.uci.option_outside_section", 1i64);
                }
                Section::Daemon => {
                    crate::metric_counter!(
                        "cellctl.uci.legacy_modem_field_on_daemon", 1i64;
                        key = key
                    );
                }
                Section::Modem => {
                    let last = out.modems.last_mut().expect("Modem section pushed entry");
                    apply_modem_list(key, val.as_ref(), last);
                }
            }
            continue;
        }
    }
    if !saw_daemon {
        crate::metric_counter!("cellctl.uci.no_daemon_section", 1i64);
    }
    Ok(out)
}

fn apply_option(
    _line: usize,
    key: &str,
    val: &str,
    daemon: &mut DaemonGlobals,
) -> Result<(), UciErr> {
    match key {
        "state_dir" => daemon.state_dir = Some(val.to_string()),
        // Per-modem fields are not accepted on the daemon section.
        // Schema is one `config modem '<name>'` block per modem; the
        // legacy synthesis path is gone, so a stale config produces a
        // single visible warning instead of a silently-wrong modem0.
        "device" | "apn" | "netdev" | "reconcile" => {
            crate::metric_counter!(
                "cellctl.uci.legacy_modem_field_on_daemon", 1i64;
                key = key
            );
        }
        _ => {
            crate::metric_counter!("cellctl.uci.unknown_option", 1i64; key = key);
        }
    }
    Ok(())
}

fn apply_modem_option(line: usize, key: &str, val: &str, m: &mut ModemUci) -> Result<(), UciErr> {
    match key {
        "device" => m.device = Some(val.to_string()),
        "apn" => m.apn = Some(val.to_string()),
        "netdev" => m.netdev = Some(val.to_string()),
        "reconcile" => match parse_bool(val) {
            Some(b) => m.reconcile = Some(b),
            None => {
                return Err(UciErr::Parse {
                    line: line + 1,
                    msg: format!("`reconcile` must be 0/1/true/false (got {val:?})"),
                });
            }
        },
        _ => {
            crate::metric_counter!("cellctl.uci.unknown_option", 1i64; key = key);
        }
    }
    Ok(())
}

fn apply_modem_list(key: &str, val: &str, m: &mut ModemUci) {
    match key {
        "override_pre_pdp" => m.override_pre_pdp.push(val.to_string()),
        "override_post_register" => m.override_post_register.push(val.to_string()),
        _ => {
            crate::metric_counter!("cellctl.uci.unknown_option", 1i64; key = key);
        }
    }
}

/// Pull the section name out of a `config <kind> '<name>'` header tail
/// (i.e. what's left after `config <kind>`). Returns `None` if no name
/// was given.
fn section_name<'a>(head: &'a str, kind: &str) -> Option<&'a str> {
    let rest = head.strip_prefix(kind)?;
    let rest = rest.trim_start();
    if rest.is_empty() {
        return None;
    }
    let stripped = if let Some(body) = rest.strip_prefix('\'') {
        body.split('\'').next()
    } else if let Some(body) = rest.strip_prefix('"') {
        body.split('"').next()
    } else {
        rest.split_whitespace().next()
    };
    stripped.filter(|s| !s.is_empty())
}

/// Match `kw` as a whole token: `strip_prefix` alone would treat
/// `configdaemon` as `config daemon`, silently mis-parsing typos in
/// `/etc/config/cellctl` rather than surfacing them.
fn strip_keyword<'a>(line: &'a str, kw: &str) -> Option<&'a str> {
    let rest = line.strip_prefix(kw)?;
    if rest.is_empty() || rest.starts_with(|c: char| c.is_whitespace()) {
        Some(rest)
    } else {
        None
    }
}

/// `#` outside a quoted region starts a comment; inside, it's literal.
fn trim_line(line: &str) -> &str {
    let mut quote: Option<char> = None;
    for (i, c) in line.char_indices() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (None, '\'') | (None, '"') => quote = Some(c),
            (None, '#') => return line[..i].trim(),
            _ => {}
        }
    }
    line.trim()
}

fn parse_bool(s: &str) -> Option<bool> {
    match s {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn parse_kv(s: &str) -> Option<(&str, Cow<'_, str>)> {
    let mut key_end = s.len();
    for (i, c) in s.char_indices() {
        if c.is_whitespace() {
            key_end = i;
            break;
        }
    }
    if key_end == s.len() {
        return None;
    }
    let key = &s[..key_end];
    let after_key = s[key_end..].trim_start();
    let (val, rest) = parse_value(after_key)?;
    // A well-formed UCI value is exactly one token. Anything non-blank
    // after the value (a second bare word, junk after a closing quote)
    // is what `uci` rejects with "too many arguments" — surface it as a
    // parse error rather than silently taking the first token.
    if !rest.trim().is_empty() {
        return None;
    }
    Some((key, val))
}

/// Parse one UCI value token from the start of `s`, returning it plus the
/// unconsumed remainder. Single-quoted strings are literal; double-quoted
/// strings honour `\<char>` escapes (matching `uci`, where `"\""` is a
/// literal quote and `\` before any char yields that char); bare tokens run
/// to the next whitespace. `None` on an unterminated quote.
fn parse_value(s: &str) -> Option<(Cow<'_, str>, &str)> {
    if let Some(body) = s.strip_prefix('\'') {
        let end = body.find('\'')?;
        Some((Cow::Borrowed(&body[..end]), &body[end + 1..]))
    } else if let Some(body) = s.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = body.char_indices();
        while let Some((i, c)) = chars.next() {
            match c {
                '"' => return Some((Cow::Owned(out), &body[i + 1..])),
                '\\' => match chars.next() {
                    // `uci` drops the backslash and keeps the next char
                    // verbatim (so `\n` is a literal `n`, not a newline).
                    Some((_, next)) => out.push(next),
                    None => return None,
                },
                _ => out.push(c),
            }
        }
        None
    } else {
        let mut end = s.len();
        for (i, c) in s.char_indices() {
            if c.is_whitespace() {
                end = i;
                break;
            }
        }
        Some((Cow::Borrowed(&s[..end]), &s[end..]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn first(cfg: &CellctlUci) -> &ModemUci {
        cfg.modems.first().expect("expected at least one modem")
    }

    #[test]
    fn parses_daemon_globals() {
        let cfg = parse(
            r#"
config daemon 'main'
    option state_dir '/var/lib/cellctl'

config modem 'modem0'
    option device '/dev/ttyUSB4'
"#,
        )
        .unwrap();
        assert_eq!(cfg.daemon.state_dir(), Some("/var/lib/cellctl"));
        assert_eq!(first(&cfg).device(), Some("/dev/ttyUSB4"));
        assert_eq!(first(&cfg).name(), "modem0");
    }

    #[test]
    fn ignores_unknown_section_kinds() {
        let cfg = parse(
            r#"
config other 'foo'
    option device '/dev/wrong'

config modem 'modem0'
    option device '/dev/right'
"#,
        )
        .unwrap();
        assert_eq!(first(&cfg).device(), Some("/dev/right"));
    }

    #[test]
    fn comments_and_blank_lines() {
        let cfg = parse("# top\n\nconfig modem 'modem0'\n    option device '/dev/x' # trailing\n")
            .unwrap();
        assert_eq!(first(&cfg).device(), Some("/dev/x"));
    }

    #[test]
    fn hash_inside_quoted_value_preserved() {
        let cfg = parse("config modem 'modem0'\n    option device 'hello # world'\n").unwrap();
        assert_eq!(first(&cfg).device(), Some("hello # world"));
    }

    #[test]
    fn empty_quoted_value_rejected() {
        match parse("config modem 'modem0'\n    option device ''\n") {
            Err(UciErr::Parse { msg, .. }) => assert!(msg.contains("empty value"), "{msg}"),
            other => panic!("expected Parse, got {other:?}"),
        }
    }

    #[test]
    fn double_and_bare_token_values() {
        let cfg = parse("config modem 'm'\n    option device \"/dev/y\"\n").unwrap();
        assert_eq!(first(&cfg).device(), Some("/dev/y"));
        let cfg = parse("config modem 'm'\n    option device /dev/z\n").unwrap();
        assert_eq!(first(&cfg).device(), Some("/dev/z"));
    }

    #[test]
    fn double_quote_backslash_escapes_match_uci() {
        // `uci` unescapes `\<char>` inside double quotes: `\"` is a literal
        // quote, `\\` a literal backslash, `\n` a literal `n`. Single quotes
        // stay literal. Pinned against the reference by `tests/uci_parity.rs`.
        let cfg = parse("config modem 'm'\n    option apn \"a\\\"b\"\n").unwrap();
        assert_eq!(first(&cfg).apn(), Some("a\"b"));
        let cfg = parse("config modem 'm'\n    option apn \"x\\\\y\"\n").unwrap();
        assert_eq!(first(&cfg).apn(), Some("x\\y"));
        let cfg = parse("config modem 'm'\n    option apn \"x\\ny\"\n").unwrap();
        assert_eq!(first(&cfg).apn(), Some("xny"));
        // Single-quoted values are literal — no escape processing.
        let cfg = parse("config modem 'm'\n    option apn 'x\\y'\n").unwrap();
        assert_eq!(first(&cfg).apn(), Some("x\\y"));
    }

    #[test]
    fn multi_token_bare_value_is_rejected() {
        // `uci` rejects a value with a trailing second token ("too many
        // arguments") rather than silently taking the first; so do we.
        match parse("config modem 'm'\n    option apn foo bar\n") {
            Err(UciErr::Parse { .. }) => {}
            other => panic!("expected Parse, got {other:?}"),
        }
        // Junk after a closing quote is likewise rejected.
        match parse("config modem 'm'\n    option apn 'foo' bar\n") {
            Err(UciErr::Parse { .. }) => {}
            other => panic!("expected Parse, got {other:?}"),
        }
        // A trailing-whitespace-only remainder is fine.
        let cfg = parse("config modem 'm'\n    option apn foo   \n").unwrap();
        assert_eq!(first(&cfg).apn(), Some("foo"));
    }

    #[test]
    fn unknown_option_does_not_abort() {
        let cfg = parse(
            "config modem 'modem0'\n    option dddevice 'oops'\n    option device '/dev/ok'\n",
        )
        .unwrap();
        assert_eq!(first(&cfg).device(), Some("/dev/ok"));
    }

    #[test]
    fn option_outside_section_ignored() {
        let cfg = parse("option device '/orphan'\n").unwrap();
        assert!(cfg.modems.is_empty());
    }

    #[test]
    fn parses_device_as_usb_port() {
        let cfg = parse("config modem 'modem0'\n    option device '2-1.1'\n").unwrap();
        assert_eq!(first(&cfg).device(), Some("2-1.1"));
    }

    #[test]
    fn parses_apn_and_netdev() {
        let cfg = parse(
            r#"
config modem 'modem0'
    option device '2-1.1'
    option apn 'orange.fr'
    option netdev 'eth2'
"#,
        )
        .unwrap();
        assert_eq!(first(&cfg).apn(), Some("orange.fr"));
        assert_eq!(first(&cfg).netdev(), Some("eth2"));
    }

    #[test]
    fn parses_reconcile_tristate() {
        let off = parse("config modem 'm'\n    option device '/dev/x'\n    option reconcile '0'\n")
            .unwrap();
        assert_eq!(first(&off).reconcile(), Some(false));
        let on =
            parse("config modem 'm'\n    option device '/dev/x'\n    option reconcile 'true'\n")
                .unwrap();
        assert_eq!(first(&on).reconcile(), Some(true));
        let absent = parse("config modem 'm'\n    option device '/dev/x'\n").unwrap();
        assert_eq!(first(&absent).reconcile(), None);
    }

    #[test]
    fn rejects_bogus_reconcile_value() {
        match parse("config modem 'm'\n    option reconcile 'maybe'\n") {
            Err(UciErr::Parse { msg, .. }) => assert!(msg.contains("reconcile"), "{msg}"),
            other => panic!("expected Parse, got {other:?}"),
        }
    }

    #[test]
    fn parses_modem_overrides_lists() {
        let cfg = parse(
            r#"
config modem 'modem0'
    option device '2-1.1'
    list override_pre_pdp 'AT+CMEE=2'
    list override_pre_pdp 'AT+CGSN'
    list override_post_register 'AT+CSQ'
"#,
        )
        .unwrap();
        assert_eq!(cfg.modems.len(), 1);
        assert_eq!(
            cfg.modems[0].override_pre_pdp(),
            &["AT+CMEE=2".to_string(), "AT+CGSN".to_string()]
        );
        assert_eq!(
            cfg.modems[0].override_post_register(),
            &["AT+CSQ".to_string()]
        );
    }

    #[test]
    fn list_outside_section_ignored() {
        let cfg = parse("list override_pre_pdp 'AT+CMEE=2'\n").unwrap();
        assert!(cfg.modems.is_empty());
    }

    #[test]
    fn list_empty_value_rejected() {
        match parse("config modem 'm'\n    list override_pre_pdp ''\n") {
            Err(UciErr::Parse { msg, .. }) => assert!(msg.contains("empty value"), "{msg}"),
            other => panic!("expected Parse, got {other:?}"),
        }
    }

    #[test]
    fn keyword_must_be_followed_by_whitespace() {
        let cfg = parse("configdaemon\n    optiontty '/dev/wrong'\n").unwrap();
        assert!(cfg.modems.is_empty());
        assert!(cfg.daemon.state_dir().is_none());
    }

    #[test]
    fn parses_two_modem_sections() {
        let cfg = parse(
            r#"
config daemon 'main'
    option state_dir '/var/lib/cellctl'

config modem 'modem0'
    option device '2-1.1'
    option apn 'internet'
    option netdev 'eth2'
    option reconcile '1'

config modem 'modem1'
    option device '2-1.2'
    option apn 'play'
    option netdev 'eth3'
    option reconcile '0'
"#,
        )
        .unwrap();
        assert_eq!(cfg.daemon.state_dir(), Some("/var/lib/cellctl"));
        assert_eq!(cfg.modems.len(), 2);
        assert_eq!(cfg.modems[0].name(), "modem0");
        assert_eq!(cfg.modems[0].device(), Some("2-1.1"));
        assert_eq!(cfg.modems[0].apn(), Some("internet"));
        assert_eq!(cfg.modems[0].netdev(), Some("eth2"));
        assert_eq!(cfg.modems[0].reconcile(), Some(true));
        assert_eq!(cfg.modems[1].name(), "modem1");
        assert_eq!(cfg.modems[1].device(), Some("2-1.2"));
        assert_eq!(cfg.modems[1].apn(), Some("play"));
        assert_eq!(cfg.modems[1].netdev(), Some("eth3"));
        assert_eq!(cfg.modems[1].reconcile(), Some(false));
    }

    #[test]
    fn modem_section_without_name_falls_back_to_index() {
        let cfg = parse(
            r#"
config modem
    option device '2-1.1'
config modem
    option device '2-1.2'
"#,
        )
        .unwrap();
        assert_eq!(cfg.modems.len(), 2);
        assert_eq!(cfg.modems[0].name(), "modem0");
        assert_eq!(cfg.modems[1].name(), "modem1");
    }

    #[test]
    fn legacy_modem_fields_on_daemon_are_dropped() {
        // Stale single-modem schema (per-modem fields directly on the
        // daemon section) is no longer accepted: the synthesis path
        // is gone, so these fields drop and the parser only counts
        // the explicit `config modem` blocks.
        let cfg = parse(
            r#"
config daemon 'main'
    option device '2-1.1'
    option apn 'orange'
"#,
        )
        .unwrap();
        assert!(cfg.modems.is_empty());
        assert!(cfg.daemon.state_dir().is_none());
    }
}
