//! Datadog v2 series intake (`POST /api/v2/series`).
//!
//! - Encoder: hand-rolled JSON with locked field order so the golden fixture
//!   stays byte-stable.
//! - Submitter: buffers events, flushes by POSTing the encoded body to the
//!   intake via `reqwless::HttpClient` over rustix-backed TCP/UDP and
//!   `embedded-tls`. Transport is gated behind `advanced-telemetry-sink`.
//!
//! TLS posture (current): encryption ON, **certificate verification OFF**
//! (`TlsVerify::None`). Traffic is encrypted in transit but vulnerable to
//! MITM. Wiring `webpki-roots` against `embedded-tls` closes this — until
//! it lands, do not ship a daemon that relies on this for confidentiality
//! across an untrusted network.
//!
//! Histogram and Distribution events are dropped — `/api/v2/series` doesn't
//! accept them. Distributions belong on `/api/v2/distribution_points`.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use serde::Serialize;
use spin::Mutex;

use crate::observe::event::{Event, MetricKind, MetricValue, Unit};
use crate::observe::observer::Observer;
use crate::observe::owned::{OwnedEvent, OwnedMetricEvent};
use crate::telemetry::net::http_post;
use crate::telemetry::sink::{
    is_self_metric, parse_url, Endpoint, EndpointParseError, MetricSubmitter, SubmitError,
};

/// Soft cap on buffered events; reached triggers an automatic flush.
const FLUSH_AT: usize = 64;

const DEFAULT_PATH: &str = "/api/v2/series";

pub struct DatadogV2Sink {
    endpoint: Endpoint,
    api_key: Option<String>,
    buffer: Mutex<Vec<OwnedMetricEvent>>,
}

impl DatadogV2Sink {
    /// Construct from a full URL like `https://api.datadoghq.com/api/v2/series`.
    /// Returns an error rather than silently retargeting on a typo'd URL —
    /// a misconfigured `DD_SITE` should surface at startup, not vanish into
    /// `api.datadoghq.com`.
    pub fn from_url(url: &str) -> Result<Self, EndpointParseError> {
        Ok(DatadogV2Sink::from_endpoint(parse_url(url, DEFAULT_PATH)?))
    }

    pub fn from_endpoint(endpoint: Endpoint) -> Self {
        DatadogV2Sink {
            endpoint,
            api_key: None,
            buffer: Mutex::new(Vec::new()),
        }
    }

    pub fn with_api_key(mut self, key: impl Into<String>) -> Self {
        self.api_key = Some(key.into());
        self
    }

    /// Encode a batch of events into the body of one POST. Field order is
    /// fixed: `metric, type, points, tags, unit` — pinned by the golden
    /// test for wire-format stability.
    ///
    /// Returns `Ok(empty Vec)` for "nothing encodable" (no metric events
    /// or all kinds dropped), and `Err(SubmitError::Encode)` on encoder
    /// failure (e.g. non-finite f64). Callers must distinguish the two:
    /// an empty body is a no-op, an `Err` is a dropped batch.
    #[doc(hidden)]
    pub fn encode_batch(events: &[OwnedEvent]) -> Result<Vec<u8>, SubmitError> {
        encode_metric_batch(events.iter().filter_map(|e| match e {
            OwnedEvent::Metric(m) => Some(m),
            _ => None,
        }))
    }
}

// JSON output order — re-ordering fields breaks the golden fixture.
#[derive(Serialize)]
struct Series<'a> {
    series: Vec<DdMetric<'a>>,
}

#[derive(Serialize)]
struct DdMetric<'a> {
    metric: &'a str,
    #[serde(rename = "type")]
    ty: u8,
    points: [DdPoint; 1],
    tags: Vec<String>,
    #[serde(skip_serializing_if = "str::is_empty")]
    unit: &'a str,
}

#[derive(Serialize)]
struct DdPoint {
    timestamp: u64,
    value: DdValue,
}

#[derive(Serialize)]
#[serde(untagged)]
enum DdValue {
    I(i64),
    F(f64),
}

