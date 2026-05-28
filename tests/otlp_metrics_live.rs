//! Live OTLP/HTTP POST to `otlp.${DD_SITE}/v1/metrics`. Gated on
//! `DD_API_KEY`; region selected via `DD_SITE`.
//!
//! Datadog's OTLP intake accepts only delta-temporality metrics; gauges
//! have no temporality concept so the canonical `Gauge` event passes
//! through. Counters in the encoder are tagged DELTA explicitly.

#![cfg(all(feature = "testing", feature = "advanced-telemetry-sink"))]

use std::time::{SystemTime, UNIX_EPOCH};

use cellctl::observe::event::{MetricKind, MetricValue, Unit};
use cellctl::observe::owned::{OwnedMetricEvent, OwnedTag};
use cellctl::telemetry::metrics::otlp_http::OtlpHttpSink;
use cellctl::telemetry::sink::MetricSubmitter;

fn now_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64
}

#[test]
#[ignore = "requires DD_API_KEY; hits otlp.${DD_SITE}"]
fn live_otlp_post_one_metric() {
    let key = std::env::var("DD_API_KEY").expect("set DD_API_KEY for the live test");
    let site = std::env::var("DD_SITE").expect("set DD_SITE for the live test");
    let url = format!("https://otlp.{site}/v1/metrics");
    eprintln!("endpoint: {url}");

    let sink = OtlpHttpSink::from_url(&url)
        .expect("DD_SITE produced an invalid URL")
        .with_api_key(key);

    let ts = now_ns();
    let ev = OwnedMetricEvent {
        name: "cellctl.live_test.otlp.rsrp".into(),
        kind: MetricKind::Gauge,
        value: MetricValue::I64(-95),
        unit: Unit::Dbm,
        tags: vec![
            OwnedTag {
                key: "test_run".into(),
                value: "live_otlp".into(),
            },
            OwnedTag {
                key: "ts".into(),
                value: format!("{ts}"),
            },
        ],
        ts_ns: ts,
    };

    eprintln!("posting OTLP metric ts={ts}…");
    let res = sink.submit(&[ev]);
    eprintln!("submit result: {res:?}");
    res.expect("submit failed");
}
