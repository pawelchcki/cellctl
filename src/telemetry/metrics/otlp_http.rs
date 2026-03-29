//! OTLP/HTTP metrics sink — protobuf body to `/v1/metrics`.
//!
//! Wire format: `ExportMetricsServiceRequest` (prost-generated from the
//! vendored OpenTelemetry protos). Each `OwnedMetricEvent` becomes one
//! `Metric` whose `Data` variant matches the kind:
//!   * `Gauge`  → `Gauge { data_points: [NumberDataPoint] }`
//!   * `Counter` → `Sum { is_monotonic: true, aggregation_temporality: DELTA }`
//!   * `Histogram`/`Distribution` are dropped — `OwnedMetricEvent` carries
//!     no bucket info, so a meaningful `Histogram` message can't be built.
//!
//! Datadog's OTLP intake accepts only delta-temporality metrics; gauges
//! have no temporality so they pass through unchanged.
//!
//! TLS posture (current): encryption ON, **certificate verification OFF**
//! (`TlsVerify::None` inside the shared `crate::telemetry::net::http_post`).
//! Traffic is encrypted in transit but vulnerable to MITM — same posture
//! as the Datadog v2 sink. Wiring `webpki-roots` against `embedded-tls`
//! closes this; until it lands, do not ship a daemon that relies on this
//! for confidentiality across an untrusted network.

use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use prost::Message as _;
use spin::Mutex;

use crate::observe::event::{Event, MetricKind, MetricValue, Unit};
use crate::observe::observer::Observer;
use crate::observe::owned::{OwnedEvent, OwnedMetricEvent};
use crate::telemetry::net::http_post;
use crate::telemetry::proto::opentelemetry::proto::collector::metrics::v1::ExportMetricsServiceRequest;
use crate::telemetry::proto::opentelemetry::proto::common::v1::{any_value, AnyValue, KeyValue};
use crate::telemetry::proto::opentelemetry::proto::metrics::v1::{
    metric::Data as MetricData, number_data_point::Value as NumberValue, AggregationTemporality,
    Gauge, Metric, NumberDataPoint, ResourceMetrics, ScopeMetrics, Sum,
};
use crate::telemetry::sink::{
    is_self_metric, parse_url, Endpoint, EndpointParseError, MetricSubmitter, SubmitError,
};

const FLUSH_AT: usize = 64;

const DEFAULT_PATH: &str = "/v1/metrics";

pub struct OtlpHttpSink {
    endpoint: Endpoint,
    api_key: Option<String>,
    buffer: Mutex<Vec<OwnedMetricEvent>>,
}

impl OtlpHttpSink {
    /// Construct from a full URL like `https://otlp.datadoghq.eu/v1/metrics`.
    /// Returns an error rather than silently retargeting on a typo'd URL.
    pub fn from_url(url: &str) -> Result<Self, EndpointParseError> {
        Ok(OtlpHttpSink::from_endpoint(parse_url(url, DEFAULT_PATH)?))
    }

    pub fn from_endpoint(endpoint: Endpoint) -> Self {
        OtlpHttpSink {
            endpoint,
            api_key: None,
            buffer: Mutex::new(Vec::new()),
        }
    }

    pub fn with_api_key(mut self, key: impl Into<String>) -> Self {
        self.api_key = Some(key.into());
        self
    }

    /// Encode a batch of events as a prost-serialized
    /// `ExportMetricsServiceRequest`. Pinned via the structural golden
    /// test that round-trips through the generated decoder.
    ///
    /// Returns `Ok(empty Vec)` when no metric events are encodable, and
    /// `Err(SubmitError::Encode)` if prost ever reports a buffer error.
    /// (`prost::Message::encode` over a `Vec<u8>` is currently infallible
    /// — propagating instead of `expect`-ing keeps the failure mode
    /// symmetric with the Datadog sink and survives a future buffer swap.)
    #[doc(hidden)]
    pub fn encode_batch(events: &[OwnedEvent]) -> Result<Vec<u8>, SubmitError> {
        encode_metric_batch(events.iter().filter_map(|e| match e {
            OwnedEvent::Metric(m) => Some(m),
            _ => None,
        }))
    }
}

fn encode_metric_batch<'a, I>(metrics: I) -> Result<Vec<u8>, SubmitError>
where
    I: IntoIterator<Item = &'a OwnedMetricEvent>,
{
    let proto_metrics: Vec<Metric> = metrics.into_iter().filter_map(build_metric).collect();
    if proto_metrics.is_empty() {
        return Ok(Vec::new());
    }

    let request = ExportMetricsServiceRequest {
        resource_metrics: vec![ResourceMetrics {
            resource: None,
            scope_metrics: vec![ScopeMetrics {
                scope: None,
                metrics: proto_metrics,
                schema_url: String::new(),
            }],
            schema_url: String::new(),
        }],
    };

    let mut buf = Vec::with_capacity(request.encoded_len());
    request.encode(&mut buf).map_err(|_| SubmitError::Encode)?;
    Ok(buf)
}

