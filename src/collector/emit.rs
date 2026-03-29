//! Translate one tick's typed AT responses into `metric_gauge!` calls with
//! the locked-in tag schema.
//!
//! Tag keys (always present): `host`, `modem`, `netdev`. Tower-derived tags
//! (`operator`, `plmn`, `act`, `tac`, `cell_id`) are added when the cache
//! has a value, dropped when it doesn't. Per-emission extra tags (`rat`,
//! `antenna`, `role`, `cid`) are passed at the call site for dimensions
//! that belong to a single metric family.
//!
//! Metric names follow `cellctl.modem.<domain>.<metric>` — domain is *what*
//! we're measuring (signal, network, bearer, latency, thermal, error, sms,
//! netdev), not *which AT verb produced it*. Modem identity (FM350 vs.
//! future Quectel/other Fibocom parts) is a tag, not a prefix, so the
//! metric tree does not fork per chipset.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::at::commands::cesq::{rsrp_dbm, rsrq_db_x2, rxlev_dbm, ExtendedSignalQuality};
use crate::at::commands::cgact::CgactInfo;
use crate::at::commands::csq::SignalQuality;
use crate::collector::netdev::NetdevStats;
use crate::collector::serving_cell::{sanitise_operator, ServingCell};
use crate::observe::event::{Event, MetricEvent, MetricKind, Tag, Unit};
use crate::observe::IntoMetricValue;

/// Bundle of tag values for one modem at one tick. We materialise tag values
/// up-front so each emission can borrow them. Optional tags are `None` when
/// the serving-cell cache has no value yet — they are dropped from the
/// metric's tag list rather than emitted with an empty value.
pub struct TagSet {
    pub host: String,
    pub modem: String,
    pub netdev: String,
    pub operator: Option<String>,
    pub plmn: Option<String>,
    pub act: Option<String>,
    pub tac: Option<String>,
    pub cell_id: Option<String>,
}

impl TagSet {
    pub fn new(host: &str, modem: &str, netdev: &str, cell: &ServingCell) -> Self {
        Self {
            host: host.into(),
            modem: modem.into(),
            netdev: netdev.into(),
            operator: cell.operator().map(sanitise_operator),
            plmn: cell.plmn().map(|p| format!("{p}")),
            act: cell.act().map(|a| format!("{a}")),
            tac: cell.tac().map(|t| format!("{t:x}")),
            cell_id: cell.cell_id().map(|c| format!("{c:x}")),
        }
    }

