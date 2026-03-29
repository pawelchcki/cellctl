//! Talk to OpenWrt's `netifd` over ubus to push the modem's IP plane.
//!
//! Replaces the old `/sbin/ip` fork-exec path. Instead of writing
//! addresses / routes / DNS to the kernel ourselves, we call
//! `notify_proto` on the `network.interface` parent object (with
//! `interface: <name>` field — the same shape `proto_send_update` /
//! `_proto_notify` from `/lib/netifd/netifd-proto.sh` emits).
//!
//! Wire shape — verified live on OpenWrt 24.10. Keys here are the
//! input names, distinct from the output names you see in
//! `ifstatus` (which renames `ipaddr` → `ipv4-address`, `routes` →
//! `route`, etc.). Sending the output names is silently dropped by
//! netifd:
//!   * `action`     — `0` for proto-up / settings update.
//!   * `link-up`    — boolean. Toggles the iface up/down for
//!     firewall zone activation.
//!   * `interface`  — the `config interface` section name (e.g.
//!     `mobile`). netifd resolves the bound netdev itself.
//!   * `keep`       — boolean. `true` matches `proto_set_keep 1` on
//!     the shell side; tells netifd to keep state across this
//!     update sequence (don't tear down to re-set up).
//!   * `ipaddr`     — array of `{ipaddr: STRING, mask: STRING}`.
//!     Mask is the prefix length as a string (`"32"` for RNDIS host
//!     routes); netifd's `_proto_push_ipv4_addr` emits string here,
//!     so we match. An int value is silently rejected.
//!   * `ip6addr`    — analogous, mask `"128"`.
//!   * `routes` / `routes6` — array of `{target, netmask, gateway?,
//!     metric?}`, all strings except `metric` (int). `target=0.0.0.0
//!     / netmask=0` is the default route; absent `gateway` lands an
//!     onlink default (the sandbox-canon shape for RNDIS PDPs that
//!     don't carry a peer IP).
//!   * `dns`        — array of strings. netifd stitches into
//!     `/tmp/resolv.conf.auto` for dnsmasq.
//!
//! One ubus client per call: PDP transitions are rare (multiple
//! seconds apart at the busy end, hours apart at steady state) and
//! the cost of a HELLO + ADD_OBJECT round-trip is negligible against
//! that cadence. Caching the connection across publishes is a
//! follow-up if profiling shows it matters.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use thiserror::Error;

use ubus::blobmsg::BlobMsgTable;
use ubus::client::UbusClient;
use ubus::error::UbusError;

use crate::platform::unix_sock::UnixUbusTransport;

/// Snapshot of the carrier-handed IP plane to publish to netifd.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct IpPlane {
    /// `false` on PDP-down / proto_detach so netifd flushes the
    /// addresses + routes + DNS it previously installed for us.
    pub link_up: bool,
    /// IPv4 host address, dotted-quad. `None` on an IPv6-only PDP.
    pub ipv4: Option<String>,
    /// IPv4 default-route gateway. `None` falls back to an onlink
    /// default route (canonical RNDIS shape).
    pub ipv4_gateway: Option<String>,
    /// IPv6 host address, canonical colon notation.
    pub ipv6: Option<String>,
    pub ipv6_gateway: Option<String>,
    pub dns: Vec<String>,
    /// Default-route metric. cellctl picks per-modem so two modems'
    /// default routes don't fight for slot 0.
    pub metric: u32,
}

impl IpPlane {
    /// Teardown plane — link down, no addresses or routes. The
    /// metric is preserved so dashboards can still group by modem
    /// even on a brief flap.
    pub fn down(metric: u32) -> Self {
        Self {
            link_up: false,
            metric,
            ..Self::default()
        }
    }
}

#[derive(Debug, Error)]
pub enum NetifdError {
    #[error("connect ubus socket {path}: {source}")]
    Connect { path: String, source: UbusError },
    #[error("ubus handshake on {path}: {source}")]
    Hello { path: String, source: UbusError },
    #[error("lookup network.interface: {source}")]
    Lookup { source: UbusError },
    #[error("invoke notify_proto on {iface}: {source}")]
    Invoke { iface: String, source: UbusError },
}

