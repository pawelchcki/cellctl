//! Drives `collector::sweep::run_one` against a `MockTransport` with canned
//! responses for the parity-set commands and asserts that the captured
//! metric stream carries the expected names + tag schema. This is the
//! "byte-for-byte parity with the shell collector" check; values are not
//! compared, but metric names and tag *keys* must match the dashboard's
//! existing query shape.

#![cfg(feature = "testing")]

extern crate alloc;

use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;

use spin::Mutex;

use cellctl::collector::pdp::PdpContext;
use cellctl::collector::serving_cell::ServingCell;
use cellctl::collector::sweep::{run_one, SweepConfig};
use cellctl::engine::session::{test_clock, Session};
use cellctl::engine::transport::{Transport, TransportError};
use cellctl::observe::owned::OwnedEvent;
use cellctl::observe::testing::{Recorder, GLOBAL_OBSERVER_LOCK};

struct CannedTransport {
    canned: VecDeque<Vec<u8>>,
}

impl CannedTransport {
    fn new(canned: &[&[u8]]) -> Self {
        Self {
            canned: canned.iter().map(|b| b.to_vec()).collect(),
        }
    }
}

impl Transport for CannedTransport {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, TransportError> {
        match self.canned.front_mut() {
            None => Err(TransportError::WouldBlock),
            Some(next) => {
                let n = core::cmp::min(buf.len(), next.len());
                buf[..n].copy_from_slice(&next[..n]);
                next.drain(..n);
                if next.is_empty() {
                    self.canned.pop_front();
                }
                Ok(n)
            }
        }
    }
    fn write_all(&mut self, _: &[u8]) -> Result<(), TransportError> {
        Ok(())
    }
}

