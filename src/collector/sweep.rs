//! One pass of the AT command list against a session.
//!
//! Per-command failures are logged via `observe::log_warn` (with modem +
//! command-name fields) and counted in a per-tick `failures` tally; the
//! sweep continues so the stale `ServingCell` keeps the `operator:`/`tac:`
//! tags attached to subsequent metrics. The `Session` itself also emits an
//! `at.dispatch.err` counter for time-series alerting.

use alloc::string::String;
use alloc::sync::Arc;

use spin::Mutex;

use crate::at::command::AtCommand;
use crate::at::commands::ceer::CeerQuery;
use crate::at::commands::cereg::{CeregQuery, CeregSet};
use crate::at::commands::cesq::Cesq;
use crate::at::commands::cgact::CgactQuery;
use crate::at::commands::cgcontrdp::{CgcontrdpQuery, CgcontrdpRow};
use crate::at::commands::cgpaddr::CgpaddrQuery;
use crate::at::commands::cops::{CopsFormat, CopsQuery, CopsSet};
use crate::at::commands::cpms::CpmsQuery;
use crate::at::commands::cscon::CsconQuery;
use crate::at::commands::csq::Csq;
use crate::at::commands::ecainfo::EcainfoQuery;
use crate::at::commands::edmfapp_6_4::Edmfapp64;
use crate::at::commands::edmfapp_6_6::Edmfapp66;
use crate::at::commands::elatency::ElatencyQuery;
use crate::at::commands::erejinfo::ErejinfoQuery;
use crate::at::commands::ethermal::EthermalQuery;
use at_codec::command::PreconditionMask;

use crate::collector::emit::{self, TagSet};
use crate::collector::netdev::NetdevStats;
use crate::collector::pdp::PdpContext;
use crate::collector::serving_cell::ServingCell;
use crate::engine::session::Session;
use crate::engine::transport::Transport;
use crate::platform::netifd_ubus::IpPlane;

#[derive(Clone, Debug, Default)]
pub struct SweepConfig {
    pub host: String,
    pub modem: String,
    /// netifd interface bound to this modem via the `proto_attach`
    /// ubus method (and cleared by `proto_detach`). When `Some`, the
    /// CGCONTRDP-derived addr/gw/dns gets pushed to netifd via
    /// `notify_proto` on every observed activation / IP rotation.
    /// `None` means no netifd `config interface 'mobileN' option
    /// proto 'cellctl'` block has claimed this modem yet; the modem
    /// is still useful for AT-only flows (SMS, status), it just
    /// won't have an IP plane exposed. Shared `Arc` with
    /// `ModemEntry::proto_iface`.
    pub proto_iface: Arc<Mutex<Option<String>>>,
    /// Outbound publish mailbox. The sweep writes here instead of
    /// invoking ubus directly so the publish round-trip happens
    /// outside the role lock. Shared `Arc` with
    /// `ModemEntry::pending_plane`; daemon main loop drains it.
    pub pending_plane: Arc<Mutex<Option<IpPlane>>>,
    pub extras: bool,
}

