//! Daemon config — minimal hand-rolled TOML reader.
//!
//! Supports just the schema documented in `etc/cellctl/config.toml.example`:
//! top-level `[section]` tables, repeating `[[modem]]` array-of-tables, and
//! `key = value` pairs where value is a string (`"…"`), integer, or bool.
//! Keeps us in `no_std + alloc` without a heavy dep — and the surface is
//! small enough that fail-closed parsing is straightforward.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use thiserror::Error;

use crate::at::commands::cgdcont::PdpType;
pub use crate::engine::bringup::recipe::{OnError, OverrideStep};

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("config parse error at line {line}: {kind}")]
    Parse { line: usize, kind: ParseKind },
    #[error("missing required field: {0}")]
    MissingField(&'static str),
    #[error("at least one [[modem]] entry is required")]
    NoModems,
    #[error("[[modem]] entry must specify exactly one of `usb_port` or `dev_path`")]
    LocatorRequired,
    #[error("invalid value for {field}: {detail}")]
    InvalidValue {
        field: &'static str,
        detail: &'static str,
    },
}

#[derive(Debug, Eq, PartialEq)]
pub enum ParseKind {
    UnexpectedChar,
    UnterminatedString,
    UnterminatedHeader,
    UnknownSection,
    UnknownKey,
    DuplicateKey,
    BadNumber,
    BadBool,
    NoEqualsSign,
    EmptyKey,
}

impl core::fmt::Display for ParseKind {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let s = match self {
            ParseKind::UnexpectedChar => "unexpected character",
            ParseKind::UnterminatedString => "unterminated string literal",
            ParseKind::UnterminatedHeader => "unterminated section header",
            ParseKind::UnknownSection => "unknown section",
            ParseKind::UnknownKey => "unknown key",
            ParseKind::DuplicateKey => "duplicate key",
            ParseKind::BadNumber => "invalid integer",
            ParseKind::BadBool => "invalid boolean",
            ParseKind::NoEqualsSign => "missing '=' in key/value",
            ParseKind::EmptyKey => "empty key",
        };
        f.write_str(s)
    }
}

/// Fully-resolved config — every section is populated.
///
/// This is the type both the daemon and the CLI hand to consumers.
/// Producing one means the loader has already merged any layered
/// inputs and filled in defaults for sections that no layer set.
/// To represent a single config-file's contents (where a missing
/// section must stay `None` so it doesn't clobber a prior layer's
/// values during merge), see [`LayerConfig`].
#[derive(Debug, Eq, PartialEq)]
pub struct DaemonConfig {
    pub daemon: DaemonSection,
    pub sink: SinkConfig,
    pub collector: CollectorSection,
    pub modems: Vec<ModemConfig>,
}

/// One config-file layer's contents. Sections that the file did not
/// declare stay `None`, which is what makes layered merging correct:
/// a user file with only `[[modem]]` no longer clobbers the system
/// file's `[daemon]`/`[sink]`/`[collector]` values during merge. The
/// loader resolves a `LayerConfig` to a [`DaemonConfig`] only at the
/// end, after all layers have been folded in.
#[derive(Debug, Eq, PartialEq, Default)]
pub struct LayerConfig {
    pub daemon: Option<DaemonSection>,
    pub sink: Option<SinkConfig>,
    pub collector: Option<CollectorSection>,
    pub modems: Vec<ModemConfig>,
}