fn metric_names(events: &[OwnedEvent]) -> Vec<&str> {
    events
        .iter()
        .filter_map(|e| match e {
            OwnedEvent::Metric(m) => Some(m.name.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn parity_set_emits_dashboard_schema() {
    let _g = GLOBAL_OBSERVER_LOCK.lock();
    let _clock_g = test_clock::TEST_CLOCK_LOCK.lock();
    static REC: Recorder = Recorder::new();
    let _ = REC.drain();
    cellctl::observe::set_global(&REC);
    test_clock::set_ns(0);

    // Order must match the sweep's dispatch order:
    //   CSQ, CEREG?, COPS?, CESQ, CSCON?, CGACT?, CPMS?, ETHERMAL?
    let t = CannedTransport::new(&[
        b"\r\n+CSQ: 23,99\r\nOK\r\n",
        b"\r\n+CEREG: 2,1,\"01A4\",\"00B7C901\",7\r\nOK\r\n",
        b"\r\n+COPS: 0,0,\"T-Mobile\",7\r\nOK\r\n",
        b"\r\n+CESQ: 99,99,255,255,15,80\r\nOK\r\n",
        b"\r\n+CSCON: 1,1\r\nOK\r\n",
        b"\r\n+CGACT: 1,1\r\n+CGACT: 2,0\r\nOK\r\n",
        b"\r\n+CPMS: 0,30,0,30,0,30\r\nOK\r\n",
        b"\r\n+ETHERMAL: 0,42\r\nOK\r\n",
    ]);

    let mut session = Session::new(t);
    let mut cell = ServingCell::default();
    let cfg = SweepConfig {
        host: "router-1".into(),
        modem: "modem_plus".into(),
        proto_iface: Arc::new(Mutex::new(Some("wwan0".into()))),
        pending_plane: Arc::new(Mutex::new(None)),
        extras: false,
    };

    run_one(&cfg, &mut session, &mut cell, None, 0, None);

    let events = REC.drain();
    let names = metric_names(&events);

    // End-to-end check: each parity-set name actually flows through
    // run_one() and reaches the recorder for this canned input.
    for required in [
        "cellctl.modem.signal.rssi_csq_index",
        "cellctl.modem.signal.rssi_dbm",
        "cellctl.modem.signal.ber",
        "cellctl.modem.signal.rsrp_dbm",
        "cellctl.modem.signal.rsrq_db",
        "cellctl.modem.network.registered",
        "cellctl.modem.network.rrc_state",
        "cellctl.modem.bearer.pdp_active",
        "cellctl.modem.sms.inbox_used",
        "cellctl.modem.sms.inbox_capacity",
        "cellctl.modem.thermal.temperature_c",
    ] {
        assert!(
            names.contains(&required),
            "missing metric {required}; have {names:?}"
        );
    }

    // Tower cache must have absorbed CEREG + COPS so subsequent metrics tag
    // with operator/plmn/tac/cell_id/act on the same tick.
    assert_eq!(cell.tac(), Some(0x01A4));
    assert_eq!(cell.cell_id(), Some(0x00B7C901));
    assert_eq!(cell.act(), Some(7));
    assert_eq!(cell.operator(), Some("T-Mobile"));

    // Tag-key contract: dashboard queries depend on the parity tag schema
    // appearing on every metric, and on optional tags being dropped when
    // their value is empty. Pick a representative event (rsrp_dbm) and
    // assert key/value pairs match the populated serving-cell cache. plmn stays
    // empty here because COPS was answered with format 0 (long alpha) —
    // that case must omit the plmn tag rather than emit it as "".
    let rsrp = events
        .iter()
        .find_map(|e| match e {
            OwnedEvent::Metric(m) if m.name == "cellctl.modem.signal.rsrp_dbm" => Some(m),
            _ => None,
        })
        .expect("rsrp_dbm metric should have been emitted");
    let keys: Vec<&str> = rsrp.tags.iter().map(|t| t.key.as_str()).collect();
    for k in [
        "host", "modem", "netdev", "operator", "act", "tac", "cell_id",
    ] {
        assert!(keys.contains(&k), "missing tag {k}; have {keys:?}");
    }
    assert!(
        !keys.contains(&"plmn"),
        "plmn must be omitted when COPS yields no numeric value; have {keys:?}",
    );
    let by_key = |k: &str| -> &str {
        rsrp.tags
            .iter()
            .find(|t| t.key == k)
            .map(|t| t.value.as_str())
            .unwrap_or("")
    };
    assert_eq!(by_key("host"), "router-1");
    assert_eq!(by_key("modem"), "modem_plus");
    assert_eq!(by_key("netdev"), "wwan0");
    assert_eq!(by_key("operator"), "T-Mobile");
    assert_eq!(by_key("act"), "7");
    assert_eq!(by_key("tac"), "1a4");
    assert_eq!(by_key("cell_id"), "b7c901");
}

#[test]
fn empty_serving_cell_omits_optional_tags() {
    // The contract is "optional tag is dropped when its value is empty" so
    // dashboards don't see ghost-tags carrying the empty string. Drive the
    // sweep against a CEREG/COPS pair that yields no operator/tac/etc.
    let _g = GLOBAL_OBSERVER_LOCK.lock();
    let _clock_g = test_clock::TEST_CLOCK_LOCK.lock();
    static REC: Recorder = Recorder::new();
    let _ = REC.drain();
    cellctl::observe::set_global(&REC);
    test_clock::set_ns(0);

    let t = CannedTransport::new(&[
        b"\r\n+CSQ: 23,99\r\nOK\r\n",
        b"\r\n+CEREG: 2,2,\"\",\"\",7\r\nOK\r\n",
        b"\r\n+COPS: 0\r\nOK\r\n",
        b"\r\n+CESQ: 99,99,255,255,15,80\r\nOK\r\n",
        b"\r\n+CSCON: 1,0\r\nOK\r\n",
        b"\r\n+CGACT: 1,0\r\nOK\r\n",
        b"\r\n+CPMS: 0,30,0,30,0,30\r\nOK\r\n",
        b"\r\n+ETHERMAL: 0,38\r\nOK\r\n",
    ]);
    let mut session = Session::new(t);
    let mut cell = ServingCell::default();
    let cfg = SweepConfig {
        host: "router-1".into(),
        modem: "modem_plus".into(),
        proto_iface: Arc::new(Mutex::new(Some("wwan0".into()))),
        pending_plane: Arc::new(Mutex::new(None)),
        extras: false,
    };
    run_one(&cfg, &mut session, &mut cell, None, 0, None);

    let events = REC.drain();
    let rsrp = events
        .iter()
        .find_map(|e| match e {
            OwnedEvent::Metric(m) if m.name == "cellctl.modem.signal.rsrp_dbm" => Some(m),
            _ => None,
        })
        .expect("rsrp_dbm metric should have been emitted");
    let keys: Vec<&str> = rsrp.tags.iter().map(|t| t.key.as_str()).collect();
    for k in ["host", "modem", "netdev"] {
        assert!(keys.contains(&k), "missing required tag {k}; have {keys:?}");
    }
    for k in ["operator", "plmn", "tac", "cell_id"] {
        assert!(
            !keys.contains(&k),
            "tag {k} should be dropped when empty; have {keys:?}"
        );
    }
    // act ends up populated (CEREG reports a=7 even when unregistered), so
    // it should be present.
    assert!(keys.contains(&"act"));
}

#[test]
fn unregistered_preserves_cached_tac_ci_in_subsequent_tick() {
    let _g = GLOBAL_OBSERVER_LOCK.lock();
    let _clock_g = test_clock::TEST_CLOCK_LOCK.lock();
    static REC: Recorder = Recorder::new();
    let _ = REC.drain();
    cellctl::observe::set_global(&REC);
    test_clock::set_ns(0);

    let mut cell = ServingCell::restore(
        Some("T-Mobile".into()),
        Some(at_codec::plmn::Plmn::from_numeric(b"26002").unwrap()),
        Some(7),
        Some(0x01A4),
        Some(0xB7C901),
    );

    // Tick where CEREG reports unregistered (stat=2) — TAC/CI in the cache
    // must survive so the metrics still tag with the last good cell.
    let t = CannedTransport::new(&[
        b"\r\n+CSQ: 0,0\r\nOK\r\n",
        b"\r\n+CEREG: 2,2,\"\",\"\",7\r\nOK\r\n",
        b"\r\n+COPS: 0\r\nOK\r\n",
        b"\r\n+CESQ: 99,99,255,255,255,255\r\nOK\r\n",
        b"\r\n+CSCON: 1,0\r\nOK\r\n",
        b"\r\n+CGACT: 1,0\r\nOK\r\n",
        b"\r\n+CPMS: 0,30,0,30,0,30\r\nOK\r\n",
        b"\r\n+ETHERMAL: 0,38\r\nOK\r\n",
    ]);
    let mut session = Session::new(t);
    let cfg = SweepConfig {
        host: "router-1".into(),
        modem: "modem_plus".into(),
        proto_iface: Arc::new(Mutex::new(Some("wwan0".into()))),
        pending_plane: Arc::new(Mutex::new(None)),
        extras: false,
    };
    run_one(&cfg, &mut session, &mut cell, None, 0, None);

    // TAC/CI must remain after the unregistered tick.
    assert_eq!(cell.tac(), Some(0x01A4));
    assert_eq!(cell.cell_id(), Some(0xB7C901));

    // The registered gauge should be 0 in the captured stream.
    let events = REC.drain();
    let registered = events.iter().find_map(|e| match e {
        OwnedEvent::Metric(m) if m.name == "cellctl.modem.network.registered" => Some(m.value),
        _ => None,
    });
    use cellctl::observe::event::MetricValue;
    assert!(matches!(registered, Some(MetricValue::I64(0))));
}

#[test]
fn extras_emits_additional_metrics() {
    let _g = GLOBAL_OBSERVER_LOCK.lock();
    let _clock_g = test_clock::TEST_CLOCK_LOCK.lock();
    static REC: Recorder = Recorder::new();
    let _ = REC.drain();
    cellctl::observe::set_global(&REC);
    test_clock::set_ns(0);

    let t = CannedTransport::new(&[
        // Parity set
        b"\r\n+CSQ: 23,99\r\nOK\r\n",
        b"\r\n+CEREG: 2,1,\"01A4\",\"00B7C901\",7\r\nOK\r\n",
        b"\r\n+COPS: 0,0,\"T-Mobile\",7\r\nOK\r\n",
        b"\r\n+CESQ: 99,99,255,255,15,80\r\nOK\r\n",
        b"\r\n+CSCON: 1,1\r\nOK\r\n",
        b"\r\n+CGACT: 1,1\r\nOK\r\n",
        b"\r\n+CPMS: 0,30,0,30,0,30\r\nOK\r\n",
        b"\r\n+ETHERMAL: 0,42\r\nOK\r\n",
        // Extras
        b"\r\n+CEER: 17,\"USIM removed\"\r\nOK\r\n",
        b"\r\n+ECAINFO: 1,100,50,0,0,0\r\nOK\r\n",
        b"\r\n+EREJINFO: 0\r\nOK\r\n",
        b"\r\n+EDMFAPP: 6,4,7,2,1\r\nOK\r\n",
        b"\r\n+EDMFAPP: 6,6,11,-90,-92,-95,-99,-110,-115,-120,-130\r\nOK\r\n",
        b"\r\n+ELATENCY: 1,200,42\r\nOK\r\n",
    ]);

    let mut session = Session::new(t);
    let mut cell = ServingCell::default();
    let cfg = SweepConfig {
        host: "router-1".into(),
        modem: "modem_plus".into(),
        proto_iface: Arc::new(Mutex::new(Some("wwan0".into()))),
        pending_plane: Arc::new(Mutex::new(None)),
        extras: true,
    };
    run_one(&cfg, &mut session, &mut cell, None, 0, None);

    let events = REC.drain();
    let names = metric_names(&events);

    // Extras-set integration check. Tag-faceted families
    // (`cell_bandwidth`, `endc_carriers`, `signal.rx_dbm`) are emitted
    // multiple times per tick under one base name, so a presence check
    // covers them. The exact tag values are exercised in the dedicated
    // `extras_tags_*` cases below.
    for required in [
        "cellctl.modem.error.last_code",
        "cellctl.modem.error.reject_code",
        "cellctl.modem.bearer.ca_active",
        "cellctl.modem.bearer.cell_bandwidth",
        "cellctl.modem.bearer.endc_carriers",
        "cellctl.modem.signal.rx_dbm",
        "cellctl.modem.latency.current_ms",
    ] {
        assert!(
            names.contains(&required),
            "missing extras metric {required}; have {names:?}"
        );
    }

    // Verify the tag-facet contract: the `cell_bandwidth` family must
    // emit one event per CC role (pcell + scell1..4 = 5 events) and
    // `endc_carriers` one per RAT (lte + nr = 2 events). The
    // `signal.rx_dbm` family covers 4 LTE antennas + 4 NR antennas (the
    // canned EDMFAPP=6,6 above carries an NR section).
    let collect_tags = |name: &str| -> Vec<Vec<(String, String)>> {
        events
            .iter()
            .filter_map(|e| match e {
                OwnedEvent::Metric(m) if m.name == name => Some(
                    m.tags
                        .iter()
                        .map(|t| (t.key.clone(), t.value.clone()))
                        .collect(),
                ),
                _ => None,
            })
            .collect()
    };
    let cell_bw = collect_tags("cellctl.modem.bearer.cell_bandwidth");
    let roles: Vec<String> = cell_bw
        .iter()
        .filter_map(|tags| {
            tags.iter()
                .find(|(k, _)| k == "role")
                .map(|(_, v)| v.clone())
        })
        .collect();
    assert!(roles.contains(&"pcell".to_string()));
    assert!(roles.contains(&"scell1".to_string()));
    assert!(roles.contains(&"scell4".to_string()));

    let endc = collect_tags("cellctl.modem.bearer.endc_carriers");
    let rats: Vec<String> = endc
        .iter()
        .filter_map(|tags| {
            tags.iter()
                .find(|(k, _)| k == "rat")
                .map(|(_, v)| v.clone())
        })
        .collect();
    assert!(rats.contains(&"lte".to_string()));
    assert!(rats.contains(&"nr".to_string()));

    let rx_dbm = collect_tags("cellctl.modem.signal.rx_dbm");
    let lte_ants: Vec<String> = rx_dbm
        .iter()
        .filter(|tags| tags.iter().any(|(k, v)| k == "rat" && v == "lte"))
        .filter_map(|tags| {
            tags.iter()
                .find(|(k, _)| k == "antenna")
                .map(|(_, v)| v.clone())
        })
        .collect();
    assert_eq!(
        lte_ants.len(),
        4,
        "expected 4 LTE antennas; got {lte_ants:?}"
    );
    let nr_ants: Vec<String> = rx_dbm
        .iter()
        .filter(|tags| tags.iter().any(|(k, v)| k == "rat" && v == "nr"))
        .filter_map(|tags| {
            tags.iter()
                .find(|(k, _)| k == "antenna")
                .map(|(_, v)| v.clone())
        })
        .collect();
    assert_eq!(nr_ants.len(), 4, "expected 4 NR antennas; got {nr_ants:?}");
}

#[test]
fn ip_rotation_emits_ip_changed_metric() {
    // Two ticks: first observes 10.0.0.5; second observes 10.0.0.6 with
    // the same CID still active. Only the second tick is a rotation, so
    // exactly one `cellctl.modem.bearer.ip_changed` counter must fire.
    // The IP-plane publish to netifd is gated on `proto_iface` being
    // bound — we leave it None here so the apply short-circuits without
    // touching ubus, since the test process can't reach a live broker.
    // The on-router e2e exercises the publish path.
    let _g = GLOBAL_OBSERVER_LOCK.lock();
    let _clock_g = test_clock::TEST_CLOCK_LOCK.lock();
    static REC: Recorder = Recorder::new();
    let _ = REC.drain();
    cellctl::observe::set_global(&REC);
    test_clock::set_ns(0);

    let cfg = SweepConfig {
        host: "router-1".into(),
        modem: "modem_plus".into(),
        // No proto_attach binding: apply_cgcontrdp short-circuits before
        // dispatching CGCONTRDP, so the canned transport doesn't need a
        // CGCONTRDP slot. Mirrors the on-router case where a modem has no
        // `config interface 'mobileN' option proto 'cellctl'` block.
        proto_iface: Arc::new(Mutex::new(None)),
        pending_plane: Arc::new(Mutex::new(None)),
        extras: false,
    };

    // First tick: PDP active, address 10.0.0.5 — no prior address, so
    // this is the initial assignment, not a rotation.
    let t = CannedTransport::new(&[
        b"\r\n+CSQ: 23,99\r\nOK\r\n",
        b"\r\n+CEREG: 2,1,\"01A4\",\"00B7C901\",7\r\nOK\r\n",
        b"\r\n+COPS: 0,0,\"T-Mobile\",7\r\nOK\r\n",
        b"\r\n+CESQ: 99,99,255,255,15,80\r\nOK\r\n",
        b"\r\n+CSCON: 1,1\r\nOK\r\n",
        b"\r\n+CGACT: 1,1\r\nOK\r\n",
        b"\r\n+CGPADDR: 1,\"10.0.0.5\"\r\nOK\r\n",
        b"\r\n+CPMS: 0,30,0,30,0,30\r\nOK\r\n",
        b"\r\n+ETHERMAL: 0,42\r\nOK\r\n",
    ]);
    let mut session = Session::new(t);
    let mut cell = ServingCell::default();
    let mut pdp = PdpContext::new(1);
    run_one(&cfg, &mut session, &mut cell, Some(&mut pdp), 0, None);
    let initial_events = REC.drain();
    let initial_rotations = initial_events
        .iter()
        .filter(
            |e| matches!(e, OwnedEvent::Metric(m) if m.name == "cellctl.modem.bearer.ip_changed"),
        )
        .count();
    assert_eq!(initial_rotations, 0, "initial CGPADDR is not a rotation");

    // Second tick: same CID active, carrier rotated to 10.0.0.6.
    let t = CannedTransport::new(&[
        b"\r\n+CSQ: 23,99\r\nOK\r\n",
        b"\r\n+CEREG: 2,1,\"01A4\",\"00B7C901\",7\r\nOK\r\n",
        b"\r\n+COPS: 0,0,\"T-Mobile\",7\r\nOK\r\n",
        b"\r\n+CESQ: 99,99,255,255,15,80\r\nOK\r\n",
        b"\r\n+CSCON: 1,1\r\nOK\r\n",
        b"\r\n+CGACT: 1,1\r\nOK\r\n",
        b"\r\n+CGPADDR: 1,\"10.0.0.6\"\r\nOK\r\n",
        b"\r\n+CPMS: 0,30,0,30,0,30\r\nOK\r\n",
        b"\r\n+ETHERMAL: 0,42\r\nOK\r\n",
    ]);
    let mut session = Session::new(t);
    run_one(&cfg, &mut session, &mut cell, Some(&mut pdp), 1_000, None);
    let events = REC.drain();
    let rotations = events
        .iter()
        .filter(
            |e| matches!(e, OwnedEvent::Metric(m) if m.name == "cellctl.modem.bearer.ip_changed"),
        )
        .count();
    assert_eq!(rotations, 1, "rotation must emit exactly one ip_changed");
}
