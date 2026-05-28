//! Smoke test: drive a few macros through the global recorder and assert
//! the captured `OwnedEvent` stream matches.
//!
//! This is the addendum's "Recorder unit test" verification step in skeleton
//! form — once the engine lands, the same harness drives a fixture AT+CSQ
//! response through `engine::session` and asserts the metric/log shape.

#![cfg(feature = "testing")]

extern crate alloc;

use cellctl::observe::event::{Level, MetricKind, Unit};
use cellctl::observe::owned::OwnedEvent;
use cellctl::observe::testing::Recorder;
use cellctl::{log_info, metric_gauge};

#[test]
fn macros_emit_through_global_recorder() {
    static REC: Recorder = Recorder::new();
    cellctl::observe::set_global(&REC);

    let port = "2-1.1";
    let op = "Plus";
    let rssi: i64 = -73;

    log_info!(target: "engine::session", "AT response in {}ms", 12u64;
              port = port, cmd = "AT+CSQ");
    metric_gauge!("csq.rssi_dbm", rssi, unit = Dbm; port = port, operator = op);

    let events = REC.drain();
    assert_eq!(events.len(), 2, "expected one log + one metric");

    match &events[0] {
        OwnedEvent::Log(l) => {
            assert_eq!(l.level, Level::Info);
            assert_eq!(l.target, "engine::session");
            assert!(l.message.contains("AT response in 12ms"));
            assert_eq!(l.fields.len(), 2);
            assert_eq!(l.fields[0].key, "port");
            assert_eq!(l.fields[1].key, "cmd");
        }
        other => panic!("expected log, got {other:?}"),
    }

    match &events[1] {
        OwnedEvent::Metric(m) => {
            assert_eq!(m.name, "csq.rssi_dbm");
            assert_eq!(m.kind, MetricKind::Gauge);
            assert_eq!(m.unit, Unit::Dbm);
            assert_eq!(m.tags.len(), 2);
            assert_eq!(m.tags[0].key, "port");
            assert_eq!(m.tags[0].value, "2-1.1");
        }
        other => panic!("expected metric, got {other:?}"),
    }
}
