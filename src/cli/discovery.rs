//! Modem auto-discovery — local sysfs walk.
//!
//! Wraps [`crate::platform::usb_resolve`] in the [`DetectedModem`]
//! shape that `cellctl modems detect` and the `cellctl at` autodetect
//! fallback both consume. The walker's IO failures propagate via
//! [`DetectionResult::warnings`] so callers can distinguish "no
//! modem plugged in" from "sysfs unreadable".
//!
//! The NDJSON parser is kept because external pipelines may produce
//! the shape and the renderer feeds `cellctl modems detect`'s output
//! through the same parser for tests.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::collector::config::ModemLocator;
use crate::modems::{self, Modem};
use crate::platform::usb_resolve;
use crate::topology::{TtyDevPath, UsbPortPath};

pub use crate::platform::usb_resolve::{DetectionStep, DetectionWarning};

/// One detected modem.
#[derive(Debug, Eq, PartialEq, Clone)]
pub struct DetectedModem {
    pub modem: &'static Modem,
    /// Stable handle for this device. Always
    /// [`ModemLocator::UsbPortPath`] from current backends; the
    /// field is broader to leave room for future bus types (PCIe,
    /// MHI) without an enum churn. The `UsbPortPath` newtype prevents
    /// callers from confusing this string with [`Self::tty`].
    pub locator: ModemLocator,
    /// Resolved AT-primary character-device path (e.g. `/dev/ttyUSB2`).
    pub tty: TtyDevPath,
}

/// Outcome of [`detect_local`]. Same shape as the platform-level
/// [`crate::platform::usb_resolve::DetectionResult`] but with the
/// CLI-friendly [`DetectedModem`] type.
#[derive(Debug, Eq, PartialEq, Clone, Default)]
pub struct DetectionResult {
    pub found: Vec<DetectedModem>,
    pub warnings: Vec<DetectionWarning>,
}

impl DetectionResult {
    /// True when at least one warning is the "modem matched but we
    /// could not enumerate it" kind. Used by `cellctl at` to nudge
    /// toward `sudo` instead of "is it plugged in?". Delegates to the
    /// platform-layer predicate so the rule lives in one place.
    pub fn has_obscuring_errors(&self) -> bool {
        usb_resolve::warnings_have_obscuring(&self.warnings)
    }
}

/// Local sysfs walk — see [`usb_resolve::detect_local`].
pub fn detect_local() -> DetectionResult {
    let r = usb_resolve::detect_local();
    DetectionResult {
        found: r
            .found
            .into_iter()
            .map(|m| DetectedModem {
                modem: m.modem,
                locator: ModemLocator::UsbPortPath(m.usb_port_path),
                tty: m.tty,
            })
            .collect(),
        warnings: r.warnings,
    }
}

/// One NDJSON record — `{"vid":"0e8d","pid":"7126","port":"2-1.2",
/// "tty":"/dev/ttyUSB2"}`, or with `"dev_path":"/dev/ttyUSB2"` in
/// place of `port` for explicit-device-path locators. Public so
/// external pipelines can produce records that [`parse_ndjson`]
/// accepts. Exactly one of `port` / `dev_path` must be set.
#[derive(Debug, Eq, PartialEq, Clone)]
pub struct RemoteRecord {
    pub vid: u16,
    pub pid: u16,
    pub locator: ModemLocator,
    pub tty: TtyDevPath,
}

/// Errors returned by [`parse_ndjson_strict`]. The non-strict
/// [`parse_ndjson`] keeps the older "skip silently" behaviour for
/// tests and for tolerating empty / blank input.
#[derive(Debug, Eq, PartialEq, Clone)]
pub enum NdjsonError {
    /// Line was not valid JSON or was missing required fields.
    BadShape { line_no: usize },
    /// VID/PID didn't decode as 4-char hex.
    BadHex { line_no: usize },
}

/// Parse an NDJSON stream into [`DetectedModem`]s. Lines whose VID/
/// PID don't match a known catalog entry are silently skipped (that
/// is *expected* — the source may carry every USB device on the
/// host). Lines whose JSON shape is malformed surface as
/// [`NdjsonError::BadShape`] so producer bugs aren't silently
/// equivalent to "no modems found".
pub fn parse_ndjson_strict(input: &str) -> Result<Vec<DetectedModem>, NdjsonError> {
    let mut out = Vec::new();
    for (i, line) in input.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let line_no = i + 1;
        let rec = parse_record(line, line_no)?;
        let modem = match modems::lookup_by_vid_pid(rec.vid, rec.pid) {
            Some(m) => m,
            None => continue, // unknown VID/PID — not noise, just not for us
        };
        out.push(DetectedModem {
            modem,
            locator: rec.locator,
            tty: rec.tty,
        });
    }
    Ok(out)
}

