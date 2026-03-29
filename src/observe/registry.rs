//! Retain sink: keeps the latest counter / gauge value per metric so
//! the control surface can answer `metrics_snapshot` without reaching
//! into the upstream sinks.
//!
//! Tags are flattened into the key as `name|k1=v1,k2=v2` (sorted by
//! key). Tag keys and values must not contain `|`, `=`, or `,` — the
//! flattener does not escape, so a stray separator would alias two
//! distinct tag sets onto the same row.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use spin::Mutex;

use crate::observe::event::{Event, Metadata, MetricKind, MetricValue};
use crate::observe::observer::Observer;
use serde_json::{json, Value};

/// Variant is locked at first insert; a later sample with a different
/// (kind, encoding) is rejected and counted in `mismatches`.
enum Slot {
    Counter(i64),
    GaugeI64(i64),
    /// `value * 1000` so one int holds three decimal digits losslessly.
    GaugeMilli(i64),
}

/// Cap on distinct (name, tag-set) series; samples beyond this are
/// dropped and counted, so a high-cardinality tag value can't OOM.
const MAX_SERIES: usize = 1024;

struct Inner {
    map: BTreeMap<String, Slot>,
    /// Reused per `record()` so the hit path doesn't allocate.
    key_buf: String,
}

pub struct MetricsRegistry {
    /// `BTreeMap` (not `HashMap`) for deterministic snapshot iteration
    /// and to avoid pulling in `ahash` (~30 KiB on the cross-build);
    /// cardinality is small so O(log n) is fine.
    inner: Mutex<Inner>,
    mismatches: AtomicU64,
    dropped: AtomicU64,
}

impl Default for MetricsRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl MetricsRegistry {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Inner {
                map: BTreeMap::new(),
                key_buf: String::new(),
            }),
            mismatches: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
        }
    }

    pub fn snapshot_json(&self, now_ms: i64) -> Value {
        let g = self.inner.lock();
        let mut out: Vec<Value> = Vec::with_capacity(g.map.len());
        for (k, slot) in g.map.iter() {
            let (kind, value) = match *slot {
                Slot::Counter(v) => (MetricKind::Counter, Value::Number(v.into())),
                Slot::GaugeI64(v) => (MetricKind::Gauge, Value::Number(v.into())),
                Slot::GaugeMilli(v) => (MetricKind::Gauge, json!(v as f64 / 1000.0)),
            };
            out.push(json!({"name": k, "kind": kind.as_str(), "value": value}));
        }
        let mismatches = self.mismatches.load(Ordering::Relaxed);
        let dropped = self.dropped.load(Ordering::Relaxed);
        let mut snap = serde_json::Map::new();
        snap.insert("ts_unix_ms".into(), json!(now_ms));
        snap.insert("metrics".into(), Value::Array(out));
        if mismatches > 0 {
            snap.insert("mismatches".into(), json!(mismatches));
        }
        if dropped > 0 {
            snap.insert("dropped".into(), json!(dropped));
        }
        Value::Object(snap)
    }
}

impl Observer for MetricsRegistry {
    fn record(&self, event: &Event<'_>) {
        let Event::Metric(m) = event else { return };
        // Drop histogram/distribution and counter+F64 — neither has a
        // meaningful representation in this single-int sink.
        let incoming = match (m.kind, m.value) {
            (MetricKind::Counter, MetricValue::I64(v)) => Slot::Counter(v),
            (MetricKind::Gauge, MetricValue::I64(v)) => Slot::GaugeI64(v),
            (MetricKind::Gauge, MetricValue::F64(v)) if v.is_finite() => {
                let scaled = v * 1000.0;
                // Bound-check before the `as i64` cast: the cast saturates
                // on out-of-range f64, which would silently pin the gauge
                // at i64::MAX/MIN. Treat overflow as a bug at the metric
                // site and bump `mismatches`.
                if scaled > i64::MAX as f64 || scaled < i64::MIN as f64 {
                    self.mismatches.fetch_add(1, Ordering::Relaxed);
                    return;
                }
                Slot::GaugeMilli(scaled as i64)
            }
            _ => return,
        };
        let mut g = self.inner.lock();
        let Inner { map, key_buf } = &mut *g;
        key_buf.clear();
        write_key(key_buf, m.name, m.tags);
        if let Some(slot) = map.get_mut(key_buf.as_str()) {
            let mismatch = match (slot, incoming) {
                (Slot::Counter(acc), Slot::Counter(v)) => {
                    *acc = acc.wrapping_add(v);
                    false
                }
                (Slot::GaugeI64(cur), Slot::GaugeI64(v)) => {
                    *cur = v;
                    false
                }
                (Slot::GaugeMilli(cur), Slot::GaugeMilli(v)) => {
                    *cur = v;
                    false
                }
                _ => true,
            };
            if mismatch {
                self.mismatches.fetch_add(1, Ordering::Relaxed);
            }
        } else if map.len() >= MAX_SERIES {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        } else {
            map.insert(key_buf.clone(), incoming);
        }
    }