impl LayerConfig {
    /// Resolve to a fully-populated [`DaemonConfig`], filling in
    /// defaults for any section no layer set.
    pub fn resolve(self) -> DaemonConfig {
        DaemonConfig {
            daemon: self.daemon.unwrap_or_default(),
            sink: self.sink.unwrap_or_default(),
            collector: self.collector.unwrap_or_default(),
            modems: self.modems,
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub struct DaemonSection {
    pub log_level: String,
    pub state_dir: String,
}

impl Default for DaemonSection {
    fn default() -> Self {
        Self {
            log_level: "info".to_string(),
            state_dir: "/var/lib/cellctl".to_string(),
        }
    }
}

#[derive(Debug, Eq, PartialEq, Default)]
pub struct SinkConfig {
    pub datadog: DatadogSink,
}

#[derive(Debug, Eq, PartialEq)]
pub struct DatadogSink {
    pub api_key_file: String,
    pub site: String,
}

impl Default for DatadogSink {
    fn default() -> Self {
        Self {
            api_key_file: "/etc/datadog-api-key".to_string(),
            site: "datadoghq.com".to_string(),
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub struct CollectorSection {
    pub interval_secs: u32,
    pub extras: bool,
    /// Empty string means "fall back to uname -n at runtime".
    pub host_tag: String,
}

impl Default for CollectorSection {
    fn default() -> Self {
        Self {
            interval_secs: 30,
            extras: false,
            host_tag: String::new(),
        }
    }
}

#[derive(Debug, Eq, PartialEq, Clone)]
pub struct ModemConfig {
    pub name: String,
    pub locator: ModemLocator,
    /// Optional baud override. `None` means "use the catalog default
    /// for the resolved modem, or [`UNKNOWN_MODEM_BAUD`] as a final
    /// fallback". Use [`ModemConfig::resolved_baud`] to apply the full
    /// precedence chain rather than reading this field directly.
    pub baud: Option<u32>,
    /// Per-modem data-session settings consumed by `cellctl bringup`
    /// and the daemon reconciler. `Default::default()` means "operator
    /// did not pin one" — bringup applies its own defaults.
    pub session: SessionConfig,
}

/// Fallback baud rate when neither the operator nor the catalog has
/// an opinion. Matches Fibocom/Quectel-class modems' factory default.
pub const UNKNOWN_MODEM_BAUD: u32 = 115_200;

/// Per-modem data session settings — what `cellctl bringup` and the daemon
/// reconciler use to drive the modem from "freshly enumerated" to "PDN
/// connection up with IP". Naming follows the carrier-speak umbrella term
/// (PDN connection in 4G / EPS per 3GPP TS 24.301; PDU session in 5G per
/// TS 23.501). See `engine::bringup::state::SessionState` for the long form.
#[derive(Debug, Eq, PartialEq, Clone)]
pub struct SessionConfig {
    /// Carrier APN. Empty means "use the default APN advertised by the
    /// network" — works on most pay-as-you-go SIMs but typically not on
    /// MVNOs, so the bringup recipe warns when this is left blank.
    pub apn: String,
    /// PDP type. Defaults to IPV4V6.
    pub pdp_type: PdpType,
    /// PDP context ID. Defaults to 1 (the standard primary bearer);
    /// override only for multi-bearer setups.
    pub cid: u8,
    /// Cap on `+CEREG?` polling between `+CFUN=1` and `+CGACT=1,1`.
    pub registration_timeout_secs: u32,
    /// When `+CPIN?` returns `EMPTY_EUICC`, fall back to slot 0 (SUB1)
    /// via `+GTDUALSIM=0` and recheck. Turn off if you intentionally use
    /// the eUICC and want `EMPTY_EUICC` to surface as a hard failure.
    pub force_sub1_on_empty_euicc: bool,
    /// When true, the daemon re-runs the bringup recipe whenever it
    /// observes the bearer drop (CEREG → not registered, or CGACT → 0).
    pub reconcile: bool,
    /// Operator-supplied AT lines spliced into the FM350 default
    /// recipe at the documented hook points (see
    /// [`crate::engine::bringup::recipe::fm350_default`]).
    /// `Default::default()` is empty so existing configs remain
    /// bit-identical.
    pub overrides: SessionOverrides,
}

/// Operator-supplied AT lines spliced into the bringup recipe. Empty
/// vecs are the default; populated entries fire once per bringup
/// attempt (not once per reconcile tick — the dispatcher pushes them
/// at recipe-build time).
#[derive(Debug, Eq, PartialEq, Clone, Default)]
pub struct SessionOverrides {
    /// Run after `+CGDCONT` (PDP context configured) but before
    /// `+EIAAPN` / radio cycle. Use for vendor-specific tuning that
    /// must precede the attach attempt.
    pub pre_pdp: Vec<OverrideStep>,
    /// Run after `+CEREG?` reports registered but before `+CGACT=1,N`.
    /// Use for activations the carrier requires after attach (e.g.
    /// `AT+CMEE=2` for verbose CME error reporting on retries).
    pub post_register: Vec<OverrideStep>,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            apn: String::new(),
            pdp_type: PdpType::Ipv4V6,
            cid: 1,
            registration_timeout_secs: 45,
            force_sub1_on_empty_euicc: true,
            reconcile: true,
            overrides: SessionOverrides::default(),
        }
    }
}

impl ModemConfig {
    /// Resolve the baud rate to use for this modem. Precedence
    /// (highest first):
    /// 1. CLI `--baud` override.
    /// 2. The `baud` key in this config entry.
    /// 3. The catalog's `default_baud` for the matched modem (if known).
    /// 4. [`UNKNOWN_MODEM_BAUD`].
    ///
    /// Centralised here so call sites in `cellctl at` can't drift
    /// from the daemon's interpretation later.
    pub fn resolved_baud(
        &self,
        cli_override: Option<u32>,
        catalog: Option<&crate::modems::Modem>,
    ) -> u32 {
        cli_override
            .or(self.baud)
            .or(catalog.map(|m| m.default_baud))
            .unwrap_or(UNKNOWN_MODEM_BAUD)
    }
}

/// How a `[[modem]]` entry identifies its physical device.
///
/// The Linux kernel exposes two stable handles for a USB modem and we accept
/// either; exactly one must be set per `[[modem]]`.
///
/// 1. **`usb_port`** — the kernel USB topology port path,
///    `<bus>-<port>[.port]*` (e.g. `"2-1.2"` = bus 2, root-hub port 1,
///    downstream-hub port 2). This is the convention used throughout
///    `/sys/bus/usb/devices/<port>/` and is the preferred form because it
///    tracks physical topology — the same physical socket keeps the same
///    string across reboots and re-enumeration, regardless of the
///    dynamically assigned `usbN` device number.
/// 2. **`dev_path`** — an absolute character-device path
///    (e.g. `"/dev/ttyUSB2"`). Useful when a udev rule already pins a stable
///    name, or when the operator knows the device file but not the port
///    topology. Resolution walks `/sys/class/tty/<basename>/device/` back to
///    the parent USB device in the platform layer.
#[derive(Debug, Eq, PartialEq, Clone)]
pub enum ModemLocator {
    UsbPortPath(crate::topology::UsbPortPath),
    DevPath(crate::topology::TtyDevPath),
}

#[derive(Debug, Eq, PartialEq)]
enum Value {
    Str(String),
    Int(i64),
    Bool(bool),
}

#[derive(Default)]
struct Builder {
    daemon: DaemonSection,
    sink: DatadogSink,
    collector: CollectorSection,
    modems: Vec<ModemPartial>,
    daemon_seen: SeenDaemon,
    sink_seen: SeenSink,
    collector_seen: SeenCollector,
}

#[derive(Default)]
struct ModemPartial {
    name: String,
    usb_port: Option<String>,
    dev_path: Option<String>,
    baud: Option<u32>,
    session: SessionConfig,
    session_seen: SeenSession,
}

#[derive(Default)]
struct SeenSession {
    apn: bool,
    pdp_type: bool,
    cid: bool,
    registration_timeout_secs: bool,
    force_sub1_on_empty_euicc: bool,
    reconcile: bool,
}

#[derive(Default)]
struct SeenDaemon {
    log_level: bool,
    state_dir: bool,
}

#[derive(Default)]
struct SeenSink {
    api_key_file: bool,
    site: bool,
}

#[derive(Default)]
struct SeenCollector {
    interval_secs: bool,
    extras: bool,
    host_tag: bool,
}

#[derive(Copy, Clone, Eq, PartialEq)]
enum Section {
    None,
    Daemon,
    SinkDatadog,
    Collector,
    Modem(usize),
    /// `[modem.session]` — applies to the most recent `[[modem]]` entry,
    /// matching how `[[modem]]` array-of-tables are scoped in TOML.
    ModemSession(usize),
}

/// Strict parser used by `load_daemon`: requires at least one
/// `[[modem]]` entry and surfaces [`ConfigError::NoModems`] otherwise.
/// Resolves to a fully-populated [`DaemonConfig`].
pub fn parse(input: &str) -> Result<DaemonConfig, ConfigError> {
    let layer = parse_relaxed(input)?;
    if layer.modems.is_empty() {
        return Err(ConfigError::NoModems);
    }
    Ok(layer.resolve())
}

/// Relaxed parser used by the CLI loader: a config file with no
/// `[[modem]]` entries is fine — the operator may have only configured
/// `[daemon]` / `[sink]` fields, or be relying on per-invocation
/// `--tty` flags. Modems can also come from a *different* layer of
/// the load (system file vs user file).
///
/// Returns a [`LayerConfig`] whose sections are `Some(...)` only when
/// the input file actually declared them, so merging across layers
/// can preserve "section absent" vs "section explicitly defaulted".
pub fn parse_relaxed(input: &str) -> Result<LayerConfig, ConfigError> {
    let mut b = Builder::default();
    let mut section = Section::None;
    let mut line_no = 0usize;

    for raw in input.split('\n') {
        line_no += 1;
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }

        if let Some(rest) = line.strip_prefix("[[") {
            let inner = rest.strip_suffix("]]").ok_or(ConfigError::Parse {
                line: line_no,
                kind: ParseKind::UnterminatedHeader,
            })?;
            let inner = inner.trim();
            if inner == "modem" {
                b.modems.push(ModemPartial::default());
                section = Section::Modem(b.modems.len() - 1);
            } else {
                return Err(ConfigError::Parse {
                    line: line_no,
                    kind: ParseKind::UnknownSection,
                });
            }
            continue;
        }

        if let Some(rest) = line.strip_prefix('[') {
            let inner = rest.strip_suffix(']').ok_or(ConfigError::Parse {
                line: line_no,
                kind: ParseKind::UnterminatedHeader,
            })?;
            section = match inner.trim() {
                "daemon" => Section::Daemon,
                "sink.datadog" => Section::SinkDatadog,
                "collector" => Section::Collector,
                "modem.session" => {
                    // Scope to the most recent [[modem]] entry. Without one,
                    // there's nothing to attach to — surface as an unknown
                    // section so the user gets a line number rather than
                    // silently dropping the keys.
                    if b.modems.is_empty() {
                        return Err(ConfigError::Parse {
                            line: line_no,
                            kind: ParseKind::UnknownSection,
                        });
                    }
                    Section::ModemSession(b.modems.len() - 1)
                }
                _ => {
                    return Err(ConfigError::Parse {
                        line: line_no,
                        kind: ParseKind::UnknownSection,
                    })
                }
            };
            continue;
        }

        let (key, val) = split_kv(line, line_no)?;
        apply_kv(&mut b, section, key, val, line_no)?;
    }

    let mut modems = Vec::with_capacity(b.modems.len());
    for m in b.modems {
        modems.push(m.finish()?);
    }

    // A section is `Some(...)` only when the file declared at least
    // one key in it. The per-key `seen` flags already track this for
    // dup detection — we OR them together for the section flag.
    let any_daemon = b.daemon_seen.log_level || b.daemon_seen.state_dir;
    let any_sink = b.sink_seen.api_key_file || b.sink_seen.site;
    let any_collector =
        b.collector_seen.interval_secs || b.collector_seen.extras || b.collector_seen.host_tag;

    Ok(LayerConfig {
        daemon: any_daemon.then_some(b.daemon),
        sink: any_sink.then_some(SinkConfig { datadog: b.sink }),
        collector: any_collector.then_some(b.collector),
        modems,
    })
}

impl ModemPartial {
    fn finish(self) -> Result<ModemConfig, ConfigError> {
        if self.name.is_empty() {
            return Err(ConfigError::MissingField("modem.name"));
        }
        let locator = match (self.usb_port, self.dev_path) {
            (Some(p), None) => ModemLocator::UsbPortPath(crate::topology::UsbPortPath::new(p)),
            (None, Some(d)) => ModemLocator::DevPath(crate::topology::TtyDevPath::new(d)),
            // Either both keys set or neither: treat as ambiguous/missing.
            _ => return Err(ConfigError::LocatorRequired),
        };
        Ok(ModemConfig {
            name: self.name,
            locator,
            baud: self.baud,
            session: self.session,
        })
    }
}

fn strip_comment(s: &str) -> &str {
    // Quote-and-escape-aware: `#` inside `"..."` is data, not a
    // comment, and a `\` inside quotes escapes the next byte so `\"`
    // doesn't end the string.
    let bytes = s.as_bytes();
    let mut in_quote = false;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if in_quote && i + 1 < bytes.len() => {
                // Skip the escaped byte without changing quote state.
                i += 2;
                continue;
            }
            b'"' => in_quote = !in_quote,
            b'#' if !in_quote => return &s[..i],
            _ => {}
        }
        i += 1;
    }
    s
}

fn split_kv(line: &str, line_no: usize) -> Result<(&str, Value), ConfigError> {
    let eq = line.find('=').ok_or(ConfigError::Parse {
        line: line_no,
        kind: ParseKind::NoEqualsSign,
    })?;
    let key = line[..eq].trim();
    if key.is_empty() {
        return Err(ConfigError::Parse {
            line: line_no,
            kind: ParseKind::EmptyKey,
        });
    }
    let raw = line[eq + 1..].trim();
    let val = parse_value(raw, line_no)?;
    Ok((key, val))
}

fn parse_value(raw: &str, line_no: usize) -> Result<Value, ConfigError> {
    if let Some(stripped) = raw.strip_prefix('"') {
        // Walk char-by-char so the four escape sequences `toml_string`
        // emits (`\"`, `\\`, `\n`, `\r`) round-trip correctly.
        let mut out = String::with_capacity(stripped.len());
        let mut chars = stripped.chars();
        let unterminated = || ConfigError::Parse {
            line: line_no,
            kind: ParseKind::UnterminatedString,
        };
        loop {
            match chars.next().ok_or_else(unterminated)? {
                '"' => {
                    // Anything after the closing quote on the same
                    // line is malformed.
                    if chars.next().is_some() {
                        return Err(unterminated());
                    }
                    return Ok(Value::Str(out));
                }
                '\\' => match chars.next().ok_or_else(unterminated)? {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    _ => {
                        return Err(ConfigError::Parse {
                            line: line_no,
                            kind: ParseKind::UnexpectedChar,
                        });
                    }
                },
                c => out.push(c),
            }
        }
    }
    if raw == "true" {
        return Ok(Value::Bool(true));
    }
    if raw == "false" {
        return Ok(Value::Bool(false));
    }
    if raw
        .bytes()
        .all(|b| b.is_ascii_digit() || b == b'-' || b == b'+')
        && !raw.is_empty()
    {
        return raw
            .parse::<i64>()
            .map(Value::Int)
            .map_err(|_| ConfigError::Parse {
                line: line_no,
                kind: ParseKind::BadNumber,
            });
    }
    Err(ConfigError::Parse {
        line: line_no,
        kind: ParseKind::UnexpectedChar,
    })
}

fn apply_kv(
    b: &mut Builder,
    section: Section,
    key: &str,
    val: Value,
    line_no: usize,
) -> Result<(), ConfigError> {
    let unknown = || ConfigError::Parse {
        line: line_no,
        kind: ParseKind::UnknownKey,
    };
    let dup = || ConfigError::Parse {
        line: line_no,
        kind: ParseKind::DuplicateKey,
    };

    match section {
        Section::None => Err(unknown()),
        Section::Daemon => match key {
            "log_level" => {
                if b.daemon_seen.log_level {
                    return Err(dup());
                }
                b.daemon.log_level = expect_str(val, "daemon.log_level")?;
                b.daemon_seen.log_level = true;
                Ok(())
            }
            "state_dir" => {
                if b.daemon_seen.state_dir {
                    return Err(dup());
                }
                b.daemon.state_dir = expect_str(val, "daemon.state_dir")?;
                b.daemon_seen.state_dir = true;
                Ok(())
            }
            _ => Err(unknown()),
        },
        Section::SinkDatadog => match key {
            "api_key_file" => {
                if b.sink_seen.api_key_file {
                    return Err(dup());
                }
                b.sink.api_key_file = expect_str(val, "sink.datadog.api_key_file")?;
                b.sink_seen.api_key_file = true;
                Ok(())
            }
            "site" => {
                if b.sink_seen.site {
                    return Err(dup());
                }
                b.sink.site = expect_str(val, "sink.datadog.site")?;
                b.sink_seen.site = true;
                Ok(())
            }
            _ => Err(unknown()),
        },
        Section::Collector => match key {
            "interval_secs" => {
                if b.collector_seen.interval_secs {
                    return Err(dup());
                }
                let n = expect_int(val, "collector.interval_secs")?;
                if !(1..=86_400).contains(&n) {
                    return Err(ConfigError::InvalidValue {
                        field: "collector.interval_secs",
                        detail: "must be between 1 and 86400",
                    });
                }
                b.collector.interval_secs = n as u32;
                b.collector_seen.interval_secs = true;
                Ok(())
            }
            "extras" => {
                if b.collector_seen.extras {
                    return Err(dup());
                }
                b.collector.extras = expect_bool(val, "collector.extras")?;
                b.collector_seen.extras = true;
                Ok(())
            }
            "host_tag" => {
                if b.collector_seen.host_tag {
                    return Err(dup());
                }
                b.collector.host_tag = expect_str(val, "collector.host_tag")?;
                b.collector_seen.host_tag = true;
                Ok(())
            }
            _ => Err(unknown()),
        },
        Section::Modem(idx) => {
            let m = &mut b.modems[idx];
            match key {
                "name" => {
                    if !m.name.is_empty() {
                        return Err(dup());
                    }
                    m.name = expect_str(val, "modem.name")?;
                    Ok(())
                }
                "usb_port" => {
                    if m.usb_port.is_some() {
                        return Err(dup());
                    }
                    m.usb_port = Some(expect_str(val, "modem.usb_port")?);
                    Ok(())
                }
                "dev_path" => {
                    if m.dev_path.is_some() {
                        return Err(dup());
                    }
                    m.dev_path = Some(expect_str(val, "modem.dev_path")?);
                    Ok(())
                }
                "baud" => {
                    if m.baud.is_some() {
                        return Err(dup());
                    }
                    let n = expect_int(val, "modem.baud")?;
                    if !(1..=4_000_000).contains(&n) {
                        return Err(ConfigError::InvalidValue {
                            field: "modem.baud",
                            detail: "must be a positive baud rate",
                        });
                    }
                    m.baud = Some(n as u32);
                    Ok(())
                }
                _ => Err(unknown()),
            }
        }
        Section::ModemSession(idx) => {
            let m = &mut b.modems[idx];
            match key {
                "apn" => {
                    if m.session_seen.apn {
                        return Err(dup());
                    }
                    m.session.apn = expect_str(val, "modem.session.apn")?;
                    m.session_seen.apn = true;
                    Ok(())
                }
                "pdp_type" => {
                    if m.session_seen.pdp_type {
                        return Err(dup());
                    }
                    let s = expect_str(val, "modem.session.pdp_type")?;
                    let parsed = PdpType::parse(&s).ok_or(ConfigError::InvalidValue {
                        field: "modem.session.pdp_type",
                        detail: "must be IP, IPV6, IPV4V6, or Non-IP",
                    })?;
                    m.session.pdp_type = parsed;
                    m.session_seen.pdp_type = true;
                    Ok(())
                }
                "cid" => {
                    if m.session_seen.cid {
                        return Err(dup());
                    }
                    let n = expect_int(val, "modem.session.cid")?;
                    if !(1..=15).contains(&n) {
                        return Err(ConfigError::InvalidValue {
                            field: "modem.session.cid",
                            detail: "must be between 1 and 15",
                        });
                    }
                    m.session.cid = n as u8;
                    m.session_seen.cid = true;
                    Ok(())
                }
                "registration_timeout_secs" => {
                    if m.session_seen.registration_timeout_secs {
                        return Err(dup());
                    }
                    let n = expect_int(val, "modem.session.registration_timeout_secs")?;
                    if !(1..=600).contains(&n) {
                        return Err(ConfigError::InvalidValue {
                            field: "modem.session.registration_timeout_secs",
                            detail: "must be between 1 and 600",
                        });
                    }
                    m.session.registration_timeout_secs = n as u32;
                    m.session_seen.registration_timeout_secs = true;
                    Ok(())
                }
                "force_sub1_on_empty_euicc" => {
                    if m.session_seen.force_sub1_on_empty_euicc {
                        return Err(dup());
                    }
                    m.session.force_sub1_on_empty_euicc =
                        expect_bool(val, "modem.session.force_sub1_on_empty_euicc")?;
                    m.session_seen.force_sub1_on_empty_euicc = true;
                    Ok(())
                }
                "reconcile" => {
                    if m.session_seen.reconcile {
                        return Err(dup());
                    }
                    m.session.reconcile = expect_bool(val, "modem.session.reconcile")?;
                    m.session_seen.reconcile = true;
                    Ok(())
                }
                _ => Err(unknown()),
            }
        }
    }
}

fn expect_str(v: Value, field: &'static str) -> Result<String, ConfigError> {
    match v {
        Value::Str(s) => Ok(s),
        _ => Err(ConfigError::InvalidValue {
            field,
            detail: "expected string",
        }),
    }
}

fn expect_int(v: Value, field: &'static str) -> Result<i64, ConfigError> {
    match v {
        Value::Int(n) => Ok(n),
        _ => Err(ConfigError::InvalidValue {
            field,
            detail: "expected integer",
        }),
    }
}

fn expect_bool(v: Value, field: &'static str) -> Result<bool, ConfigError> {
    match v {
        Value::Bool(b) => Ok(b),
        _ => Err(ConfigError::InvalidValue {
            field,
            detail: "expected boolean",
        }),
    }
}

// =============================================================================
// CLI / daemon config loading
// =============================================================================

/// Errors from the layered CLI loader.
#[derive(Debug)]
pub enum LoadError {
    /// Could not open / read a config file (path, errno).
    Io { path: String, errno: i32 },
    /// A file parsed but raised a `ConfigError`.
    Parse { path: String, err: ConfigError },
    /// Two `[[modem]]` entries had the same name within a single
    /// merged layer. The per-file dup case is caught earlier by the
    /// parser; this variant fires when `merge` sees the same name
    /// twice in one `LayerConfig`'s modem list (defensive — the
    /// parser already prevents the in-file case, but a programmatic
    /// `LayerConfig` builder could still hit it).
    DuplicateInLayer { layer: &'static str, name: String },
}

impl core::fmt::Display for LoadError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            LoadError::Io { path, errno } => write!(f, "read {path}: errno {errno}"),
            LoadError::Parse { path, err } => write!(f, "parse {path}: {err}"),
            LoadError::DuplicateInLayer { layer, name } => {
                write!(f, "duplicate modem `{name}` in {layer} config")
            }
        }
    }
}