const UBUS_SOCK: &str = "/var/run/ubus/ubus.sock";

/// Push `plane` to `network.interface` (parent object) with `iface`
/// as the `interface` field — the same shape the proto-shell helpers
/// emit. Opens a fresh ubus client per call (see module docs).
pub fn publish(iface: &str, plane: &IpPlane) -> Result<(), NetifdError> {
    publish_via(UBUS_SOCK, iface, plane)
}

/// `publish` + uniform metric/log emission. Use from every site that
/// pushes to netifd so dashboards see the same `outcome=ok|failed`
/// counter (faceted by `stage`) regardless of whether the push came
/// from a sweep tick, a `proto_attach` ifup, or a `proto_detach`
/// ifdown. Returns the original error for callers that need it; the
/// counter and log are always emitted.
pub fn publish_and_count(iface: &str, plane: &IpPlane, stage: &str) -> Result<(), NetifdError> {
    match publish(iface, plane) {
        Ok(()) => {
            crate::metric_counter!(
                "cellctl.modem.publish.notify_proto", 1i64;
                outcome = "ok",
                stage = stage
            );
            Ok(())
        }
        Err(e) => {
            // Detach failures are an expected path (netifd has
            // already torn the iface down by the time we try to
            // publish a teardown), so demote to debug for that
            // stage; sweep / attach failures are real and warrant
            // a warn.
            if stage != "detach" {
                crate::log_warn!(
                    target: "cellctl::publish",
                    "netifd publish failed: {:?}", e
                );
            }
            crate::metric_counter!(
                "cellctl.modem.publish.notify_proto", 1i64;
                outcome = "failed",
                stage = stage
            );
            Err(e)
        }
    }
}

/// Internal seam — takes the socket path so tests can point at a
/// `UbusdHarness` without the real `/var/run/ubus/ubus.sock`.
pub fn publish_via(sock: &str, iface: &str, plane: &IpPlane) -> Result<(), NetifdError> {
    let transport = UnixUbusTransport::connect(sock).map_err(|source| NetifdError::Connect {
        path: sock.to_string(),
        source,
    })?;
    let mut client = UbusClient::connect(transport).map_err(|source| NetifdError::Hello {
        path: sock.to_string(),
        source,
    })?;
    let obj_id = client
        .lookup("network.interface")
        .map_err(|source| NetifdError::Lookup { source })?;
    let payload = build_notify_proto(iface, plane);
    client
        .invoke(obj_id, "notify_proto", &payload)
        .map_err(|source| NetifdError::Invoke {
            iface: iface.to_string(),
            source,
        })?;
    Ok(())
}