/// One tick: walk the parity-set commands (and extras when enabled), update
/// the serving-cell + PDP-context caches, emit metrics. Does not own the
/// session — caller passes it in so `metrics-once` and the daemon's loop
/// share this code path. `now_ms` is wall-clock at sweep entry; used to
/// timestamp PDP activations so callers can compute session uptime.
pub fn run_one<T: Transport>(
    cfg: &SweepConfig,
    session: &mut Session<T>,
    serving_cell: &mut ServingCell,
    pdp: Option<&mut PdpContext>,
    now_ms: u64,
    netdev: Option<&NetdevStats>,
) {
    let mut failures: u32 = 0;

    // CSQ first — cheap, often present even when registration is bad.
    let csq = dispatch_logged(session, &Csq, &cfg.modem, &mut failures);

    // CEREG drives the registered/TAC/CI cache update. Run before COPS so
    // the operator can be tagged onto the same tick's CSQ/CESQ events on
    // first-tick startup. (Tag rendering uses the cache snapshot at the
    // end of the sweep.)
    let cereg = dispatch_logged(session, &CeregQuery, &cfg.modem, &mut failures);
    if let Some(c) = cereg.as_ref() {
        serving_cell.update_from_cereg(c.registered(), c.tac, c.cell_id, c.act);
    }

    let cops = dispatch_logged(session, &CopsQuery, &cfg.modem, &mut failures);
    if let Some(c) = cops.as_ref() {
        serving_cell.update_from_cops(c.oper_name.clone(), c.plmn);
        serving_cell.update_act(c.act);
    }

    // Seed cell history from this tick's CEREG. Done after COPS so the
    // sighting carries a freshly-resolved PLMN; the URC trickle path
    // observes without one (URC body has no PLMN field).
    if let Some(c) = cereg.as_ref() {
        if c.registered() {
            if let (Some(tac), Some(cell_id)) = (c.tac, c.cell_id) {
                crate::collector::cell_history::observe(
                    tac,
                    cell_id,
                    c.act,
                    serving_cell.plmn().copied(),
                    now_ms,
                );
            }
        }
    }

    let cesq = dispatch_logged(session, &Cesq, &cfg.modem, &mut failures);
    let cscon = dispatch_logged(session, &CsconQuery, &cfg.modem, &mut failures);
    let cgact = dispatch_logged(session, &CgactQuery, &cfg.modem, &mut failures);

    // PDP context state + addresses. CGACT tells us which CIDs are
    // active; for the cached CID we either record the activation (if
    // newly active) or clear the cache (if inactive). When active, we
    // also issue CGPADDR — which is gated on `PDP_ACTIVE`, so we set
    // that bit on the session state first, taking CGACT's word for it.
    if let (Some(c), Some(pdp)) = (cgact.as_ref(), pdp) {
        let state = c.state_for(pdp.cid()).unwrap_or(0);
        if state == 1 {
            pdp.observe_active(now_ms);
            session.state().set(PreconditionMask::PDP_ACTIVE);
            if let Some(addrs) = dispatch_logged(
                session,
                &CgpaddrQuery { cid: pdp.cid() },
                &cfg.modem,
                &mut failures,
            ) {
                let rotated = pdp.rotates_against(&addrs.addr1, addrs.addr2.as_deref());
                pdp.update_addresses(&addrs.addr1, addrs.addr2.as_deref());
                // Always push the carrier-handed config to the netdev
                // on the first observation of an active CID, even when
                // CGPADDR didn't rotate — the previous tick may have
                // failed before applying. Subsequent ticks on a stable
                // CID will re-apply the same addresses (idempotent
                // diff netifd does on the next notify_proto).
                if rotated {
                    crate::metric_counter!("cellctl.modem.bearer.ip_changed", 1i64);
                }
                apply_cgcontrdp(session, cfg, pdp, &mut failures);
            }
        } else {
            // Mid-session PDP drop (e.g. URC `+CGEV: ME PDN DEACT`):
            // publish a teardown so netifd flushes addr/route/dns
            // it installed for us. Idempotent: if no proto handler
            // is bound (`proto_iface` None) this no-ops.
            let was_active = pdp.activated_at_ms().is_some();
            pdp.observe_inactive();
            session.state().clear(PreconditionMask::PDP_ACTIVE);
            if was_active {
                publish_to_netifd(cfg, IpPlane::down(route_metric_for(&cfg.modem)));
            }
        }
    }

    let cpms = dispatch_logged(session, &CpmsQuery, &cfg.modem, &mut failures);
    let thermal = dispatch_logged(session, &EthermalQuery, &cfg.modem, &mut failures);

    let extras_set = if cfg.extras {
        Some(ExtrasResult {
            ceer: dispatch_logged(session, &CeerQuery, &cfg.modem, &mut failures),
            ecainfo: dispatch_logged(session, &EcainfoQuery, &cfg.modem, &mut failures),
            erejinfo: dispatch_logged(session, &ErejinfoQuery, &cfg.modem, &mut failures),
            edmf64: dispatch_logged(session, &Edmfapp64, &cfg.modem, &mut failures),
            edmf66: dispatch_logged(session, &Edmfapp66, &cfg.modem, &mut failures),
            elatency: dispatch_logged(session, &ElatencyQuery, &cfg.modem, &mut failures),
        })
    } else {
        None
    };

    // Tag rendering happens once we've consumed all responses, so any
    // serving-cell updates above (CEREG, COPS) are visible to every metric
    // emitted this tick. The `netdev` tag carries the netifd interface
    // name bound to this modem (e.g. `mobile0`); empty when no netifd
    // proto has attached yet.
    let proto_iface_snapshot = cfg.proto_iface.lock().clone().unwrap_or_default();
    let tags = TagSet::new(&cfg.host, &cfg.modem, &proto_iface_snapshot, serving_cell);

    if let Some(q) = csq.as_ref() {
        emit::emit_csq(&tags, q);
    }
    if let Some(q) = cesq.as_ref() {
        emit::emit_cesq(&tags, q);
    }
    if let Some(c) = cereg.as_ref() {
        emit::emit_cereg_registered(&tags, c.registered());
    }
    if let Some(c) = cscon.as_ref() {
        emit::emit_cscon(&tags, c.state);
    }
    if let Some(c) = cgact.as_ref() {
        emit::emit_cgact(&tags, c);
    }
    if let Some(c) = cpms.as_ref() {
        emit::emit_cpms(&tags, c.used, c.total);
    }
    if let Some(t) = thermal.as_ref() {
        emit::emit_thermal(&tags, t.soc_c);
    }
    if let Some(s) = netdev {
        emit::emit_netdev(&tags, s);
    }

    if let Some(extras) = extras_set {
        emit_extras(&tags, &extras);
    }

    // Always-on tick-completed counter so dashboards know the loop ran.
    // Separate counter for partial-failure ticks: a healthy modem sees this
    // stuck at zero while `tick.completed` advances — divergence flags a
    // problem the opaque `at.dispatch.err` time series alone wouldn't pin
    // to a specific sweep.
    crate::metric_counter!(
        "collector.tick.completed", 1i64;
        modem = cfg.modem.as_str()
    );
    if failures > 0 {
        crate::metric_counter!(
            "collector.tick.partial_failures", failures as i64;
            modem = cfg.modem.as_str()
        );
    }
}