/// Standard CLI search path:
///
/// 1. `$CELLCTL_CONFIG` — if set, that path is the *only* file read.
///    `/dev/null` (or any missing/empty file) is the supported escape
///    hatch for "ignore my saved config".
/// 2. `/etc/cellctl/config.toml` — system, daemon's traditional home.
///    User-file entries override system entries of the same name.
/// 3. `$XDG_CONFIG_HOME/cellctl/config.toml`, defaulting to
///    `~/.config/cellctl/config.toml` — per-user, where
///    `cellctl modems add/remove` writes.
///
/// Returns the merged config. Missing files are treated as empty
/// (returning all defaults). Unreadable files surface as
/// [`LoadError::Io`].
pub fn load_cli() -> Result<DaemonConfig, LoadError> {
    let mut merged = LayerConfig::default();
    if let Some(path) = read_env("CELLCTL_CONFIG").filter(|p| !p.is_empty()) {
        // Empty `CELLCTL_CONFIG=""` is treated as unset — fall through
        // to the normal /etc + user search path. Otherwise a stray
        // empty env var (shell glob, dotenv typo) would silently
        // disable config loading.
        if let Some(layer) = load_one(&path)? {
            merge(&mut merged, layer, "CELLCTL_CONFIG")?;
        }
        return Ok(merged.resolve());
    }
    if let Some(sys) = load_one("/etc/cellctl/config.toml")? {
        merge(&mut merged, sys, "/etc/cellctl/config.toml")?;
    }
    let user_path = user_config_path();
    if let Some(usr) = load_one(&user_path)? {
        merge(&mut merged, usr, "user")?;
    }
    Ok(merged.resolve())
}