    fn optional_tags(&self) -> [(&'static str, Option<&str>); 5] {
        [
            ("operator", self.operator.as_deref()),
            ("plmn", self.plmn.as_deref()),
            ("act", self.act.as_deref()),
            ("tac", self.tac.as_deref()),
            ("cell_id", self.cell_id.as_deref()),
        ]
    }
}

/// Emit a gauge with the full tag schema. `host`/`modem`/`netdev` are always
/// present; `operator`/`plmn`/`act`/`tac`/`cell_id` are included only when
/// their serving-cell value is set. Funnelling emissions through one helper
/// prevents per-call-site drift across the parity tag schema.
pub fn emit_gauge<V: IntoMetricValue>(name: &str, value: V, unit: Unit, t: &TagSet) {
    emit_gauge_with(name, value, unit, t, &[]);
}

/// Like [`emit_gauge`] but appends per-call-site dimension tags (e.g.
/// `rat=lte`, `antenna=2`, `role=pcell`, `cid=1`). Use this for metric
/// families where the same name covers multiple variants — keeps the metric
/// tree narrow while letting dashboards facet by tag.
pub fn emit_gauge_with<V: IntoMetricValue>(
    name: &str,
    value: V,
    unit: Unit,
    t: &TagSet,
    extra: &[Tag<'_>],
) {
    let mut tags: Vec<Tag<'_>> = Vec::with_capacity(8 + extra.len());
    tags.push(Tag::borrowed("host", t.host.as_str()));
    tags.push(Tag::borrowed("modem", t.modem.as_str()));
    tags.push(Tag::borrowed("netdev", t.netdev.as_str()));
    for (key, value) in t.optional_tags() {
        if let Some(value) = value {
            tags.push(Tag::borrowed(key, value));
        }
    }
    for tag in extra {
        tags.push(Tag {
            key: tag.key,
            value: tag.value.clone(),
        });
    }
    let ev = Event::Metric(MetricEvent {
        name,
        kind: MetricKind::Gauge,
        value: value.into_metric_value(),
        unit,
        tags: &tags,
        ts_ns: crate::observe::now_ns(),
    });
    crate::observe::record(&ev);
}

pub fn emit_csq(t: &TagSet, q: &SignalQuality) {
    // CSQ rssi is a quantization index (0..=31, 99=unknown), not a unit.
    // Surface it under a name that says so; the dBm conversion ships
    // separately under the unit-suffix convention.
    emit_gauge(
        "cellctl.modem.signal.rssi_csq_index",
        q.rssi as i64,
        Unit::None,
        t,
    );
    emit_gauge("cellctl.modem.signal.ber", q.ber as i64, Unit::None, t);
    if let Some(dbm) = csq_rssi_dbm(q.rssi) {
        emit_gauge("cellctl.modem.signal.rssi_dbm", dbm as i64, Unit::Dbm, t);
    }
}

/// Convert raw CSQ rssi (0..31) to dBm. 99 = unknown, returns `None` to match
/// what the shell emitted (it carried the 99 sentinel as-is in the raw metric
/// but skipped the dBm gauge).
pub fn csq_rssi_dbm(raw: u8) -> Option<i16> {
    if raw <= 31 {
        Some(-113 + 2 * raw as i16)
    } else {
        None
    }
}

pub fn emit_cesq(t: &TagSet, q: &ExtendedSignalQuality) {
    if let Some(v) = rxlev_dbm(q.rxlev) {
        emit_gauge("cellctl.modem.signal.rxlev_dbm", v as i64, Unit::Dbm, t);
    }
    if let Some(v) = rsrp_dbm(q.rsrp) {
        emit_gauge("cellctl.modem.signal.rsrp_dbm", v as i64, Unit::Dbm, t);
    }
    if let Some(v) = rsrq_db_x2(q.rsrq) {
        // Emit as float in dB (raw is in half-dB units).
        emit_gauge(
            "cellctl.modem.signal.rsrq_db",
            (v as f64) / 2.0,
            Unit::Db,
            t,
        );
    }
}

pub fn emit_cereg_registered(t: &TagSet, registered: bool) {
    emit_gauge(
        "cellctl.modem.network.registered",
        if registered { 1i64 } else { 0i64 },
        Unit::None,
        t,
    );
}

pub fn emit_cscon(t: &TagSet, state: u8) {
    // CSCON returns a small integer state (0=idle, 1=connected, 2=PCH-idle,
    // 3=PCH-connected per 3GPP TS 27.007 §10.1.34) — not a boolean. The
    // metric name reflects that.
    emit_gauge(
        "cellctl.modem.network.rrc_state",
        state as i64,
        Unit::None,
        t,
    );
}

pub fn emit_cgact(t: &TagSet, info: &CgactInfo) {
    // Skip the gauge entirely when CID 1 isn't reported. Emitting `0` would
    // be indistinguishable from "PDP is down" on the dashboard, but on
    // modems numbering active contexts to CID 2 (eSIM / dual-stack APN) it
    // is actually "we don't know about CID 1". Drop the metric and log so
    // the gap is observable rather than silently zero.
    //
    // `cid` is tagged so the metric tree stays single-named once we extend
    // to multi-context tracking; today it's always `cid=1`.
    match info.state_for(1) {
        Some(state) => emit_gauge_with(
            "cellctl.modem.bearer.pdp_active",
            state as i64,
            Unit::None,
            t,
            &[Tag::borrowed("cid", "1")],
        ),
        None => {
            let modem = t.modem.as_str();
            crate::log_warn!(
                target: "collector::emit",
                "CGACT response has no CID 1 row; skipping cellctl.modem.bearer.pdp_active";
                modem = modem
            );
        }
    }
}

pub fn emit_cpms(t: &TagSet, used: u16, capacity: u16) {
    emit_gauge("cellctl.modem.sms.inbox_used", used as i64, Unit::Count, t);
    // `inbox_capacity` is the modem's slot count, not "total ever received".
    emit_gauge(
        "cellctl.modem.sms.inbox_capacity",
        capacity as i64,
        Unit::Count,
        t,
    );
}

pub fn emit_thermal(t: &TagSet, temperature_c: i16) {
    // Celsius isn't a `Unit` variant; the unit lives in the metric-name
    // suffix (`_c`) per the project convention.
    emit_gauge(
        "cellctl.modem.thermal.temperature_c",
        temperature_c as i64,
        Unit::None,
        t,
    );
}

pub fn emit_netdev(t: &TagSet, s: &NetdevStats) {
    let pairs: [(&str, u64, Unit); 8] = [
        ("cellctl.modem.netdev.rx_bytes", s.rx_bytes, Unit::Bytes),
        ("cellctl.modem.netdev.tx_bytes", s.tx_bytes, Unit::Bytes),
        ("cellctl.modem.netdev.rx_packets", s.rx_packets, Unit::Count),
        ("cellctl.modem.netdev.tx_packets", s.tx_packets, Unit::Count),
        ("cellctl.modem.netdev.rx_errors", s.rx_errors, Unit::Count),
        ("cellctl.modem.netdev.tx_errors", s.tx_errors, Unit::Count),
        ("cellctl.modem.netdev.rx_dropped", s.rx_dropped, Unit::Count),
        ("cellctl.modem.netdev.tx_dropped", s.tx_dropped, Unit::Count),
    ];
    for (name, v, unit) in pairs {
        // Sysfs counters fit in u64 but we emit as i64 to match the gauge
        // value type. Counters that exceed i64::MAX would be a hardware
        // miracle; saturate rather than overflow.
        let v = v.min(i64::MAX as u64) as i64;
        emit_gauge(name, v, unit, t);
    }
}

/// Metric names emitted by the day-one match-existing command set. Used by
/// the `metrics-once` subcommand to dump the schema.
///
/// Tag-faceted families (e.g. per-`cid` `pdp_active`) appear once here under
/// their base name; the schema dump documents tag dimensions separately.
pub fn parity_metric_names() -> Vec<&'static str> {
    alloc::vec![
        "cellctl.modem.signal.rssi_csq_index",
        "cellctl.modem.signal.rssi_dbm",
        "cellctl.modem.signal.ber",
        "cellctl.modem.signal.rxlev_dbm",
        "cellctl.modem.signal.rsrp_dbm",
        "cellctl.modem.signal.rsrq_db",
        "cellctl.modem.network.registered",
        "cellctl.modem.network.rrc_state",
        "cellctl.modem.bearer.pdp_active",
        "cellctl.modem.sms.inbox_used",
        "cellctl.modem.sms.inbox_capacity",
        "cellctl.modem.thermal.temperature_c",
        "cellctl.modem.netdev.rx_bytes",
        "cellctl.modem.netdev.tx_bytes",
        "cellctl.modem.netdev.rx_packets",
        "cellctl.modem.netdev.tx_packets",
        "cellctl.modem.netdev.rx_errors",
        "cellctl.modem.netdev.tx_errors",
        "cellctl.modem.netdev.rx_dropped",
        "cellctl.modem.netdev.tx_dropped",
    ]
}

/// Metric names emitted by the FM350-specific extras path
/// (`collector.extras = true`). Tag-faceted families
/// (`bearer.cell_bandwidth{role}`, `bearer.endc_carriers{rat}`,
/// `signal.rx_dbm{rat,antenna}`) appear once under their base name.
pub fn extra_metric_names() -> Vec<&'static str> {
    alloc::vec![
        "cellctl.modem.error.last_code",
        "cellctl.modem.error.reject_code",
        "cellctl.modem.bearer.ca_active",
        "cellctl.modem.bearer.cell_bandwidth",
        "cellctl.modem.bearer.endc_carriers",
        "cellctl.modem.signal.rx_dbm",
        "cellctl.modem.latency.current_ms",
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;

    #[test]
    fn rssi_dbm_table() {
        assert_eq!(csq_rssi_dbm(0), Some(-113));
        assert_eq!(csq_rssi_dbm(31), Some(-51));
        assert_eq!(csq_rssi_dbm(99), None);
    }

    #[test]
    fn tagset_renders_hex_for_tac_ci() {
        let cell = ServingCell::restore(
            Some("Foo Bar".to_string()),
            Some(at_codec::plmn::Plmn::from_numeric(b"26002").unwrap()),
            Some(7),
            Some(0x01A4),
            Some(0xB7C901),
        );
        let t = TagSet::new("h", "m", "n", &cell);
        assert_eq!(t.tac.as_deref(), Some("1a4"));
        assert_eq!(t.cell_id.as_deref(), Some("b7c901"));
        assert_eq!(t.operator.as_deref(), Some("Foo_Bar"));
        assert_eq!(t.plmn.as_deref(), Some("26002"));
        assert_eq!(t.act.as_deref(), Some("7"));
    }

    #[test]
    fn missing_serving_cell_fields_render_none() {
        let t = TagSet::new("h", "m", "n", &ServingCell::default());
        assert!(t.tac.is_none());
        assert!(t.cell_id.is_none());
        assert!(t.operator.is_none());
        assert!(t.plmn.is_none());
        assert!(t.act.is_none());
    }
}