    fn enabled(&self, _meta: &Metadata<'_>) -> bool {
        true
    }
}

/// Tag pairs are sorted in-place into a stack array (≤8) so the hit
/// path doesn't heap-allocate. Real metric sites use ≤3 tags; the cap
/// truncates anything pathological rather than allocating. Truncation
/// would silently alias two distinct tag-sets onto the same key, so a
/// debug build trips the assert — release builds preserve the documented
/// truncate-don't-allocate behaviour.
fn write_key(out: &mut String, name: &str, tags: &[crate::observe::event::Tag<'_>]) {
    out.push_str(name);
    if tags.is_empty() {
        return;
    }
    let mut buf: [(&str, &str); 8] = [("", ""); 8];
    debug_assert!(
        tags.len() <= buf.len(),
        "MetricsRegistry: {} tags on '{}' exceeds cap of {} — would alias",
        tags.len(),
        name,
        buf.len()
    );
    let n = tags.len().min(buf.len());
    for (i, t) in tags.iter().take(n).enumerate() {
        buf[i] = (t.key, t.value.as_ref());
    }
    buf[..n].sort_by_key(|(k, _)| *k);
    out.push('|');
    for (i, (k, v)) in buf[..n].iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(k);
        out.push('=');
        out.push_str(v);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::observe::event::{MetricEvent, Tag, Unit};

    fn metric_i64<'a>(name: &'a str, kind: MetricKind, v: i64, tags: &'a [Tag<'a>]) -> Event<'a> {
        Event::Metric(MetricEvent {
            name,
            kind,
            value: MetricValue::I64(v),
            unit: Unit::None,
            tags,
            ts_ns: 0,
        })
    }

    fn metric_f64<'a>(name: &'a str, v: f64, tags: &'a [Tag<'a>]) -> Event<'a> {
        Event::Metric(MetricEvent {
            name,
            kind: MetricKind::Gauge,
            value: MetricValue::F64(v),
            unit: Unit::None,
            tags,
            ts_ns: 0,
        })
    }

    fn snap_metrics(r: &MetricsRegistry) -> Vec<Value> {
        let v = r.snapshot_json(42);
        v.get("metrics").unwrap().as_array().unwrap().clone()
    }

    fn find<'a>(metrics: &'a [Value], name: &str) -> &'a Value {
        metrics
            .iter()
            .find(|m| m.get("name").and_then(Value::as_str) == Some(name))
            .expect("metric present")
    }

    #[test]
    fn counter_accumulates() {
        let r = MetricsRegistry::new();
        r.record(&metric_i64("sms.recv.ok", MetricKind::Counter, 1, &[]));
        r.record(&metric_i64("sms.recv.ok", MetricKind::Counter, 2, &[]));
        let m = snap_metrics(&r);
        let entry = find(&m, "sms.recv.ok");
        assert_eq!(entry.get("kind").unwrap().as_str(), Some("counter"));
        assert_eq!(entry.get("value").unwrap().as_i64(), Some(3));
    }

    fn tag<'a>(key: &'a str, value: &'a str) -> Tag<'a> {
        Tag {
            key,
            value: ::alloc::borrow::Cow::Borrowed(value),
        }
    }

    #[test]
    fn tags_keyed_separately() {
        let r = MetricsRegistry::new();
        let t = [tag("stage", "decode")];
        r.record(&metric_i64("sms.recv.err", MetricKind::Counter, 1, &t));
        r.record(&metric_i64("sms.recv.err", MetricKind::Counter, 1, &[]));
        let m = snap_metrics(&r);
        assert_eq!(m.len(), 2);
    }

    #[test]
    fn tag_order_normalised() {
        let r = MetricsRegistry::new();
        let ab = [tag("a", "1"), tag("b", "2")];
        let ba = [tag("b", "2"), tag("a", "1")];
        r.record(&metric_i64("x", MetricKind::Counter, 1, &ab));
        r.record(&metric_i64("x", MetricKind::Counter, 1, &ba));
        let m = snap_metrics(&r);
        assert_eq!(m.len(), 1);
        assert_eq!(
            find(&m, "x|a=1,b=2").get("value").unwrap().as_i64(),
            Some(2)
        );
    }

    #[test]
    fn gauge_overwrites() {
        let r = MetricsRegistry::new();
        r.record(&metric_i64("modem.rsrp_dbm", MetricKind::Gauge, -90, &[]));
        r.record(&metric_i64("modem.rsrp_dbm", MetricKind::Gauge, -85, &[]));
        let m = snap_metrics(&r);
        assert_eq!(
            find(&m, "modem.rsrp_dbm").get("value").unwrap().as_i64(),
            Some(-85)
        );
    }

    #[test]
    fn f64_round_trip() {
        let r = MetricsRegistry::new();
        r.record(&metric_f64("modem.rsrp_dbm", -90.5, &[]));
        r.record(&metric_f64("modem.rsrp_dbm", -88.125, &[]));
        let m = snap_metrics(&r);
        let v = find(&m, "modem.rsrp_dbm")
            .get("value")
            .unwrap()
            .as_f64()
            .unwrap();
        assert!((v - (-88.125)).abs() < 1e-6, "got {v}");
    }

    #[test]
    fn nan_and_inf_dropped() {
        let r = MetricsRegistry::new();
        r.record(&metric_f64("g", -90.0, &[]));
        r.record(&metric_f64("g", f64::NAN, &[]));
        r.record(&metric_f64("g", f64::INFINITY, &[]));
        let m = snap_metrics(&r);
        assert_eq!(find(&m, "g").get("value").unwrap().as_f64().unwrap(), -90.0);
    }

    #[test]
    fn counter_then_f64_does_not_corrupt() {
        let r = MetricsRegistry::new();
        r.record(&metric_i64("c", MetricKind::Counter, 5, &[]));
        r.record(&Event::Metric(crate::observe::event::MetricEvent {
            name: "c",
            kind: MetricKind::Counter,
            value: MetricValue::F64(0.001),
            unit: Unit::None,
            tags: &[],
            ts_ns: 0,
        }));
        let snap = r.snapshot_json(0);
        let entry = find(snap.get("metrics").unwrap().as_array().unwrap(), "c");
        assert_eq!(entry.get("kind").unwrap().as_str(), Some("counter"));
        assert_eq!(entry.get("value").unwrap().as_i64(), Some(5));
        assert!(snap.get("mismatches").is_none());
    }

    #[test]
    fn gauge_overflow_bumps_mismatch_not_saturates() {
        let r = MetricsRegistry::new();
        r.record(&metric_f64("g", -90.0, &[]));
        r.record(&metric_f64("g", 1.0e30, &[]));
        let snap = r.snapshot_json(0);
        let entry = find(snap.get("metrics").unwrap().as_array().unwrap(), "g");
        assert_eq!(entry.get("value").unwrap().as_f64().unwrap(), -90.0);
        assert_eq!(snap.get("mismatches").unwrap().as_u64(), Some(1));
    }

    #[test]
    fn gauge_kind_flip_records_mismatch() {
        let r = MetricsRegistry::new();
        r.record(&metric_i64("g", MetricKind::Gauge, -90, &[]));
        r.record(&metric_f64("g", -85.5, &[]));
        let snap = r.snapshot_json(0);
        let entry = find(snap.get("metrics").unwrap().as_array().unwrap(), "g");
        assert_eq!(entry.get("value").unwrap().as_i64(), Some(-90));
        assert_eq!(snap.get("mismatches").unwrap().as_u64(), Some(1));
    }

    #[test]
    fn series_past_cap_drop_and_count() {
        use alloc::format;
        let r = MetricsRegistry::new();
        for i in 0..(MAX_SERIES + 5) {
            let name = format!("s{i}");
            r.record(&metric_i64(&name, MetricKind::Counter, 1, &[]));
        }
        let snap = r.snapshot_json(0);
        let metrics = snap.get("metrics").unwrap().as_array().unwrap();
        assert_eq!(metrics.len(), MAX_SERIES);
        assert_eq!(snap.get("dropped").unwrap().as_u64(), Some(5));
        // Existing series still accumulate after the cap is hit.
        r.record(&metric_i64("s0", MetricKind::Counter, 1, &[]));
        let snap2 = r.snapshot_json(0);
        let metrics2 = snap2.get("metrics").unwrap().as_array().unwrap();
        let s0 = find(metrics2, "s0");
        assert_eq!(s0.get("value").unwrap().as_i64(), Some(2));
    }
}