/// Load just the user-layer config file (no merging, no defaults).
/// Returns the empty layer if the file is missing or `XDG_CONFIG_HOME`
/// / `HOME` are unset.
///
/// Used by `cellctl modems add/remove`: those subcommands edit only
/// the user file (so they can shadow or omit a system entry without
/// re-committing the entire merged view).
pub fn load_user_layer() -> Result<LayerConfig, LoadError> {
    let path = user_config_path();
    Ok(load_one(&path)?.unwrap_or_default())
}

/// Daemon loader: single fixed file, strict (`NoModems` is an error).
/// Mirrors today's behaviour for the `cellctl daemon` subcommand.
pub fn load_daemon(path: &str) -> Result<DaemonConfig, LoadError> {
    let body = read_file(path).map_err(|errno| LoadError::Io {
        path: path.to_string(),
        errno,
    })?;
    parse(&body).map_err(|err| LoadError::Parse {
        path: path.to_string(),
        err,
    })
}

/// Path to the per-user CLI config: `$XDG_CONFIG_HOME/cellctl/config.toml`
/// or `$HOME/.config/cellctl/config.toml`. Returns an empty string if
/// neither env var is set — caller treats that as "no user config".
pub fn user_config_path() -> String {
    if let Some(xdg) = read_env("XDG_CONFIG_HOME") {
        if !xdg.is_empty() {
            return format!("{xdg}/cellctl/config.toml");
        }
    }
    if let Some(home) = read_env("HOME") {
        if !home.is_empty() {
            return format!("{home}/.config/cellctl/config.toml");
        }
    }
    String::new()
}

/// Write the user config layer back to disk, creating parent dirs as
/// needed. Used by `cellctl modems add/remove`.
///
/// Only sections that the layer actually declared (`Some(_)`) are
/// emitted — a modem-only edit must not write `[daemon]` /
/// `[sink.datadog]` / `[collector]` blocks back, because doing so
/// would shadow `/etc/cellctl/config.toml`'s values on next merge
/// (and freeze them against future system changes).
pub fn save_user_config(layer: &LayerConfig) -> Result<String, LoadError> {
    let path = user_config_path();
    if path.is_empty() {
        return Err(LoadError::Io {
            path: "<user config>".into(),
            // No HOME / XDG_CONFIG_HOME — surface as ENOENT so error
            // formatting matches the "config file not found" path.
            errno: rustix::io::Errno::NOENT.raw_os_error(),
        });
    }
    save_layer_to(layer, &path)?;
    Ok(path)
}

/// Write `layer` to an explicit path, creating parent dirs as needed.
/// Exposed so tests can drive a temp directory without going through
/// `$XDG_CONFIG_HOME`/`$HOME` resolution (which `read_env` reads from
/// `/proc/self/environ` and so doesn't react to `std::env::set_var`).
pub fn save_layer_to(layer: &LayerConfig, path: &str) -> Result<(), LoadError> {
    if let Some(parent) = path.rsplit_once('/').map(|(p, _)| p) {
        if let Err(MkdirError { component, errno }) = mkdir_p(parent) {
            return Err(LoadError::Io {
                path: component,
                errno,
            });
        }
    }
    let body = serialize_toml(layer);
    write_file(path, body.as_bytes()).map_err(|errno| LoadError::Io {
        path: path.to_string(),
        errno,
    })
}

/// Render a `LayerConfig` back to TOML. Only sections the layer
/// actually set (`Some(_)`) and the layer's modems are emitted;
/// `None` sections are skipped so a CLI-managed user file stays a
/// modem-only overlay and doesn't override the system file's
/// defaults on the next layered load.
pub fn serialize_toml(layer: &LayerConfig) -> String {
    let mut out = String::new();
    out.push_str("# Managed by `cellctl modems` — keys are last-wins on reload.\n\n");

    if let Some(d) = &layer.daemon {
        out.push_str("[daemon]\n");
        out.push_str(&format!("log_level = {}\n", toml_string(&d.log_level)));
        out.push_str(&format!("state_dir = {}\n\n", toml_string(&d.state_dir)));
    }

    if let Some(s) = &layer.sink {
        out.push_str("[sink.datadog]\n");
        out.push_str(&format!(
            "api_key_file = {}\n",
            toml_string(&s.datadog.api_key_file)
        ));
        out.push_str(&format!("site = {}\n\n", toml_string(&s.datadog.site)));
    }

    if let Some(c) = &layer.collector {
        out.push_str("[collector]\n");
        out.push_str(&format!("interval_secs = {}\n", c.interval_secs));
        out.push_str(&format!("extras = {}\n", c.extras));
        out.push_str(&format!("host_tag = {}\n", toml_string(&c.host_tag)));
    }

    for m in &layer.modems {
        out.push_str("\n[[modem]]\n");
        out.push_str(&format!("name = {}\n", toml_string(&m.name)));
        match &m.locator {
            ModemLocator::UsbPortPath(p) => {
                out.push_str(&format!("usb_port = {}\n", toml_string(p.as_str())));
            }
            ModemLocator::DevPath(d) => {
                out.push_str(&format!("dev_path = {}\n", toml_string(d.as_str())));
            }
        }
        if let Some(b) = m.baud {
            out.push_str(&format!("baud = {b}\n"));
        }
    }
    out
}

