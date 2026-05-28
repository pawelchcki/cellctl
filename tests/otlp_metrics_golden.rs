//! Structural test for the OTLP/HTTP metrics encoder.
//!
//! Unlike the Datadog tests we don't byte-compare — protobuf field order
//! isn't a stable contract across schema/prost-version evolution and prost
//! may elide default-valued fields. Instead we decode the encoded body
//! back through the prost-generated `ExportMetricsServiceRequest` and
//! assert structure.
//!
//! Schema reference (vendored under `proto/`, tag v1.3.2):
//!   https://github.com/open-telemetry/opentelemetry-proto/blob/v1.3.2/opentelemetry/proto/collector/metrics/v1/metrics_service.proto

#![cfg(all(feature = "testing", feature = "advanced-telemetry-sink"))]

use prost::Message as _;

use cellctl::observe::event::{MetricKind, MetricValue, Unit};
use cellctl::observe::owned::{OwnedEvent, OwnedMetricEvent, OwnedTag};
use cellctl::telemetry::metrics::otlp_http::OtlpHttpSink;
use cellctl::telemetry::proto::opentelemetry::proto::collector::metrics::v1::ExportMetricsServiceRequest;
use cellctl::telemetry::proto::opentelemetry::proto::common::v1::any_value;
use cellctl::telemetry::proto::opentelemetry::proto::metrics::v1::{metric, number_data_point};

const CANONICAL_TS_NS: u64 = 1_700_000_000_000_000_000;

fn canonical_event() -> OwnedEvent {
    OwnedEvent::Metric(OwnedMetricEvent {
        name: "cellctl.modem.signal.rsrp_dbm".into(),
        kind: MetricKind::Gauge,
        value: MetricValue::I64(-95),
        unit: Unit::Dbm,
        tags: vec![OwnedTag {
            key: "band".into(),
            value: "b3".into(),
        }],
        ts_ns: CANONICAL_TS_NS,
    })
}

#[test]
fn otlp_metrics_encoder_round_trips_canonical_event() {
    let events = [canonical_event()];
    let body = OtlpHttpSink::encode_batch(&events).expect("canonical event must encode");

    assert!(!body.is_empty(), "OTLP encoder produced empty body");

    let req = ExportMetricsServiceRequest::decode(body.as_slice())
        .expect("encoded body must decode as ExportMetricsServiceRequest");

    assert_eq!(
        req.resource_metrics.len(),
        1,
        "expected one ResourceMetrics"
    );
    let rm = &req.resource_metrics[0];

    assert_eq!(rm.scope_metrics.len(), 1, "expected one ScopeMetrics");
    let sm = &rm.scope_metrics[0];

    assert_eq!(sm.metrics.len(), 1, "expected one Metric");
    let m = &sm.metrics[0];
    assert_eq!(m.name, "cellctl.modem.signal.rsrp_dbm");
    assert_eq!(m.unit, "dBm", "Unit::Dbm must serialize as 'dBm'");

    let gauge = match &m.data {
        Some(metric::Data::Gauge(g)) => g,
        other => panic!("expected Metric.data = Gauge, got {other:?}"),
    };
    assert_eq!(gauge.data_points.len(), 1);
    let dp = &gauge.data_points[0];
    assert_eq!(dp.time_unix_nano, CANONICAL_TS_NS);

    match &dp.value {
        Some(number_data_point::Value::AsInt(v)) => assert_eq!(*v, -95),
        other => panic!("expected NumberDataPoint.value = AsInt(-95), got {other:?}"),
    }

    assert_eq!(dp.attributes.len(), 1, "expected one attribute (band)");
    let attr = &dp.attributes[0];
    assert_eq!(attr.key, "band");
    match attr.value.as_ref().and_then(|v| v.value.as_ref()) {
        Some(any_value::Value::StringValue(s)) => assert_eq!(s, "b3"),
        other => panic!("expected band attribute = StringValue('b3'), got {other:?}"),
    }
}