/// Encode a `notify_proto` payload from `plane`. Pulled out of
/// `publish_via` so unit tests can inspect the exact wire shape we
/// emit without a live broker.
pub fn build_notify_proto(iface: &str, plane: &IpPlane) -> BlobMsgTable {
    BlobMsgTable::build(|b| {
        // action=0 = settings update (link transition included via
        // `link-up`). netifd doesn't have a separate teardown action
        // here — we just flip link-up=false and clear ipaddr/routes.
        b.put_i32(Some("action"), 0);
        b.put_bool(Some("link-up"), plane.link_up);
        b.put_str(Some("interface"), iface);
        // Deliberately omit `keep` (defaults to false). With keep=true
        // netifd preserves accumulated proto-data across notify_proto
        // frames; addresses + routes are deduped by identity but DNS
        // is an append-only list (`interface_add_dns_server`), so the
        // same resolvers land twice each sweep tick — by 24 h that's
        // ~3000 entries per modem in `/tmp/resolv.conf.d/resolv.conf.auto`.
        // keep=false makes netifd replace the proto-data every frame,
        // which is the right shape for our 30 s republish cadence
        // (idempotent — no spurious flush, addresses already present
        // stay in place, DNS list resets to the current sweep's view).
        // The proto handler shell still calls `proto_set_keep 1` on
        // its initial proto_send_update so the parking step doesn't
        // wipe this daemon-driven proto-data before we get to publish.

        if let Some(addr) = plane.ipv4.as_deref() {
            b.open_array(Some("ipaddr"));
            b.open_table(None);
            b.put_str(Some("ipaddr"), addr);
            // mask is a STRING ("32" not 32) — netifd silently
            // rejects an int here.
            b.put_str(Some("mask"), "32");
            b.close_table();
            b.close_array();
        }
        if let Some(addr) = plane.ipv6.as_deref() {
            b.open_array(Some("ip6addr"));
            b.open_table(None);
            b.put_str(Some("ipaddr"), addr);
            b.put_str(Some("mask"), "128");
            b.close_table();
            b.close_array();
        }
        if plane.link_up && plane.ipv4.is_some() {
            b.open_array(Some("routes"));
            b.open_table(None);
            b.put_str(Some("target"), "0.0.0.0");
            b.put_str(Some("netmask"), "0");
            if let Some(gw) = plane.ipv4_gateway.as_deref() {
                b.put_str(Some("gateway"), gw);
            }
            if plane.metric != 0 {
                b.put_i32(Some("metric"), plane.metric as i32);
            }
            b.close_table();
            b.close_array();
        }
        if plane.link_up && plane.ipv6.is_some() {
            b.open_array(Some("routes6"));
            b.open_table(None);
            b.put_str(Some("target"), "::");
            b.put_str(Some("netmask"), "0");
            if let Some(gw) = plane.ipv6_gateway.as_deref() {
                b.put_str(Some("gateway"), gw);
            }
            if plane.metric != 0 {
                b.put_i32(Some("metric"), plane.metric as i32);
            }
            b.close_table();
            b.close_array();
        }
        if plane.link_up && !plane.dns.is_empty() {
            b.open_array(Some("dns"));
            for d in &plane.dns {
                b.put_str(None, d);
            }
            b.close_array();
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use ubus::blobmsg::{lookup, BlobIter, BlobValue};

    fn outer_table_contents(t: &BlobMsgTable) -> &[u8] {
        BlobIter::new(t.as_slice()).next().unwrap().payload
    }

    fn array_items<'a>(buf: &'a [u8], key: &str) -> Vec<&'a [u8]> {
        let arr = lookup(buf, key).expect("array attr");
        let payload = match arr.value().unwrap() {
            BlobValue::Array(p) => p,
            other => panic!("not array: {other:?}"),
        };
        let mut out = Vec::new();
        for a in BlobIter::new(payload) {
            match a.value().unwrap() {
                BlobValue::Table(p) => out.push(p),
                _ => panic!("array item is not a table"),
            }
        }
        out
    }

    #[test]
    fn link_up_with_v4_emits_address_route_and_dns() {
        let plane = IpPlane {
            link_up: true,
            ipv4: Some("10.186.83.52".into()),
            ipv4_gateway: Some("10.186.83.53".into()),
            dns: vec!["1.1.1.1".into(), "8.8.8.8".into()],
            metric: 117,
            ..IpPlane::default()
        };
        let table = build_notify_proto("mobile", &plane);
        let inner = outer_table_contents(&table);

        assert_eq!(lookup(inner, "action").unwrap().as_i32(), Some(0));
        assert_eq!(lookup(inner, "link-up").unwrap().as_bool(), Some(true));
        assert_eq!(
            lookup(inner, "interface").and_then(|a| a.as_str()),
            Some("mobile")
        );
        // No `keep` attr — see build_notify_proto for the rationale.
        // keep=true would make netifd append DNS each republish.
        assert!(lookup(inner, "keep").is_none());

        let addrs = array_items(inner, "ipaddr");
        assert_eq!(addrs.len(), 1);
        assert_eq!(
            lookup(addrs[0], "ipaddr").and_then(|a| a.as_str()),
            Some("10.186.83.52")
        );
        // mask is a STRING — netifd silently rejects int values here.
        assert_eq!(
            lookup(addrs[0], "mask").and_then(|a| a.as_str()),
            Some("32")
        );

        let routes = array_items(inner, "routes");
        assert_eq!(routes.len(), 1);
        assert_eq!(
            lookup(routes[0], "target").and_then(|a| a.as_str()),
            Some("0.0.0.0")
        );
        assert_eq!(
            lookup(routes[0], "netmask").and_then(|a| a.as_str()),
            Some("0")
        );
        assert_eq!(
            lookup(routes[0], "gateway").and_then(|a| a.as_str()),
            Some("10.186.83.53")
        );
        assert_eq!(
            lookup(routes[0], "metric").and_then(|a| a.as_i32()),
            Some(117)
        );

        let dns_attr = lookup(inner, "dns").expect("dns attr");
        let payload = match dns_attr.value().unwrap() {
            BlobValue::Array(p) => p,
            other => panic!("dns not array: {other:?}"),
        };
        let dns: Vec<&str> = BlobIter::new(payload).filter_map(|a| a.as_str()).collect();
        assert_eq!(dns, vec!["1.1.1.1", "8.8.8.8"]);
    }

    #[test]
    fn link_down_keeps_action_zero_and_strips_addresses() {
        // Teardown shape: link-up=false + interface, but ipaddr/routes/
        // dns omitted. action stays 0 — netifd's only proto-update
        // action; the link-up flag is what triggers the addr/route
        // flush on its side. Sending stale ipaddr here would race with
        // the flush.
        let plane = IpPlane {
            link_up: false,
            ipv4: Some("10.0.0.2".into()), // would-be-stale addr — must NOT emit
            ..IpPlane::default()
        };
        let table = build_notify_proto("mobile", &plane);
        let inner = outer_table_contents(&table);
        assert_eq!(lookup(inner, "action").unwrap().as_i32(), Some(0));
        assert_eq!(lookup(inner, "link-up").unwrap().as_bool(), Some(false));
        assert_eq!(
            lookup(inner, "interface").and_then(|a| a.as_str()),
            Some("mobile")
        );
        // Routes/dns gated on link_up — must be absent on teardown.
        assert!(lookup(inner, "routes").is_none());
        assert!(lookup(inner, "routes6").is_none());
        assert!(lookup(inner, "dns").is_none());
    }

    #[test]
    fn ipv6_route_uses_double_colon_target() {
        let plane = IpPlane {
            link_up: true,
            ipv6: Some("2001:db8::1".into()),
            ..IpPlane::default()
        };
        let table = build_notify_proto("mobile", &plane);
        let inner = outer_table_contents(&table);

        let addrs = array_items(inner, "ip6addr");
        assert_eq!(addrs.len(), 1);
        assert_eq!(
            lookup(addrs[0], "mask").and_then(|a| a.as_str()),
            Some("128")
        );

        let routes = array_items(inner, "routes6");
        assert_eq!(routes.len(), 1);
        assert_eq!(
            lookup(routes[0], "target").and_then(|a| a.as_str()),
            Some("::")
        );
        // No gateway → no `gateway` attr (onlink default).
        assert!(lookup(routes[0], "gateway").is_none());
    }

    #[test]
    fn ipv4_without_gateway_omits_gateway_attr() {
        // Some carriers (Play PL observed) return an active CGPADDR
        // without a CGCONTRDP gateway. The route attr must still be
        // emitted (so netifd installs the default), but `gateway` is
        // absent — netifd then treats it as onlink.
        let plane = IpPlane {
            link_up: true,
            ipv4: Some("10.0.0.2".into()),
            ipv4_gateway: None,
            ..IpPlane::default()
        };
        let table = build_notify_proto("mobile", &plane);
        let inner = outer_table_contents(&table);
        let routes = array_items(inner, "routes");
        assert_eq!(routes.len(), 1);
        assert!(lookup(routes[0], "gateway").is_none());
    }

    #[test]
    fn zero_metric_omitted_from_route() {
        // metric=0 is the daemon's "caller didn't pick a slot" sentinel,
        // not a request to install a metric-0 route. Omit so netifd
        // falls back to its default.
        let plane = IpPlane {
            link_up: true,
            ipv4: Some("10.0.0.2".into()),
            ..IpPlane::default()
        };
        let table = build_notify_proto("mobile", &plane);
        let inner = outer_table_contents(&table);
        let routes = array_items(inner, "routes");
        assert_eq!(routes.len(), 1);
        assert!(lookup(routes[0], "metric").is_none());
    }
}