/// Run only the bootstrap-once writes against a session.
///
/// - `AT+CEREG=2` so per-tick `+CEREG?` responses include TAC/CI/AcT.
/// - `AT+COPS=3,2 ; AT+COPS?` to capture the numeric PLMN (steady-
///   state per registration; alpha-format readouts don't carry it).
/// - `AT+COPS=3,0` to leave the modem in long-alpha format so the
///   per-sweep `+COPS?` returns the operator name.
///
/// `serving_cell` is populated with the captured PLMN. Failures
/// don't abort the sweep but are logged — every subsequent query
/// silently degrades to the short form.
pub fn bootstrap<T: Transport>(session: &mut Session<T>, serving_cell: &mut ServingCell) {
    if let Err(e) = session.dispatch(&CeregSet { n: 2 }) {
        crate::log_error!(
            target: "collector::sweep",
            "AT+CEREG=2 bootstrap failed: {:?}; tac/cell_id/act tags will be unavailable", e
        );
    }
    // First pass: numeric format so `+COPS?` returns the PLMN. We
    // cache it once here because alpha format (set below) drops it
    // from subsequent responses, and steady-state PLMN doesn't change
    // within a registration. Roaming-detection (PLMN re-capture on
    // CEREG state change) is a follow-up.
    match session.dispatch(&CopsSet {
        format: CopsFormat::Numeric,
    }) {
        Ok(()) => match session.dispatch(&CopsQuery) {
            Ok(info) => {
                serving_cell.update_from_cops(info.oper_name, info.plmn);
                serving_cell.update_act(info.act);
            }
            Err(e) => crate::log_error!(
                target: "collector::sweep",
                "AT+COPS? (numeric capture) failed: {:?}; plmn tag will be unavailable", e
            ),
        },
        Err(e) => crate::log_error!(
            target: "collector::sweep",
            "AT+COPS=3,2 (numeric format) failed: {:?}; plmn tag will be unavailable", e
        ),
    }
    // Leave the modem in long-alpha format so the per-sweep COPS
    // query returns the operator name. Without this most modems
    // default to numeric and `oper_name` stays `None`.
    if let Err(e) = session.dispatch(&CopsSet {
        format: CopsFormat::LongAlpha,
    }) {
        crate::log_error!(
            target: "collector::sweep",
            "AT+COPS=3,0 bootstrap failed: {:?}; operator name will be unavailable", e
        );
    }
}

