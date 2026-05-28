//! Golden-byte test for the Datadog v2 metrics encoder.
//!
//! Pins the exact JSON body we POST to `/api/v2/series` for one canonical
//! `OwnedMetricEvent`. Wrapped in `#[should_panic(expected = "M4")]` until
//! the encoder lands; at that point the panic stops, the ratchet trips,
//! and the implementer must drop the attribute so byte equality engages.
//!
//! API reference: https://docs.datadoghq.com/api/latest/metrics/#submit-metrics
//! Type enum (Datadog `MetricIntakeType`):
//!   - `MetricKind::Counter` → 1 (count)
//!   - `MetricKind::Gauge` → 3 (gauge)
//!   - `MetricKind::Histogram` → unsupported by /api/v2/series; encoder
//!     must skip or surface an error (decision deferred to M4 — pin in
//!     this comment when chosen)
//!   - `MetricKind::Distribution` → submitted via /api/v2/distribution_points,
//!     not /api/v2/series; this encoder must not silently coerce them
//!   - 2 (rate) is not currently produced by any source variant
//!
//! Unit:      encoder maps `Unit::Dbm`→"dBm", etc.
//! Timestamp: ts_ns / 1_000_000_000 (Datadog wants whole seconds for v2 series)
//!
//! If any mapping changes, regenerate `tests/fixtures/datadog_metrics_v2_v1.json`
//! in the same PR.

#![cfg(all(feature = "testing", feature = "advanced-telemetry-sink"))]

use cellctl::observe::event::{MetricKind, MetricValue, Unit};
use cellctl::observe::owned::{OwnedEvent, OwnedMetricEvent, OwnedTag};
use cellctl::telemetry::metrics::datadog_v2::DatadogV2Sink;

fn canonical_event() -> OwnedEvent {
    OwnedEvent::Metric(OwnedMetricEvent {
        name: "cellctl.modem.signal.rsrp_dbm".into(),
        kind: MetricKind::Gauge,
        value: MetricValue::I64(-95),
        unit: Unit::Dbm,
        tags: vec![
            OwnedTag {
                key: "band".into(),
                value: "b3".into(),
            },
            OwnedTag {
                key: "cell".into(),
                value: "1234".into(),
            },
        ],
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
fn datadog_metrics_v2_encoder_matches_v1_golden() {
    let events = [canonical_event()];
    let body = DatadogV2Sink::encode_batch(&events).expect("canonical event must encode");

    let expected = strip_eol(include_bytes!("fixtures/datadog_metrics_v2_v1.json"));

    assert_eq!(
        body.as_slice(),
        expected,
        "Datadog v2 metrics wire format drifted. \
         If intentional, regenerate tests/fixtures/datadog_metrics_v2_v1.json in the same PR.\n\
         got:      {}\n\
         expected: {}",
        String::from_utf8_lossy(&body),
        String::from_utf8_lossy(expected),
    );
}