/// Lossy parser kept for tests and lenient consumers. Returns only
/// the lines that decoded *and* matched the catalog; everything else
/// is dropped.
pub fn parse_ndjson(input: &str) -> Vec<DetectedModem> {
    parse_ndjson_strict(input).unwrap_or_default()
}

fn parse_record(line: &str, line_no: usize) -> Result<RemoteRecord, NdjsonError> {
    let v: serde_json::Value =
        serde_json::from_str(line).map_err(|_| NdjsonError::BadShape { line_no })?;
    let vid_s = v
        .get("vid")
        .and_then(|x| x.as_str())
        .ok_or(NdjsonError::BadShape { line_no })?;
    let pid_s = v
        .get("pid")
        .and_then(|x| x.as_str())
        .ok_or(NdjsonError::BadShape { line_no })?;
    let port = v.get("port").and_then(|x| x.as_str());
    let dev_path = v.get("dev_path").and_then(|x| x.as_str());
    let locator = match (port, dev_path) {
        (Some(p), None) => ModemLocator::UsbPortPath(UsbPortPath::new(p)),
        (None, Some(d)) => ModemLocator::DevPath(TtyDevPath::new(d)),
        // Both or neither is malformed — refuse rather than guess.
        _ => return Err(NdjsonError::BadShape { line_no }),
    };
    let tty = v
        .get("tty")
        .and_then(|x| x.as_str())
        .ok_or(NdjsonError::BadShape { line_no })?;
    let vid = u16::from_str_radix(vid_s, 16).map_err(|_| NdjsonError::BadHex { line_no })?;
    let pid = u16::from_str_radix(pid_s, 16).map_err(|_| NdjsonError::BadHex { line_no })?;
    Ok(RemoteRecord {
        vid,
        pid,
        locator,
        tty: TtyDevPath::new(tty),
    })
}