fn encode_metric_batch<'a, I>(metrics: I) -> Result<Vec<u8>, SubmitError>
where
    I: IntoIterator<Item = &'a OwnedMetricEvent>,
{
    let mut series: Vec<DdMetric> = Vec::new();
    for m in metrics {
        let ty = match m.kind {
            MetricKind::Counter => 1u8,
            MetricKind::Gauge => 3,
            // /api/v2/series doesn't accept these; skip rather than coerce.
            MetricKind::Histogram | MetricKind::Distribution => continue,
        };
        // Reject non-finite f64 explicitly — `serde_json` (alloc-only)
        // serializes NaN/Inf as `null`, which Datadog's intake silently
        // drops. A divide-by-zero in a gauge computation would otherwise
        // vanish; surface as `Encode` so `report_submit` can flag it.
        let value = match m.value {
            MetricValue::I64(v) => DdValue::I(v),
            MetricValue::F64(v) if v.is_finite() => DdValue::F(v),
            MetricValue::F64(_) => return Err(SubmitError::Encode),
        };
        series.push(DdMetric {
            metric: &m.name,
            ty,
            points: [DdPoint {
                timestamp: m.ts_ns / 1_000_000_000,
                value,
            }],
            tags: m
                .tags
                .iter()
                .map(|t| format!("{}:{}", t.key, t.value))
                .collect(),
            unit: unit_str(m.unit),
        });
    }
    if series.is_empty() {
        return Ok(Vec::new());
    }
    serde_json::to_vec(&Series { series }).map_err(|_| SubmitError::Encode)
}

fn unit_str(u: Unit) -> &'static str {
    match u {
        Unit::None => "",
        Unit::Count => "count",
        Unit::Bytes => "byte",
        Unit::Seconds => "second",
        Unit::Milliseconds => "millisecond",
        Unit::Dbm => "dBm",
        Unit::Db => "decibel",
        Unit::Percent => "percent",
    }
}

impl MetricSubmitter for DatadogV2Sink {
    fn submit(&self, batch: &[OwnedMetricEvent]) -> Result<(), SubmitError> {
        let body = encode_metric_batch(batch.iter())?;
        if body.is_empty() {
            return Ok(());
        }
        let mut headers: Vec<(&str, &str)> = alloc::vec![("Content-Type", "application/json")];
        if let Some(key) = self.api_key.as_deref() {
            headers.push(("DD-API-KEY", key));
        }
        http_post(&self.endpoint, &headers, &body)
    }
}

impl Observer for DatadogV2Sink {
    fn record(&self, event: &Event<'_>) {
        let Event::Metric(m) = event else {
            return;
        };
        // Drop submit-failure self-metrics. Otherwise a wedged sink keeps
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
            crate::telemetry::sink::report_submit("dd_v2", &self.submit(&drained), drained.len());
        }
    }

    fn flush(&self) {
        let drained: Vec<OwnedMetricEvent> = self.buffer.lock().drain(..).collect();
        if !drained.is_empty() {
            crate::telemetry::sink::report_submit("dd_v2", &self.submit(&drained), drained.len());
        }
    }
}

#[cfg(all(test, feature = "testing"))]
mod sink_failure_tests {
    use super::*;
    use crate::observe::event::{Event, MetricEvent, MetricKind, MetricValue, Unit};
    use crate::observe::owned::OwnedEvent;
    use crate::observe::testing::Recorder;

    /// Regression guard for the "submit failures vanish silently" class of
    /// bug: a future refactor that drops `report_submit` from the sink's
    /// flush path would let this test fail to see the counter.
    ///
    /// Empty-host endpoint short-circuits inside `http_post` to
    /// `SubmitError::BadEndpoint` without touching the network.
    #[test]
    fn flush_with_bad_endpoint_emits_failure_counter() {
        let _guard = crate::observe::testing::GLOBAL_OBSERVER_LOCK.lock();
        let endpoint = Endpoint::for_test(String::new(), 443, String::from(DEFAULT_PATH), true);
        let sink = DatadogV2Sink::from_endpoint(endpoint);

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
                    && m.tags.iter().any(|t| t.key == "sink" && t.value == "dd_v2")
            }
            _ => false,
        });
        assert!(
            saw_failure,
            "submit.failure counter not emitted on bad endpoint"
        );
    }

    /// Encoder must surface non-finite gauges as `SubmitError::Encode`
    /// rather than dropping the batch silently. Pins the contract the
    /// `encode_metric_batch` doc-comment promises.
    #[test]
    fn encode_rejects_non_finite_gauge() {
        let nan_event = OwnedMetricEvent {
            name: alloc::string::String::from("test.gauge"),
            kind: MetricKind::Gauge,
            value: MetricValue::F64(f64::NAN),
            unit: Unit::None,
            tags: Vec::new(),
            ts_ns: 0,
        };
        let result = encode_metric_batch([&nan_event]);
        assert!(
            matches!(result, Err(SubmitError::Encode)),
            "expected SubmitError::Encode for NaN gauge, got {result:?}"
        );
    }
}