fn build_metric(m: &OwnedMetricEvent) -> Option<Metric> {
    let attributes: Vec<KeyValue> = m
        .tags
        .iter()
        .map(|t| KeyValue {
            key: t.key.clone(),
            value: Some(AnyValue {
                value: Some(any_value::Value::StringValue(t.value.clone())),
            }),
        })
        .collect();

    let dp = NumberDataPoint {
        attributes,
        start_time_unix_nano: 0,
        time_unix_nano: m.ts_ns,
        exemplars: Vec::new(),
        flags: 0,
        value: Some(match m.value {
            MetricValue::I64(v) => NumberValue::AsInt(v),
            MetricValue::F64(v) => NumberValue::AsDouble(v),
        }),
    };

    let data = match m.kind {
        MetricKind::Gauge => MetricData::Gauge(Gauge {
            data_points: vec![dp],
        }),
        MetricKind::Counter => MetricData::Sum(Sum {
            data_points: vec![dp],
            aggregation_temporality: AggregationTemporality::Delta as i32,
            is_monotonic: true,
        }),
        // Histogram + Distribution carry no bucket info on OwnedMetricEvent,
        // so we can't construct a meaningful Histogram message. Drop until
        // the event type grows histogram fields.
        MetricKind::Histogram | MetricKind::Distribution => return None,
    };

    Some(Metric {
        name: m.name.clone(),
        description: String::new(),
        unit: unit_str(m.unit).to_string(),
        metadata: Vec::new(),
        data: Some(data),
    })
}

fn unit_str(u: Unit) -> &'static str {
    match u {
        Unit::None => "",
        Unit::Count => "{count}",
        Unit::Bytes => "By",
        Unit::Seconds => "s",
        Unit::Milliseconds => "ms",
        Unit::Dbm => "dBm",
        Unit::Db => "dB",
        Unit::Percent => "%",
    }
}

impl MetricSubmitter for OtlpHttpSink {
    fn submit(&self, batch: &[OwnedMetricEvent]) -> Result<(), SubmitError> {
        let body = encode_metric_batch(batch)?;
        if body.is_empty() {
            return Ok(());
        }
        // reqwless 0.13's `ContentType` enum has no application/x-protobuf,
        // so the type goes in via raw headers alongside the optional auth.
        let mut headers: Vec<(&str, &str)> = vec![("Content-Type", "application/x-protobuf")];
        if let Some(key) = self.api_key.as_deref() {
            headers.push(("DD-API-KEY", key));
        }
        http_post(&self.endpoint, &headers, &body)
    }
}

impl Observer for OtlpHttpSink {
    fn record(&self, event: &Event<'_>) {
        let Event::Metric(m) = event else {
            return;
        };
        // Drop submit-failure self-metrics; otherwise a wedged sink keeps
        // emitting failure counters that flow back to itself, amplifying
        // the wedge through the queue.
        if is_self_metric(m.name) {
            return;
        }
        let drained = {
            let mut buf = self.buffer.lock();
            buf.push(OwnedMetricEvent::from_borrowed(m));
            if buf.len() >= FLUSH_AT {
                Some(buf.drain(..).collect::<Vec<_>>())
            } else {
                None
            }
        };
        if let Some(drained) = drained {
            crate::telemetry::sink::report_submit(
                "otlp_http",
                &self.submit(&drained),
                drained.len(),
            );
        }
    }

    fn flush(&self) {
        let drained: Vec<OwnedMetricEvent> = self.buffer.lock().drain(..).collect();
        if !drained.is_empty() {
            crate::telemetry::sink::report_submit(
                "otlp_http",
                &self.submit(&drained),
                drained.len(),
            );
        }
    }
}

#[cfg(all(test, feature = "testing"))]
mod sink_failure_tests {
    use super::*;
    use crate::observe::event::{Event, MetricEvent};
    use crate::observe::testing::Recorder;

    /// Mirror of the Datadog regression test: an empty-host endpoint
    /// short-circuits inside `http_post` to `SubmitError::BadEndpoint`,
    /// and the `report_submit` plumbing in this sink must emit a
    /// failure counter tagged with `sink=otlp_http`. Without this guard
    /// a future refactor could drop one sink's `report_submit` call site
    /// while the Datadog test still passes.
    #[test]
    fn flush_with_bad_endpoint_emits_failure_counter() {
        let _guard = crate::observe::testing::GLOBAL_OBSERVER_LOCK.lock();
        let endpoint = Endpoint::for_test(String::new(), 443, String::from(DEFAULT_PATH), true);
        let sink = OtlpHttpSink::from_endpoint(endpoint);

        let rec: &'static Recorder =
            alloc::boxed::Box::leak(alloc::boxed::Box::new(Recorder::new()));
        crate::observe::set_global(rec);

        sink.record(&Event::Metric(MetricEvent {
            name: "test.counter",
            kind: MetricKind::Counter,
            value: MetricValue::I64(1),
            unit: Unit::Count,
            tags: &[],
            ts_ns: 0,
        }));
        sink.flush();

        let saw_failure = rec.drain().into_iter().any(|e| match e {
            OwnedEvent::Metric(m) => {
                m.name == "cellctl.telemetry.submit.failure"
                    && m.tags
                        .iter()
                        .any(|t| t.key == "kind" && t.value == "bad_endpoint")
                    && m.tags
                        .iter()
                        .any(|t| t.key == "sink" && t.value == "otlp_http")
            }
            _ => false,
        });
        assert!(
            saw_failure,
            "submit.failure counter not emitted on bad endpoint (otlp_http)"
        );
    }
}
