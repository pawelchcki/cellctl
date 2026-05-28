//! Smoke test: a successful `Session::dispatch` emits the
//! `at.dispatch.ok` metric event with a `cmd` tag carrying the command name
//! from `CommandMeta`. Confirms the metadata-→-telemetry path is wired.

#![cfg(feature = "testing")]

extern crate alloc;

use alloc::collections::VecDeque;
use alloc::vec::Vec;

use cellctl::at::commands::csq::Csq;
use cellctl::engine::session::{test_clock, Session, OBSERVE_TELEMETRY};
use cellctl::engine::transport::{Transport, TransportError};
use cellctl::observe::event::{MetricKind, MetricValue};
use cellctl::observe::owned::OwnedEvent;
use cellctl::observe::testing::Recorder;

struct MockTransport(VecDeque<Vec<u8>>);

impl Transport for MockTransport {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, TransportError> {
        let next = self.0.front_mut().ok_or(TransportError::WouldBlock)?;
        let n = core::cmp::min(buf.len(), next.len());
        buf[..n].copy_from_slice(&next[..n]);
        next.drain(..n);
        if next.is_empty() {
            self.0.pop_front();
        }
        Ok(n)
    }
    fn write_all(&mut self, _buf: &[u8]) -> Result<(), TransportError> {
        Ok(())
    }
}

#[test]
fn dispatch_ok_emits_metric_with_cmd_tag() {
    let _g = cellctl::observe::testing::GLOBAL_OBSERVER_LOCK.lock();
    let _clock_g = test_clock::TEST_CLOCK_LOCK.lock();
    static REC: Recorder = Recorder::new();
    cellctl::observe::set_global(&REC);
    let _ = REC.drain();
    test_clock::set_ns(0);

    let mut canned = VecDeque::new();
    canned.push_back(b"\r\n+CSQ: 12,34\r\nOK\r\n".to_vec());
    let mut session = Session::with_seams(
        MockTransport(canned),
        &OBSERVE_TELEMETRY,
        &test_clock::TEST_CLOCK,
    );

    session.dispatch(&Csq).expect("Csq ok");

    let events = REC.drain();
    let dispatch_ok = events
        .iter()
        .find_map(|ev| match ev {
            OwnedEvent::Metric(m) if m.name == "at.dispatch.ok" => Some(m),
            _ => None,
        })
        .expect("at.dispatch.ok metric was not emitted");

    assert_eq!(dispatch_ok.kind, MetricKind::Counter);
    assert!(matches!(dispatch_ok.value, MetricValue::I64(1)));
    let cmd_tag = dispatch_ok
        .tags
        .iter()
        .find(|t| t.key == "cmd")
        .expect("missing cmd tag");
    assert_eq!(cmd_tag.value, "+CSQ");
}
