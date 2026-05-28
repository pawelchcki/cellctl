//! Golden-byte test for the Datadog Logs HTTP encoder.
//!
//! Pins the exact JSON body we POST to `/api/v2/logs` for canonical
//! `OwnedLogEvent` inputs. The test is wrapped in a
//! `#[should_panic(expected = "M4")]` ratchet today: the stub encoder
//! panics, the test passes on the panic, and once M4 implements
//! `encode_batch` the panic stops — failing `#[should_panic]` and forcing
//! the implementer to remove it. At that point byte equality engages and
//! locks the wire format to the committed fixtures.
//!
//! API reference: https://docs.datadoghq.com/api/latest/logs/#send-logs
//! Field semantics — the encoder must produce these in exactly this order
//! with no insignificant whitespace, since the assertion is byte equality:
//!   - `ddsource`  → constant "cellctl"
//!   - `ddtags`    → "target:<event.target>" (single tag for now; multi-tag
//!     formatting deferred to a later PR)
//!   - `hostname`  → from CLI flag (test fixtures use "cellctl-test")
//!   - `service`   → constant "cellctl"
//!   - `status`    → lowercased Level
//!   - `message`   → event.message, JSON-string-escaped
//!   - `timestamp` → ts_ns / 1_000_000 (Datadog wants ms)
//!   - then each Field as a top-level attribute, preserving insertion order
//!
//! If you change any of those choices, regenerate the fixtures in the same PR.

#![cfg(all(feature = "testing", feature = "advanced-telemetry-sink"))]

use cellctl::observe::event::Level;
use cellctl::observe::owned::{OwnedEvent, OwnedField, OwnedFieldValue, OwnedLogEvent};
use cellctl::telemetry::log::datadog::DatadogLogsSink;

fn canonical_event() -> OwnedEvent {
    OwnedEvent::Log(OwnedLogEvent {
        level: Level::Info,
        target: "cellctl.engine.session".into(),
        message: "AT command sent".into(),
        fields: vec![
            OwnedField {
                key: "command".into(),
                value: OwnedFieldValue::Str("AT+CSQ".into()),
            },
            OwnedField {
                key: "attempt".into(),
                value: OwnedFieldValue::I64(1),
            },
        ],
        ts_ns: 1_700_000_000_000_000_000,
    })
}

// Pins JSON-string-escape behavior: CRLF, embedded quote, backslash, and a
// non-ASCII char must all round-trip into the body exactly as the fixture
// records. Custom `write!`-based encoders that forget escaping pass the
// canonical fixture and corrupt this one.
fn escapes_event() -> OwnedEvent {
    OwnedEvent::Log(OwnedLogEvent {
        level: Level::Warn,
        target: "cellctl.at.parse".into(),
        message: "got CRLF\r\n and \"quoted\\reply\" — café".into(),
        fields: vec![OwnedField {
            key: "raw".into(),
            value: OwnedFieldValue::Str("AT+CGSN: \"350\"\r\n".into()),
        }],
        ts_ns: 1_700_000_000_000_000_000,
    })
}

fn strip_eol(bytes: &[u8]) -> &[u8] {
    bytes
        .strip_suffix(b"\r\n")
        .or_else(|| bytes.strip_suffix(b"\n"))
        .expect("fixture must end in LF; .gitattributes pins eol=lf for tests/fixtures/*.json")
}

#[test]
#[should_panic(expected = "M4")]
fn datadog_logs_encoder_matches_v1_golden() {
    let events = [canonical_event()];
    let body = DatadogLogsSink::encode_batch(&events);

    let expected = strip_eol(include_bytes!("fixtures/datadog_logs_v1.json"));

    assert_eq!(
        body.as_slice(),
        expected,
        "Datadog logs wire format drifted. \
         If intentional, regenerate tests/fixtures/datadog_logs_v1.json in the same PR.\n\
         got:      {}\n\
         expected: {}",
        String::from_utf8_lossy(&body),
        String::from_utf8_lossy(expected),
    );
}

#[test]
#[should_panic(expected = "M4")]
fn datadog_logs_encoder_escapes_match_v1_golden() {
    let events = [escapes_event()];
    let body = DatadogLogsSink::encode_batch(&events);

    let expected = strip_eol(include_bytes!("fixtures/datadog_logs_escapes_v1.json"));

    assert_eq!(
        body.as_slice(),
        expected,
        "Datadog logs JSON-escape behavior drifted. \
         If intentional, regenerate tests/fixtures/datadog_logs_escapes_v1.json in the same PR.\n\
         got:      {}\n\
         expected: {}",
        String::from_utf8_lossy(&body),
        String::from_utf8_lossy(expected),
    );
}