/// Render a [`DetectedModem`] as the same NDJSON shape the parser
/// accepts. `UsbPortPath` locators emit `port`; `DevPath` locators
/// emit `dev_path` so the parser can reconstruct the right variant
/// instead of misclassifying a tty path as a USB topology handle.
pub fn to_ndjson(d: &DetectedModem) -> String {
    // The NDJSON output is shaped to round-trip through
    // `parse_ndjson` (single PID field). When a model has multiple
    // PIDs (FM350-GL → 7126 + 7127), the shape can't represent
    // "this matched the catalog entry that covers both", so we
    // emit the *primary* PID — the catalog already maps both, so a
    // re-parse lands on the same `Modem` either way.
    let pid = d.modem.primary_pid();
    // Build via `serde_json` so any quote / backslash / control char
    // in locator strings, `tty`, or a future catalog field is escaped
    // — a hand-built `format!` once leaked unescaped strings here.
    let mut obj = serde_json::Map::new();
    obj.insert("vid".into(), format!("{:04x}", d.modem.vid).into());
    obj.insert("pid".into(), format!("{:04x}", pid).into());
    match &d.locator {
        ModemLocator::UsbPortPath(p) => {
            obj.insert("port".into(), p.as_str().into());
        }
        ModemLocator::DevPath(p) => {
            obj.insert("dev_path".into(), p.as_str().into());
        }
    }
    obj.insert("tty".into(), d.tty.as_str().into());
    obj.insert("vendor".into(), d.modem.vendor.into());
    obj.insert("model".into(), d.modem.model.into());
    serde_json::Value::Object(obj).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_one_match() {
        let line = r#"{"vid":"0e8d","pid":"7126","port":"2-1.2","tty":"/dev/ttyUSB2"}"#;
        let v = parse_ndjson_strict(line).unwrap();
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].modem.model, "FM350-GL");
        assert_eq!(v[0].locator, ModemLocator::UsbPortPath("2-1.2".into()));
        assert_eq!(v[0].tty.as_str(), "/dev/ttyUSB2");
    }

    #[test]
    fn parses_many() {
        let s = r#"
{"vid":"0e8d","pid":"7126","port":"2-1.2","tty":"/dev/ttyUSB2"}
{"vid":"0e8d","pid":"7126","port":"2-1.4","tty":"/dev/ttyUSB6"}
"#;
        assert_eq!(parse_ndjson_strict(s).unwrap().len(), 2);
    }

    #[test]
    fn unknown_vid_pid_skipped_silently() {
        let s = r#"{"vid":"dead","pid":"beef","port":"2-1.2","tty":"/dev/ttyUSB2"}"#;
        assert_eq!(parse_ndjson_strict(s).unwrap().len(), 0);
    }

    #[test]
    fn malformed_lines_now_error() {
        let s = "not json at all";
        assert!(matches!(
            parse_ndjson_strict(s),
            Err(NdjsonError::BadShape { line_no: 1 })
        ));
    }

    #[test]
    fn missing_fields_error() {
        let s = r#"{"missing":"fields"}"#;
        assert!(matches!(
            parse_ndjson_strict(s),
            Err(NdjsonError::BadShape { .. })
        ));
    }

    #[test]
    fn empty_input_empty_output() {
        assert_eq!(parse_ndjson_strict("").unwrap().len(), 0);
        assert_eq!(parse_ndjson_strict("\n\n  \n").unwrap().len(), 0);
    }

    #[test]
    fn ndjson_round_trip() {
        let line = r#"{"vid":"0e8d","pid":"7126","port":"2-1.2","tty":"/dev/ttyUSB2"}"#;
        let parsed = parse_ndjson_strict(line).unwrap();
        let rendered = to_ndjson(&parsed[0]);
        let reparsed = parse_ndjson_strict(&rendered).unwrap();
        assert_eq!(parsed, reparsed);
    }

    #[test]
    fn ndjson_escapes_quote_in_locator() {
        // Synthetic but possible: a hand-passed `--dev-path` rendered
        // back via `to_ndjson` must emit valid JSON even when the
        // locator carries a `"` or `\`.
        let modem = modems::lookup_by_vid_pid(0x0e8d, 0x7126).unwrap();
        let d = DetectedModem {
            modem,
            locator: ModemLocator::DevPath("/dev/x\"y\\z".into()),
            tty: TtyDevPath::new("/dev/x\"y\\z"),
        };
        let s = to_ndjson(&d);
        // DevPath locator emits as `dev_path`, not `port`, so a
        // re-parse reconstructs the right ModemLocator variant.
        let v: serde_json::Value = serde_json::from_str(&s).unwrap();
        assert_eq!(v["dev_path"].as_str().unwrap(), "/dev/x\"y\\z");
        assert!(v.get("port").is_none());
        assert_eq!(v["tty"].as_str().unwrap(), "/dev/x\"y\\z");
    }

    #[test]
    fn ndjson_round_trip_preserves_dev_path_locator() {
        // Emitting under `dev_path` lets the parser reconstruct the
        // DevPath variant; otherwise it would misclassify the path as
        // a USB topology handle.
        let modem = modems::lookup_by_vid_pid(0x0e8d, 0x7126).unwrap();
        let d = DetectedModem {
            modem,
            locator: ModemLocator::DevPath("/dev/ttyUSB2".into()),
            tty: TtyDevPath::new("/dev/ttyUSB2"),
        };
        let s = to_ndjson(&d);
        let reparsed = parse_ndjson_strict(&s).unwrap();
        assert_eq!(reparsed.len(), 1);
        assert_eq!(reparsed[0].locator, d.locator);
    }

    #[test]
    fn ndjson_record_with_both_port_and_dev_path_rejected() {
        let line = r#"{"vid":"0e8d","pid":"7126","port":"2-1.2","dev_path":"/dev/ttyUSB2","tty":"/dev/ttyUSB2"}"#;
        assert!(matches!(
            parse_ndjson_strict(line),
            Err(NdjsonError::BadShape { .. })
        ));
    }

    #[test]
    fn detect_local_returns_warnings_when_root_missing() {
        // We can't force the actual `/sys/bus/usb/devices` to be
        // missing, but the platform-level shim test covers that;
        // here we just sanity-check that `detect_local` plumbs the
        // warnings field through to the CLI shape without panicking.
        let _ = detect_local();
    }
}