/// Run `+CGCONTRDP=<cid>` and publish the carrier-handed config to
/// netifd via `notify_proto` on `network.interface.<iface>`. The
/// address comes from `pdp` (CGPADDR, since several carriers —
/// observed live on Play PL — return empty `<local_addr_subnet>`
/// even when CGPADDR has the same active CID with a real address);
/// CGCONTRDP supplies gateway+DNS when present. An absent gateway
/// falls back to onlink (canonical RNDIS shape: the modem captures
/// any L2 frame on the link and forwards over the radio without a
/// peer IP on the host side); netifd handles the onlink-route
/// branch when the `gateway` attr is omitted.
fn apply_cgcontrdp<T: Transport>(
    session: &mut Session<T>,
    cfg: &SweepConfig,
    pdp: &PdpContext,
    failures: &mut u32,
) {
    // Skip the AT round-trip when nobody's listening on the netifd
    // side. Avoids burning a CGCONTRDP query (and a session-loop
    // slice) on a modem the operator hasn't claimed via a
    // `config interface 'mobileN' option proto 'cellctl'` block —
    // the modem's still useful for AT-only flows (SMS, status), so
    // we just don't push an IP plane.
    if cfg.proto_iface.lock().is_none() {
        crate::metric_counter!(
            "cellctl.modem.publish.no_iface_bound", 1i64;
            modem = cfg.modem.as_str()
        );
        return;
    }
    let info = dispatch_logged(
        session,
        &CgcontrdpQuery { cid: pdp.cid() },
        &cfg.modem,
        failures,
    );
    let plane = build_ip_plane(info.as_ref(), pdp, &cfg.modem);
    publish_to_netifd(cfg, plane);
}

/// Stash the desired IpPlane into the sweep config's mailbox. The
/// daemon main loop drains it after releasing this modem's role
/// lock, so the ubus round-trip to netifd happens off the AT-bus
/// critical path. Latest-write-wins: if a previous sweep's plane is
/// still pending, this overwrites it (the older plane was already
/// obsolete by the time we built a new one). `drain_and_publish`
/// guards on `proto_iface` being bound, so an unbound modem just
/// fills and discards this slot — cheap.
fn publish_to_netifd(cfg: &SweepConfig, plane: IpPlane) {
    *cfg.pending_plane.lock() = Some(plane);
}