fn toml_string(s: &str) -> String {
    // Conservative escape: only `"` and `\` need handling for our basic
    // string subset. Newlines in keys/paths shouldn't happen in
    // practice; surface as escaped sequences if they do.
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// Read+parse one config file into a [`LayerConfig`]. Missing file
/// (`ENOENT`) and empty path are *not* errors; both return `Ok(None)`,
/// signalling "this layer doesn't contribute". An empty file body
/// returns `Ok(Some(LayerConfig::default()))` — same end result as
/// "missing", but lets the caller record the layer in any future
/// "where did this value come from" diagnostics.
fn load_one(path: &str) -> Result<Option<LayerConfig>, LoadError> {
    if path.is_empty() {
        return Ok(None);
    }
    let body = match read_file(path) {
        Ok(s) => s,
        Err(errno) if errno == rustix::io::Errno::NOENT.raw_os_error() => return Ok(None),
        Err(errno) => {
            return Err(LoadError::Io {
                path: path.to_string(),
                errno,
            })
        }
    };
    if body.trim().is_empty() {
        return Ok(Some(LayerConfig::default()));
    }
    parse_relaxed(&body)
        .map(Some)
        .map_err(|err| LoadError::Parse {
            path: path.to_string(),
            err,
        })
}

/// Merge `incoming` into `merged` with last-wins per *section* for
/// `[daemon]`/`[sink]`/`[collector]` (a section is replaced only if
/// `incoming` declared it — `None` is left alone), and per-name
/// overrides for `[[modem]]`. Duplicates *within* `incoming` are an
/// error so a hand-edited file with two `[[modem]] name = "X"` blocks
/// fails loud.
fn merge(
    merged: &mut LayerConfig,
    incoming: LayerConfig,
    layer: &'static str,
) -> Result<(), LoadError> {
    // Section overwrites are gated by the type: `incoming.daemon ==
    // None` means the file had no `[daemon]` block and we leave
    // `merged.daemon` untouched. This is the contract that lets a
    // user file with only `[[modem]]` not clobber the system file's
    // `[daemon]`/`[sink]`/`[collector]` defaults.
    if let Some(d) = incoming.daemon {
        merged.daemon = Some(d);
    }
    if let Some(s) = incoming.sink {
        merged.sink = Some(s);
    }
    if let Some(c) = incoming.collector {
        merged.collector = Some(c);
    }

    let mut seen_in_layer: Vec<String> = Vec::with_capacity(incoming.modems.len());
    for m in incoming.modems {
        if seen_in_layer.iter().any(|n| n == &m.name) {
            return Err(LoadError::DuplicateInLayer {
                layer,
                name: m.name,
            });
        }
        seen_in_layer.push(m.name.clone());
        if let Some(slot) = merged.modems.iter_mut().find(|x| x.name == m.name) {
            *slot = m;
        } else {
            merged.modems.push(m);
        }
    }
    Ok(())
}

// -----------------------------------------------------------------------------
// Filesystem helpers (rustix). Kept here rather than in `platform::` because
// they're config-shaped — small text files, errno-mapped — and the daemon's
// `load_daemon` uses the same surface.
// -----------------------------------------------------------------------------

fn read_file(path: &str) -> Result<String, i32> {
    use rustix::fs::{Mode, OFlags};
    let fd = rustix::fs::open(path, OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty())
        .map_err(|e| e.raw_os_error())?;
    let out = crate::platform::io::read_all_fd(fd, 1024 * 1024).map_err(|e| e.raw_os_error())?;
    String::from_utf8(out).map_err(|_| rustix::io::Errno::ILSEQ.raw_os_error())
}

fn write_file(path: &str, body: &[u8]) -> Result<(), i32> {
    use rustix::fs::{Mode, OFlags};
    use rustix::io::IoSlice;
    // 0600: this is the per-user `~/.config/cellctl/config.toml`
    // and may persist deployment-shaped paths (USB topology,
    // future API key file refs). XDG convention is owner-only.
    let fd = rustix::fs::open(
        path,
        OFlags::WRONLY | OFlags::CREATE | OFlags::TRUNC | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )
    .map_err(|e| e.raw_os_error())?;
    let mut buf = body;
    while !buf.is_empty() {
        let iov = [IoSlice::new(buf)];
        match rustix::io::writev(rustix::fd::AsFd::as_fd(&fd), &iov) {
            Ok(0) => return Err(rustix::io::Errno::IO.raw_os_error()),
            Ok(n) => buf = &buf[n..],
            Err(e) if e == rustix::io::Errno::INTR => continue,
            Err(e) => return Err(e.raw_os_error()),
        }
    }
    Ok(())
}

/// Failure of [`mkdir_p`] — carries the component that actually
/// failed, not the original target, so the operator's error message
/// can point at the right rung of the path.
#[derive(Debug)]
struct MkdirError {
    component: String,
    errno: i32,
}

/// `mkdir -p path`. Idempotent; existing directories are fine, but an
/// existing *non*-directory at any component is rejected as ENOTDIR
/// rather than letting the subsequent `open(O_CREAT)` fail with a
/// confusing errno later.
fn mkdir_p(path: &str) -> Result<(), MkdirError> {
    if path.is_empty() || path == "/" {
        return Ok(());
    }
    let mut acc = String::new();
    if path.starts_with('/') {
        acc.push('/');
    }
    let mut first = true;
    for part in path.split('/') {
        if part.is_empty() {
            continue;
        }
        if !first {
            acc.push('/');
        }
        acc.push_str(part);
        first = false;
        match rustix::fs::mkdir(acc.as_str(), rustix::fs::Mode::RWXU) {
            Ok(()) => {}
            Err(e) if e == rustix::io::Errno::EXIST => {
                // EEXIST may be an existing dir (fine) or an existing
                // file/symlink-to-file (NOT fine — the next `open(child,
                // O_CREAT)` would fail with a confusing ENOTDIR much
                // later). Stat and surface ENOTDIR up front. POSIX
                // `S_IFMT`/`S_IFDIR` are stable kernel ABI constants —
                // used directly to keep this path libc-free in the
                // freestanding cross-build.
                const S_IFMT: u32 = 0o170_000;
                const S_IFDIR: u32 = 0o040_000;
                match rustix::fs::stat(acc.as_str()) {
                    #[allow(clippy::unnecessary_cast)] // st_mode width varies by target
                    Ok(st) if (st.st_mode as u32 & S_IFMT) == S_IFDIR => {}
                    Ok(_) => {
                        return Err(MkdirError {
                            component: acc,
                            errno: rustix::io::Errno::NOTDIR.raw_os_error(),
                        })
                    }
                    Err(e) => {
                        return Err(MkdirError {
                            component: acc,
                            errno: e.raw_os_error(),
                        })
                    }
                }
            }
            Err(e) => {
                return Err(MkdirError {
                    component: acc,
                    errno: e.raw_os_error(),
                })
            }
        }
    }
    Ok(())
}

/// Look up an environment variable. Returns `None` for missing
/// values. Non-UTF-8 values are surfaced to stderr and treated as
/// missing — silently ignoring `CELLCTL_CONFIG=<mojibake>` would
/// land the loader in the system+user fallback and override the
/// operator's intent invisibly.
///
/// Reads `/proc/self/environ` directly via `rustix` rather than
/// going through libc `getenv`. That choice keeps this path working
/// on the `target_env = ""` cross-build (where the freestanding bin
/// links against `origin` and has no libc), and it's a single
/// kernel-time snapshot — fine for the single-threaded CLI dispatch
/// path that doesn't itself call `setenv`. Cost: one extra
/// `/proc/self/environ` open per `read_env` call. Acceptable for
/// startup-only loaders.
pub(crate) fn read_env(name: &str) -> Option<String> {
    use rustix::fs::{Mode, OFlags};
    use rustix::io::IoSliceMut;

    let fd = match rustix::fs::open(
        "/proc/self/environ",
        OFlags::RDONLY | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(e) => {
            // Mirror the non-UTF-8 branch: a hard read failure (e.g. /proc
            // not mounted in a container) silently dropped back to the
            // system+user fallback, which is the exact "operator intent
            // overridden invisibly" mode this function is here to prevent.
            nolibc_rt::eprintln!(
                "warning: cannot read /proc/self/environ to look up ${name}: errno {}",
                e.raw_os_error()
            );
            return None;
        }
    };
    let mut bytes: Vec<u8> = Vec::with_capacity(4096);
    let mut buf = [0u8; 4096];
    loop {
        let mut iov = [IoSliceMut::new(&mut buf)];
        match rustix::io::readv(rustix::fd::AsFd::as_fd(&fd), &mut iov) {
            Ok(0) => break,
            Ok(n) => bytes.extend_from_slice(&buf[..n]),
            Err(e) if e == rustix::io::Errno::INTR => continue,
            Err(e) => {
                nolibc_rt::eprintln!(
                    "warning: read /proc/self/environ failed for ${name}: errno {}",
                    e.raw_os_error()
                );
                return None;
            }
        }
        // /proc/self/environ rarely exceeds a few KiB. Cap at 1 MiB
        // so a degenerate /proc can't exhaust memory. Fail closed if
        // hit: searching a truncated buffer can silently drop the
        // requested var (changing config precedence) or — worse — match
        // a partial trailing entry whose value got cut mid-byte.
        if bytes.len() > 1024 * 1024 {
            nolibc_rt::eprintln!(
                "warning: /proc/self/environ exceeded 1 MiB while looking up ${name}; ignoring environment override"
            );
            return None;
        }
    }
    let needle_eq = name.as_bytes();
    for entry in bytes.split(|&b| b == 0) {
        if entry.is_empty() {
            continue;
        }
        let eq = match entry.iter().position(|&b| b == b'=') {
            Some(i) => i,
            None => continue,
        };
        if &entry[..eq] != needle_eq {
            continue;
        }
        let val = &entry[eq + 1..];
        return match core::str::from_utf8(val) {
            Ok(s) => Some(s.into()),
            Err(_) => {
                nolibc_rt::eprintln!("warning: ignoring non-UTF-8 ${name} value");
                None
            }
        };
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const HAPPY: &str = r#"
[daemon]
log_level = "debug"
state_dir = "/var/lib/cellctl"

[sink.datadog]
api_key_file = "/etc/datadog-api-key"
site = "datadoghq.eu"

[collector]
interval_secs = 30
extras = true
host_tag = "router-1"

[[modem]]
name = "modem_plus"
usb_port = "2-1.2"

[[modem]]
name = "modem_esim"
usb_port = "2-1.1"
"#;

    #[test]
    fn happy_path() {
        let c = parse(HAPPY).expect("parse ok");
        assert_eq!(c.daemon.log_level, "debug");
        assert_eq!(c.sink.datadog.site, "datadoghq.eu");
        assert!(c.collector.extras);
        assert_eq!(c.collector.interval_secs, 30);
        assert_eq!(c.modems.len(), 2);
        assert_eq!(c.modems[0].name, "modem_plus");
        assert_eq!(
            c.modems[0].locator,
            ModemLocator::UsbPortPath("2-1.2".into())
        );
        assert_eq!(
            c.modems[1].locator,
            ModemLocator::UsbPortPath("2-1.1".into())
        );
    }

    #[test]
    fn modem_session_defaults_when_omitted() {
        let s = "[[modem]]\nname=\"m\"\nusb_port=\"x\"\n";
        let c = parse(s).unwrap();
        let want = SessionConfig::default();
        assert_eq!(c.modems[0].session, want);
        // Spot-check the defaults the bringup recipe leans on.
        assert_eq!(c.modems[0].session.cid, 1);
        assert_eq!(c.modems[0].session.pdp_type, PdpType::Ipv4V6);
        assert_eq!(c.modems[0].session.registration_timeout_secs, 45);
        assert!(c.modems[0].session.force_sub1_on_empty_euicc);
        assert!(c.modems[0].session.reconcile);
    }

    #[test]
    fn modem_session_keys_parsed() {
        let s = r#"
[[modem]]
name = "m"
usb_port = "2-1.1"

[modem.session]
apn = "internet"
pdp_type = "IPV4V6"
cid = 2
registration_timeout_secs = 60
force_sub1_on_empty_euicc = false
reconcile = false
"#;
        let c = parse(s).unwrap();
        let s = &c.modems[0].session;
        assert_eq!(s.apn, "internet");
        assert_eq!(s.pdp_type, PdpType::Ipv4V6);
        assert_eq!(s.cid, 2);
        assert_eq!(s.registration_timeout_secs, 60);
        assert!(!s.force_sub1_on_empty_euicc);
        assert!(!s.reconcile);
    }

    #[test]
    fn modem_session_scopes_to_last_modem() {
        // Two modems, only the second has a [modem.session] block. Make
        // sure the keys land on modem #2 and not modem #1.
        let s = r#"
[[modem]]
name = "a"
usb_port = "2-1.1"

[[modem]]
name = "b"
usb_port = "2-1.2"

[modem.session]
apn = "second-only"
"#;
        let c = parse(s).unwrap();
        assert!(c.modems[0].session.apn.is_empty());
        assert_eq!(c.modems[1].session.apn, "second-only");
    }

    #[test]
    fn modem_session_without_modem_is_unknown_section() {
        let s = "[modem.session]\napn = \"x\"\n";
        let err = parse(s).unwrap_err();
        assert!(matches!(
            err,
            ConfigError::Parse {
                kind: ParseKind::UnknownSection,
                ..
            }
        ));
    }

    #[test]
    fn modem_session_invalid_pdp_type_rejected() {
        let s = "[[modem]]\nname=\"m\"\nusb_port=\"x\"\n[modem.session]\npdp_type=\"bogus\"\n";
        assert!(matches!(
            parse(s).unwrap_err(),
            ConfigError::InvalidValue {
                field: "modem.session.pdp_type",
                ..
            }
        ));
    }

    #[test]
    fn modem_session_cid_out_of_range_rejected() {
        let s = "[[modem]]\nname=\"m\"\nusb_port=\"x\"\n[modem.session]\ncid=0\n";
        assert!(matches!(
            parse(s).unwrap_err(),
            ConfigError::InvalidValue {
                field: "modem.session.cid",
                ..
            }
        ));
    }

    #[test]
    fn dev_path_locator_accepted() {
        let s = "[[modem]]\nname=\"m\"\ndev_path=\"/dev/ttyUSB2\"\n";
        let c = parse(s).unwrap();
        assert_eq!(
            c.modems[0].locator,
            ModemLocator::DevPath("/dev/ttyUSB2".into())
        );
    }

    #[test]
    fn locator_missing_rejected() {
        let s = "[[modem]]\nname = \"m\"\n";
        assert!(matches!(
            parse(s).unwrap_err(),
            ConfigError::LocatorRequired
        ));
    }

    #[test]
    fn locator_both_set_rejected() {
        let s = "[[modem]]\nname=\"m\"\nusb_port=\"2-1.2\"\ndev_path=\"/dev/ttyUSB2\"\n";
        assert!(matches!(
            parse(s).unwrap_err(),
            ConfigError::LocatorRequired
        ));
    }

    #[test]
    fn unknown_key_rejected() {
        let s =
            "[daemon]\nlog_level = \"info\"\nbogus = 1\n[[modem]]\nname=\"m\"\nusb_port=\"x\"\n";
        let err = parse(s).unwrap_err();
        assert!(matches!(
            err,
            ConfigError::Parse {
                kind: ParseKind::UnknownKey,
                ..
            }
        ));
    }

    #[test]
    fn unknown_section_rejected() {
        let s = "[bogus]\nfoo = 1\n";
        let err = parse(s).unwrap_err();
        assert!(matches!(
            err,
            ConfigError::Parse {
                kind: ParseKind::UnknownSection,
                ..
            }
        ));
    }

    #[test]
    fn missing_modem_name_field() {
        let s = "[[modem]]\nusb_port = \"2-1.2\"\n";
        let err = parse(s).unwrap_err();
        assert!(matches!(err, ConfigError::MissingField("modem.name")));
    }

    #[test]
    fn no_modems_rejected() {
        let s = "[daemon]\nlog_level = \"info\"\n";
        assert!(matches!(parse(s).unwrap_err(), ConfigError::NoModems));
    }

    #[test]
    fn duplicate_key_rejected() {
        let s = "[daemon]\nlog_level = \"info\"\nlog_level = \"debug\"\n[[modem]]\nname=\"m\"\nusb_port=\"x\"\n";
        let err = parse(s).unwrap_err();
        assert!(matches!(
            err,
            ConfigError::Parse {
                kind: ParseKind::DuplicateKey,
                ..
            }
        ));
    }

    #[test]
    fn comment_in_quoted_string_preserved() {
        let s = "[[modem]]\nname = \"a#b\"\nusb_port = \"x\"\n";
        let c = parse(s).unwrap();
        assert_eq!(c.modems[0].name, "a#b");
    }

    #[test]
    fn interval_out_of_range_rejected() {
        let s = "[collector]\ninterval_secs = 0\n[[modem]]\nname=\"m\"\nusb_port=\"x\"\n";
        let err = parse(s).unwrap_err();
        assert!(matches!(err, ConfigError::InvalidValue { .. }));
    }

    #[test]
    fn defaults_apply_when_unset() {
        let s = "[[modem]]\nname=\"m\"\nusb_port=\"x\"\n";
        let c = parse(s).unwrap();
        assert_eq!(c.collector.interval_secs, 30);
        assert!(!c.collector.extras);
        assert_eq!(c.daemon.log_level, "info");
        assert_eq!(c.sink.datadog.site, "datadoghq.com");
    }

    #[test]
    fn malformed_value() {
        let s = "[daemon]\nlog_level = unquoted\n[[modem]]\nname=\"m\"\nusb_port=\"x\"\n";
        let err = parse(s).unwrap_err();
        assert!(matches!(
            err,
            ConfigError::Parse {
                kind: ParseKind::UnexpectedChar,
                ..
            }
        ));
    }

    #[test]
    fn baud_round_trip() {
        let src = r#"
[[modem]]
name = "bench"
usb_port = "2-1.2"
baud = 230400
"#;
        let c = parse(src).unwrap();
        assert_eq!(c.modems.len(), 1);
        assert_eq!(c.modems[0].baud, Some(230_400));
    }

    #[test]
    fn parse_relaxed_allows_zero_modems() {
        let s = "[daemon]\nlog_level = \"info\"\n";
        let c = parse_relaxed(s).unwrap();
        assert!(c.modems.is_empty());
        // Section was set in the file → Some(...) so a merge would
        // overwrite a prior layer's [daemon].
        assert_eq!(c.daemon.unwrap().log_level, "info");
    }

    #[test]
    fn parse_strict_still_rejects_zero_modems() {
        let s = "[daemon]\nlog_level = \"info\"\n";
        assert!(matches!(parse(s).unwrap_err(), ConfigError::NoModems));
    }

    #[test]
    fn parse_relaxed_unset_section_stays_none() {
        // The whole point of LayerConfig: a file with only [[modem]]
        // must NOT carry a defaulted [daemon] forward — otherwise
        // merging it on top of /etc would clobber the system file's
        // log_level back to "info".
        let s = "[[modem]]\nname=\"bench\"\nusb_port=\"2-1.2\"\n";
        let c = parse_relaxed(s).unwrap();
        assert!(c.daemon.is_none());
        assert!(c.sink.is_none());
        assert!(c.collector.is_none());
        assert_eq!(c.modems.len(), 1);
    }

    #[test]
    fn merge_user_overrides_system_modem_by_name() {
        let sys = parse_relaxed("[[modem]]\nname = \"bench\"\nusb_port = \"2-1.2\"\n").unwrap();
        let usr =
            parse_relaxed("[[modem]]\nname = \"bench\"\nusb_port = \"2-1.4\"\nbaud = 460800\n")
                .unwrap();
        let mut merged = sys;
        merge(&mut merged, usr, "user").unwrap();
        assert_eq!(merged.modems.len(), 1);
        assert_eq!(
            merged.modems[0].locator,
            ModemLocator::UsbPortPath("2-1.4".into())
        );
        assert_eq!(merged.modems[0].baud, Some(460_800));
    }

    #[test]
    fn merge_appends_new_modems() {
        let sys = parse_relaxed("[[modem]]\nname = \"a\"\nusb_port = \"1\"\n").unwrap();
        let usr = parse_relaxed("[[modem]]\nname = \"b\"\nusb_port = \"2\"\n").unwrap();
        let mut merged = sys;
        merge(&mut merged, usr, "user").unwrap();
        let names: alloc::vec::Vec<&str> = merged.modems.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["a", "b"]);
    }

    #[test]
    fn merge_user_modem_only_does_not_clobber_system_daemon() {
        // Regression: a user file with only [[modem]] must leave
        // merged.daemon untouched. With LayerConfig this is enforced
        // by the type — incoming.daemon == None means "skip".
        let sys = parse_relaxed(
            "[daemon]\nlog_level = \"debug\"\n[[modem]]\nname = \"sys\"\nusb_port = \"1\"\n",
        )
        .unwrap();
        let usr = parse_relaxed("[[modem]]\nname = \"usr\"\nusb_port = \"2\"\n").unwrap();
        let mut merged = sys;
        merge(&mut merged, usr, "user").unwrap();
        let resolved = merged.resolve();
        assert_eq!(resolved.daemon.log_level, "debug");
        assert_eq!(resolved.modems.len(), 2);
    }

    #[test]
    fn merge_user_section_overwrites_system_section() {
        // The other side of the same coin: when the user file *does*
        // declare a section, last-wins applies.
        let sys = parse_relaxed("[daemon]\nlog_level = \"debug\"\n").unwrap();
        let usr = parse_relaxed("[daemon]\nlog_level = \"trace\"\n").unwrap();
        let mut merged = sys;
        merge(&mut merged, usr, "user").unwrap();
        assert_eq!(merged.daemon.unwrap().log_level, "trace");
    }

    #[test]
    fn layer_resolve_fills_defaults() {
        let layer = LayerConfig::default();
        let cfg = layer.resolve();
        assert_eq!(cfg.daemon.log_level, "info");
        assert_eq!(cfg.sink.datadog.site, "datadoghq.com");
        assert_eq!(cfg.collector.interval_secs, 30);
        assert!(cfg.modems.is_empty());
    }

    #[test]
    fn serialize_round_trip() {
        let original = parse_relaxed(
            r#"
[daemon]
log_level = "debug"

[[modem]]
name = "bench"
usb_port = "2-1.2"
baud = 460800
"#,
        )
        .unwrap();
        let toml = serialize_toml(&original);
        let round = parse_relaxed(&toml).unwrap().resolve();
        assert_eq!(round.daemon.log_level, "debug");
        assert_eq!(round.modems.len(), 1);
        assert_eq!(round.modems[0].name, "bench");
        assert_eq!(round.modems[0].baud, Some(460_800));
    }

    #[test]
    fn serialize_escapes_quotes_in_strings() {
        let mut c = LayerConfig::default();
        c.modems.push(ModemConfig {
            name: "n".into(),
            locator: ModemLocator::DevPath("/dev/x\"y".into()),
            baud: None,
            session: Default::default(),
        });
        let s = serialize_toml(&c);
        assert!(s.contains(r#"dev_path = "/dev/x\"y""#));
    }

    #[test]
    fn serialize_omits_unset_sections() {
        // A modem-only layer must not emit `[daemon]`/`[sink.datadog]`/
        // `[collector]` blocks — emitting defaults would shadow the
        // system file's values on the next layered load.
        let mut layer = LayerConfig::default();
        layer.modems.push(ModemConfig {
            name: "bench".into(),
            locator: ModemLocator::UsbPortPath("2-1.2".into()),
            baud: None,
            session: Default::default(),
        });
        let s = serialize_toml(&layer);
        assert!(!s.contains("[daemon]"), "unexpected [daemon] in {s:?}");
        assert!(
            !s.contains("[sink.datadog]"),
            "unexpected [sink.datadog] in {s:?}"
        );
        assert!(
            !s.contains("[collector]"),
            "unexpected [collector] in {s:?}"
        );
        assert!(s.contains("[[modem]]"));
    }

    #[test]
    fn parse_decodes_emitted_escape_sequences() {
        // The four sequences `toml_string` emits (`\"`, `\\`, `\n`,
        // `\r`) must round-trip through `parse_relaxed`. Before the
        // parser learned escapes, a CLI-managed config containing
        // any of these silently failed to load on next run.
        let lit = "[[modem]]\nname = \"a\\\"b\\\\c\\nd\"\nusb_port = \"2-1.2\"\n";
        let c = parse_relaxed(lit).unwrap();
        assert_eq!(c.modems[0].name, "a\"b\\c\nd");
    }

    #[test]
    fn round_trip_through_serializer_preserves_quoted_value() {
        // End-to-end: build → serialize → re-parse → assert equal.
        // This is the regression test for the bot-flagged escape
        // mismatch between `toml_string` and `parse_value`.
        let mut original = LayerConfig::default();
        original.modems.push(ModemConfig {
            name: "wei\"rd".into(),
            locator: ModemLocator::DevPath("/dev/x\\path".into()),
            baud: Some(115_200),
            session: Default::default(),
        });
        let toml = serialize_toml(&original);
        let round = parse_relaxed(&toml).unwrap().resolve();
        assert_eq!(round.modems.len(), 1);
        assert_eq!(round.modems[0].name, "wei\"rd");
        assert_eq!(
            round.modems[0].locator,
            ModemLocator::DevPath("/dev/x\\path".into())
        );
        assert_eq!(round.modems[0].baud, Some(115_200));
    }

    #[test]
    fn parse_rejects_unknown_escape() {
        // Anything outside the four sequences we emit is malformed —
        // refuse to parse rather than silently dropping bytes.
        let lit = "[[modem]]\nname = \"bad\\xq\"\nusb_port = \"x\"\n";
        let err = parse_relaxed(lit).unwrap_err();
        assert!(matches!(
            err,
            ConfigError::Parse {
                kind: ParseKind::UnexpectedChar,
                ..
            }
        ));
    }

    #[test]
    fn resolved_baud_precedence() {
        let m = ModemConfig {
            name: "x".into(),
            locator: ModemLocator::DevPath("/dev/x".into()),
            baud: Some(230_400),
            session: Default::default(),
        };
        let cat = crate::modems::FM350_GL;

        // CLI override wins everything
        assert_eq!(m.resolved_baud(Some(9600), Some(&cat)), 9600);
        // Config baud wins over catalog
        assert_eq!(m.resolved_baud(None, Some(&cat)), 230_400);
        // Catalog wins over fallback
        let bare = ModemConfig {
            baud: None,
            session: Default::default(),
            ..m.clone()
        };
        assert_eq!(bare.resolved_baud(None, Some(&cat)), cat.default_baud);
        // Fallback when nothing else known
        assert_eq!(bare.resolved_baud(None, None), UNKNOWN_MODEM_BAUD);
    }

    // ------------------------------------------------------------------
    // Disk-touching tests for `load_one` / `save_layer_to`.
    //
    // `load_cli`'s env-driven precedence (`CELLCTL_CONFIG`) cannot be
    // exercised in-process because `read_env` reads from
    // `/proc/self/environ`, which only reflects the env at exec time
    // (not subsequent `set_var` calls). Coverage of the layered
    // semantics instead goes through `load_one` + `merge` + `resolve`,
    // which is exactly what `load_cli` composes.
    // ------------------------------------------------------------------

    fn unique_tmp(prefix: &str) -> String {
        // Two parallel `cargo test` runs must not collide on shared
        // tmp paths. PID + monotonic nanos (matches the convention in
        // `platform::usb_resolve` tests).
        let pid = rustix::process::getpid().as_raw_nonzero().get();
        let ts = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
        format!(
            "/tmp/cellctl_cfgtest_{prefix}_{pid}_{}_{}",
            ts.tv_sec, ts.tv_nsec
        )
    }

    #[test]
    fn load_one_returns_none_for_missing_file() {
        let path = unique_tmp("missing");
        assert!(matches!(load_one(&path), Ok(None)));
    }

    #[test]
    fn load_one_returns_none_for_empty_path() {
        // Empty path == "no user config configured"; must not error.
        assert!(matches!(load_one(""), Ok(None)));
    }

    #[test]
    fn load_one_io_error_for_directory() {
        // Opening a directory with O_RDONLY succeeds on Linux but
        // reading it returns EISDIR. Either way, `load_one` must
        // surface a `LoadError::Io` rather than swallow it.
        let dir = unique_tmp("dir");
        let _ = mkdir_p(&dir);
        let r = load_one(&dir);
        let _ = rustix::fs::rmdir(dir.as_str());
        match r {
            Err(LoadError::Io { path, .. }) => assert_eq!(path, dir),
            other => panic!("expected Io error, got {other:?}"),
        }
    }

    #[test]
    fn load_one_attaches_path_to_parse_error() {
        let path = unique_tmp("parse_err");
        write_file(&path, b"[bogus_section]\nfoo = 1\n").unwrap();
        let r = load_one(&path);
        let _ = rustix::fs::unlink(path.as_str());
        match r {
            Err(LoadError::Parse { path: p, .. }) => assert_eq!(p, path),
            other => panic!("expected Parse error, got {other:?}"),
        }
    }

    #[test]
    fn save_layer_to_round_trips_through_disk() {
        // End-to-end: build → save → load → assert. Catches
        // mkdir_p, write_file, and serializer↔parser drift in one
        // shot.
        let dir = unique_tmp("save_rt");
        let path = format!("{dir}/cellctl/config.toml");

        let mut layer = LayerConfig::default();
        layer.modems.push(ModemConfig {
            name: "bench".into(),
            locator: ModemLocator::UsbPortPath("2-1.2".into()),
            baud: Some(230_400),
            session: Default::default(),
        });
        save_layer_to(&layer, &path).expect("save");

        let loaded = load_one(&path).expect("load").expect("file present");
        assert_eq!(loaded.modems.len(), 1);
        assert_eq!(loaded.modems[0].name, "bench");
        assert_eq!(loaded.modems[0].baud, Some(230_400));
        // Modem-only layer must not have written defaulted sections,
        // or the next layered load would shadow the system file.
        assert!(loaded.daemon.is_none());
        assert!(loaded.sink.is_none());
        assert!(loaded.collector.is_none());

        let _ = rustix::fs::unlink(path.as_str());
        let _ = rustix::fs::rmdir(format!("{dir}/cellctl").as_str());
        let _ = rustix::fs::rmdir(dir.as_str());
    }

    #[test]
    fn layered_load_user_modem_shadows_system_modem() {
        // Simulates `load_cli` with two real on-disk files: system at
        // /etc-equivalent + user at $XDG-equivalent. Same-name modem
        // in the user layer wins; system-only modems still appear.
        let sys_path = unique_tmp("layered_sys");
        let usr_path = unique_tmp("layered_usr");

        write_file(
            &sys_path,
            b"[daemon]\nlog_level = \"debug\"\n\
              [[modem]]\nname = \"bench\"\nusb_port = \"2-1.2\"\n\
              [[modem]]\nname = \"sys_only\"\nusb_port = \"2-1.4\"\n",
        )
        .unwrap();
        write_file(
            &usr_path,
            b"[[modem]]\nname = \"bench\"\nusb_port = \"2-1.6\"\nbaud = 460800\n",
        )
        .unwrap();

        let mut merged = LayerConfig::default();
        merge(&mut merged, load_one(&sys_path).unwrap().unwrap(), "system").unwrap();
        merge(&mut merged, load_one(&usr_path).unwrap().unwrap(), "user").unwrap();
        let cfg = merged.resolve();

        // System's [daemon] survives a user file with no [daemon].
        assert_eq!(cfg.daemon.log_level, "debug");
        // bench's locator and baud come from the user layer.
        let bench = cfg.modems.iter().find(|m| m.name == "bench").unwrap();
        assert_eq!(bench.locator, ModemLocator::UsbPortPath("2-1.6".into()));
        assert_eq!(bench.baud, Some(460_800));
        // sys_only is preserved.
        assert!(cfg.modems.iter().any(|m| m.name == "sys_only"));

        let _ = rustix::fs::unlink(sys_path.as_str());
        let _ = rustix::fs::unlink(usr_path.as_str());
    }
}