/// Compose an `IpPlane` from CGPADDR (authoritative for addresses,
/// since CGCONTRDP returns empty `local_addr_subnet` on Play PL and
/// likely other carriers) plus CGCONTRDP (authoritative for
/// gateway / DNS when the firmware fills those in). Caller is
/// expected to be on a CGACT-active branch — `link_up: true` is
/// hardcoded; the PDP-deactivation path uses `IpPlane::down(metric)`.
pub(crate) fn build_ip_plane(
    info: Option<&crate::at::commands::cgcontrdp::CgcontrdpInfo>,
    pdp: &PdpContext,
    modem: &str,
) -> IpPlane {
    let mut out = IpPlane {
        link_up: true,
        metric: route_metric_for(modem),
        ..IpPlane::default()
    };

    if let Some(v4) = pdp.ipv4() {
        out.ipv4 = Some(v4.into());
    }
    if let Some(v6) = pdp.ipv6() {
        out.ipv6 = Some(CgcontrdpRow::canonicalise_ipv6(v6).unwrap_or_else(|| v6.into()));
    }

    let cid = pdp.cid();
    if let Some(info) = info {
        if let Some(row) = info.ipv4_row(cid) {
            out.ipv4_gateway = row.gateway.clone();
            push_v4_dns(&mut out.dns, row);
        } else if let Some(row) = info.rows.iter().find(|r| r.cid == cid) {
            // Some firmwares (Play PL, observed) return a single
            // CGCONTRDP row with empty addr_subnet but populated
            // DNS — pick those up so we still get resolvers.
            push_v4_dns(&mut out.dns, row);
        }
        if let Some(row) = info.ipv6_row(cid) {
            out.ipv6_gateway = row
                .gateway
                .as_deref()
                .and_then(CgcontrdpRow::canonicalise_ipv6);
            push_dns_unique(
                &mut out.dns,
                row.dns_prim
                    .as_deref()
                    .and_then(CgcontrdpRow::canonicalise_ipv6),
            );
            push_dns_unique(
                &mut out.dns,
                row.dns_sec
                    .as_deref()
                    .and_then(CgcontrdpRow::canonicalise_ipv6),
            );
        }
    }
    out
}

fn push_v4_dns(dst: &mut alloc::vec::Vec<String>, row: &CgcontrdpRow) {
    push_dns_unique(dst, row.dns_prim.clone());
    push_dns_unique(dst, row.dns_sec.clone());
}

/// Some carrier firmwares hand back the same resolver in both
/// `dns_prim` and `dns_sec`; without this guard the v4 row appends
/// it twice and `/tmp/resolv.conf.auto` carries a duplicate
/// `nameserver` line. O(n²) on n ≤ 4 is free.
fn push_dns_unique(dst: &mut alloc::vec::Vec<String>, val: Option<String>) {
    let Some(v) = val else { return };
    if !dst.contains(&v) {
        dst.push(v);
    }
}

/// Pick a default-route metric that's deterministic per modem name
/// and won't collide between modems. `100 + (hash & 0xff)` keeps us
/// in a clean range away from the typical `0` (kernel default) and
/// `4096`+ (OpenWrt netifd's metric range), with enough spread that
/// 2-3 modem deployments won't accidentally land on the same slot.
fn route_metric_for(modem: &str) -> u32 {
    let mut h: u32 = 5381;
    for &b in modem.as_bytes() {
        h = h.wrapping_mul(33).wrapping_add(b as u32);
    }
    100u32 + (h & 0xff)
}

/// Dispatch a command, log+count failures, return the response on success.
fn dispatch_logged<C, T>(
    session: &mut Session<T>,
    cmd: &C,
    modem: &str,
    failures: &mut u32,
) -> Option<C::Response>
where
    C: AtCommand,
    T: Transport,
{
    match session.dispatch(cmd) {
        Ok(r) => Some(r),
        Err(e) => {
            *failures += 1;
            let cmd_name = C::META.name();
            crate::log_warn!(
                target: "collector::sweep",
                "AT dispatch failed: {:?}", e;
                modem = modem, cmd = cmd_name
            );
            None
        }
    }
}

struct ExtrasResult {
    ceer: Option<crate::at::commands::ceer::CeerInfo>,
    ecainfo: Option<crate::at::commands::ecainfo::EcainfoData>,
    erejinfo: Option<crate::at::commands::erejinfo::ErejinfoData>,
    edmf64: Option<crate::at::commands::edmfapp_6_4::Edmfapp64Data>,
    edmf66: Option<crate::at::commands::edmfapp_6_6::Edmfapp66Data>,
    elatency: Option<crate::at::commands::elatency::ElatencyData>,
}

fn emit_extras(t: &TagSet, x: &ExtrasResult) {
    use crate::observe::event::{Tag, Unit};

    if let Some(c) = x.ceer.as_ref() {
        emit::emit_gauge(
            "cellctl.modem.error.last_code",
            c.code as i64,
            Unit::None,
            t,
        );
    }
    if let Some(c) = x.ecainfo.as_ref() {
        emit::emit_gauge(
            "cellctl.modem.bearer.ca_active",
            c.ca_active as i64,
            Unit::None,
            t,
        );
        // Carrier-aggregation per-component-carrier bandwidth. `role=pcell`
        // for the primary carrier, `role=scellN` (N=1..4) for secondaries.
        // Tagging the role keeps the metric tree single-named and lets
        // dashboards facet/aggregate without regex on the metric name.
        emit::emit_gauge_with(
            "cellctl.modem.bearer.cell_bandwidth",
            c.pcell_bw as i64,
            Unit::Count,
            t,
            &[Tag::borrowed("role", "pcell")],
        );
        for (role, &v) in SCELL_ROLES.iter().zip(c.scell_bw.iter()) {
            emit::emit_gauge_with(
                "cellctl.modem.bearer.cell_bandwidth",
                v as i64,
                Unit::Count,
                t,
                &[Tag::borrowed("role", role)],
            );
        }
    }
    if let Some(c) = x.erejinfo.as_ref() {
        emit::emit_gauge(
            "cellctl.modem.error.reject_code",
            c.code as i64,
            Unit::None,
            t,
        );
    }
    if let Some(c) = x.edmf64.as_ref() {
        // EDMFAPP=6,4 reports component-carrier counts under EN-DC dual
        // connectivity, broken down by RAT.
        emit::emit_gauge_with(
            "cellctl.modem.bearer.endc_carriers",
            c.lte_count as i64,
            Unit::Count,
            t,
            &[Tag::borrowed("rat", "lte")],
        );
        emit::emit_gauge_with(
            "cellctl.modem.bearer.endc_carriers",
            c.nr_count as i64,
            Unit::Count,
            t,
            &[Tag::borrowed("rat", "nr")],
        );
    }
    if let Some(c) = x.edmf66.as_ref() {
        // Per-RAT, per-antenna RX strength (dBm). Splitting the 0..=3
        // antenna index into a `antenna` tag rather than a name suffix
        // lets the dashboard sum/avg across antennas with one query
        // instead of four hard-coded series.
        for (ant, &v) in ANTENNAS.iter().zip(c.lte_rx_dbm.iter()) {
            emit::emit_gauge_with(
                "cellctl.modem.signal.rx_dbm",
                v as i64,
                Unit::Dbm,
                t,
                &[Tag::borrowed("rat", "lte"), Tag::borrowed("antenna", ant)],
            );
        }
        // NR rx_dbm only emitted when the modem reports 5G carriers; on
        // an LTE-only attach, the gauges are simply absent rather than
        // sent as zero.
        if let Some(nr_vals) = c.nr_rx_dbm.as_ref() {
            for (ant, &v) in ANTENNAS.iter().zip(nr_vals.iter()) {
                emit::emit_gauge_with(
                    "cellctl.modem.signal.rx_dbm",
                    v as i64,
                    Unit::Dbm,
                    t,
                    &[Tag::borrowed("rat", "nr"), Tag::borrowed("antenna", ant)],
                );
            }
        }
    }
    if let Some(c) = x.elatency.as_ref() {
        emit::emit_gauge(
            "cellctl.modem.latency.current_ms",
            c.current_ms as i64,
            Unit::Milliseconds,
            t,
        );
    }
}

const SCELL_ROLES: [&str; 4] = ["scell1", "scell2", "scell3", "scell4"];
const ANTENNAS: [&str; 4] = ["0", "1", "2", "3"];
