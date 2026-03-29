//! Ubus method handlers for the daemon's `cellctl` object.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;

use serde::Deserialize;
use serde_json::{json, Value};
use spin::Mutex;
use thiserror::Error;

use sms::error::SmsErr;
use sms::model::{Filter, LogKind, MessageId};
use sms::storage::Storage;

use ubus::blobmsg::{to_json, BlobBuilder, BlobIter, BlobMsgTable, BlobValue};
use ubus::error::UbusError;
use ubus::server::UbusObject;

use crate::collector::pdp::PdpContext;
use crate::collector::serving_cell::ServingCell;
use crate::observe::registry::MetricsRegistry;
use crate::platform::tty::TtyTransport;
use crate::sms::daemon_role::{
    SmsRole, UssdStatusView, USSD_DEFAULT_DCS, USSD_DEFAULT_TIMEOUT_MS, USSD_MAX_TIMEOUT_MS,
};
use crate::sms::multi_modem::{require_by_name, ModemEntry};

pub type RoleView<T> = Arc<Mutex<SmsRole<T>>>;

// `Session<T>` carries a `&'static dyn DumpSink` that isn't `Sync`, but the
// daemon never crosses threads with this role — the lint is a false positive.
#[allow(clippy::arc_with_non_send_sync)]
pub fn build_object(
    registry: &'static MetricsRegistry,
    modems: Arc<alloc::vec::Vec<ModemEntry>>,
) -> UbusObject {
    let modems_for_list = modems.clone();
    let modems_for_status = modems.clone();
    let modems_for_sms_list = modems.clone();
    let modems_for_sms_read = modems.clone();
    let modems_for_sms_send = modems.clone();
    let modems_for_sms_delete = modems.clone();
    let modems_for_bringup = modems.clone();
    let modems_for_proto_attach = modems.clone();
    let modems_for_proto_detach = modems.clone();
    let modems_for_ussd_send = modems.clone();
    let modems_for_ussd_status = modems.clone();
    let modems_for_ussd_list = modems.clone();
    let modems_for_ussd_delete = modems;

    UbusObject::new("cellctl")
        .method("ping", |_args: &[u8]| json_reply(&json!({ "pong": true })))
        .method("metrics_snapshot", move |_args: &[u8]| {
            let now_ms = (crate::platform::clock_now_ns() / 1_000_000) as i64;
            json_reply(&registry.snapshot_json(now_ms))
        })
        .method("modems_list", move |_args: &[u8]| {
            let now_ms = crate::platform::clock_now_unix_ms();
            let mut rows = alloc::vec::Vec::with_capacity(modems_for_list.len());
            for entry in modems_for_list.iter() {
                let mut row = entry_snapshot(entry, now_ms);
                row.insert("name".into(), Value::String(entry.name.clone()));
                if let Some(num) = entry.role.lock().msisdn() {
                    row.insert("msisdn".into(), Value::String(num.to_string()));
                }
                rows.push(Value::Object(row));
            }
            json_reply(&json!({ "modems": rows }))
        })
        .method("status_serving_cell", move |args: &[u8]| {
            let parsed: ModemArg = parse_args(args)?;
            let entry = require_by_name(&modems_for_status, &parsed.modem)?;
            let now_ms = crate::platform::clock_now_unix_ms();
            let (cell, pdp) = entry_cell_and_pdp(entry);
            match cell {
                Some(c) => {
                    let mut obj = serving_cell_json(Some(&c));
                    extend_with_pdp(&mut obj, pdp.as_ref(), now_ms);
                    json_reply(&Value::Object(obj))
                }
                None => json_reply(&json!({ "available": false })),
            }
        })
        .method("sms_list", move |args: &[u8]| {
            let parsed: SmsListArgs = parse_args(args)?;
            let entry = require_by_name(&modems_for_sms_list, &parsed.modem)?;
            json_reply(&sms_list(parsed, entry.store.as_ref())?)
        })
        .method("sms_read", move |args: &[u8]| {
            let parsed: SmsKindIdArgs = parse_args(args)?;
            let entry = require_by_name(&modems_for_sms_read, &parsed.modem)?;
            json_reply(&sms_read(parsed, entry.store.as_ref())?)
        })
        .method("sms_send", move |args: &[u8]| {
            let parsed: SmsSendArgs = parse_args(args)?;
            let entry = require_by_name(&modems_for_sms_send, &parsed.modem)?;
            json_reply(&sms_send(parsed, &entry.role)?)
        })
        .method("sms_delete", move |args: &[u8]| {
            let parsed: SmsKindIdArgs = parse_args(args)?;
            let entry = require_by_name(&modems_for_sms_delete, &parsed.modem)?;
            json_reply(&sms_delete(parsed, entry.store.as_ref())?)
        })
        .method("bringup_now", move |args: &[u8]| {
            let parsed: ModemArg = parse_args(args)?;
            let entry = require_by_name(&modems_for_bringup, &parsed.modem)?;
            // Clear backoff + sticky failure so the next reconcile tick runs
            // the recipe. We deliberately do NOT run AT I/O here — the ubus
            // dispatch path is shared with rpcd/LuCI and a 45 s recipe would
            // freeze the control surface.
            entry.role.lock().force_bringup_reconcile();
            json_reply(&json!({ "ok": true }))
        })
        .method("proto_attach", move |args: &[u8]| {
            let parsed: ProtoAttachArgs = parse_args(args)?;
            let entry = require_by_name(&modems_for_proto_attach, &parsed.modem)?;
            // Reject a second `config interface` block claiming the
            // same modem under a different iface name. Silent
            // overwrite would leave ghost addresses on whatever
            // iface lost the race. Same-iface re-bind stays
            // idempotent — that's how `ifup -r` / renew works.
            {
                let mut guard = entry.proto_iface().lock();
                if let Some(prev) = guard.as_deref() {
                    if prev != parsed.iface {
                        return Err(UbusError::Method(format!(
                            "modem {} already bound to iface {}; \
                             tear down that interface first",
                            parsed.modem, prev
                        )));
                    }
                }
                *guard = Some(parsed.iface.clone());
            }
            // Push the cached PdpContext snapshot to netifd right
            // away — closes the gap between `ifup` and the next
            // sweep tick. Gateway/DNS aren't in PdpContext (they
            // come from CGCONTRDP); the next sweep backfills them
            // through the same `build_ip_plane` path.
            let pdp = entry.role.lock().last_pdp_context().cloned();
            let plane = match pdp.as_ref().filter(|p| p.activated_at_ms().is_some()) {
                Some(p) => crate::collector::sweep::build_ip_plane(None, p, &parsed.modem),
                None => crate::platform::netifd_ubus::IpPlane::down(0),
            };
            let _ =
                crate::platform::netifd_ubus::publish_and_count(&parsed.iface, &plane, "attach");
            json_reply(&json!({
                "ok": true,
                "modem": parsed.modem,
                "iface": parsed.iface,
                "link_up": plane.link_up,
            }))
        })
        .method("proto_detach", move |args: &[u8]| {
            let parsed: ProtoDetachArgs = parse_args(args)?;
            let mut detached: Option<&str> = None;
            for entry in modems_for_proto_detach.iter() {
                let mut guard = entry.proto_iface().lock();
                if guard.as_deref() == Some(parsed.iface.as_str()) {
                    *guard = None;
                    detached = Some(entry.name.as_str());
                    break;
                }
            }
            // Best-effort teardown. By the time `ifdown` reaches us,
            // netifd has typically already torn its proto state
            // down, so notify_proto returns Status(6); that's the
            // expected path — `publish_and_count` demotes the log
            // for `stage="detach"` so we don't spam syslog on every
            // ifdown.
            let _ = crate::platform::netifd_ubus::publish_and_count(
                &parsed.iface,
                &crate::platform::netifd_ubus::IpPlane::down(0),
                "detach",
            );
            json_reply(&json!({
                "ok": true,
                "iface": parsed.iface,
                "modem": detached,
            }))
        })
        .method("ussd_send", move |args: &[u8]| {
            let parsed: UssdSendArgs = parse_args(args)?;
            let entry = require_by_name(&modems_for_ussd_send, &parsed.modem)?;
            let dcs = parsed.validated_dcs()?;
            let timeout_ms = parsed.effective_timeout_ms();
            // `started_at_ms` is stamped inside `ussd_dispatch_async`
            // AFTER the CREG pre-flight + CusdSet dispatch, so a slow
            // modem can't birth the session with its timeout half-spent.
            let id = entry
                .role
                .lock()
                .ussd_dispatch_async(&parsed.code, dcs, timeout_ms)
                .map_err(MethodErr::from)?;
            json_reply(&json!({ "session_id": id, "status": "pending" }))
        })
        .method("ussd_status", move |args: &[u8]| {
            let parsed: UssdStatusArgs = parse_args(args)?;
            let entry = require_by_name(&modems_for_ussd_status, &parsed.modem)?;
            match entry.role.lock().ussd_status_snapshot(parsed.session_id) {
                Some(view) => json_reply(&ussd_status_json(&view)?),
                None => Err(UbusError::Method(format!(
                    "unknown ussd session: {}",
                    parsed.session_id
                ))),
            }
        })
        .method("ussd_list", move |args: &[u8]| {
            let parsed: UssdListArgs = parse_args(args)?;
            let entry = require_by_name(&modems_for_ussd_list, &parsed.modem)?;
            json_reply(&ussd_list(parsed, entry.store.as_ref())?)
        })
        .method("ussd_delete", move |args: &[u8]| {
            let parsed: UssdDeleteArgs = parse_args(args)?;
            let entry = require_by_name(&modems_for_ussd_delete, &parsed.modem)?;
            entry
                .store
                .delete(LogKind::Ussd, parsed.id)
                .map_err(MethodErr::from)?;
            json_reply(&json!({ "ok": true }))
        })
        .method("cell_history", |_args: &[u8]| {
            // Single-modem v1: ignores `modem` if supplied. The history
            // ring is global, fed by the daemon's URC reactor + sweep
            // (see `crate::collector::cell_history`).
            let snap = crate::collector::cell_history::snapshot();
            json_reply(&json!({ "cells": snap }))
        })
}

fn entry_cell_and_pdp(entry: &ModemEntry) -> (Option<ServingCell>, Option<PdpContext>) {
    let r = entry.role.lock();
    (
        r.last_serving_cell().cloned(),
        r.last_pdp_context().cloned(),
    )
}

fn entry_snapshot(entry: &ModemEntry, now_ms: u64) -> serde_json::Map<String, Value> {
    let (cell, pdp) = entry_cell_and_pdp(entry);
    let mut row = serving_cell_json(cell.as_ref());
    extend_with_pdp(&mut row, pdp.as_ref(), now_ms);
    row
}

#[derive(Debug, Error)]
enum MethodErr {
    #[error("{0}")]
    Sms(#[from] SmsErr),
    #[error("encode message {id}: {source}")]
    EncodeMessage {
        id: MessageId,
        #[source]
        source: serde_json::Error,
    },
    #[error("encode ussd status (session {session_id}): {source}")]
    EncodeUssdStatus {
        session_id: u64,
        #[source]
        source: serde_json::Error,
    },
}

impl From<MethodErr> for UbusError {
    fn from(e: MethodErr) -> Self {
        UbusError::Method(format!("{e}"))
    }
}

fn default_kind() -> LogKind {
    LogKind::Inbox
}

fn default_limit() -> usize {
    50
}

#[derive(Debug, Deserialize)]
struct ModemArg {
    modem: String,
}

#[derive(Debug, Deserialize)]
struct ProtoAttachArgs {
    /// netifd interface name (e.g. `mobile0`). Becomes the target of
    /// `notify_proto` calls and the `netdev` tag on metrics.
    iface: String,
    /// Modem name as configured in `/etc/config/cellctl`. The proto
    /// handler shell pulls this from `option modem` on the netifd
    /// `config interface` block.
    modem: String,
}

#[derive(Debug, Deserialize)]
struct ProtoDetachArgs {
    iface: String,
}

#[derive(Debug, Deserialize)]
struct SmsListArgs {
    modem: String,
    #[serde(default = "default_kind")]
    kind: LogKind,
    #[serde(default = "default_limit")]
    limit: usize,
    #[serde(default)]
    from: Option<String>,
    #[serde(default)]
    from_prefix: Option<String>,
    #[serde(default)]
    body_contains: Option<String>,
    // `since_ms` arrives from LuCI as a trailing positional arg that can
    // land as JSON null or (via blobmsg) an empty string — same wire
    // quirk that broke USSD's `dcs`. Use the lenient decoder so the
    // 5 s list poll doesn't fail on `""`.
    #[serde(default, deserialize_with = "de_lenient_optional_num")]
    since_ms: Option<u64>,
    #[serde(default)]
    unread_only: bool,
}

impl SmsListArgs {
    fn into_filter(self) -> Filter {
        Filter {
            from: self.from,
            from_prefix: self.from_prefix,
            body_contains: self.body_contains,
            since_ms: self.since_ms,
            unread_only: self.unread_only,
        }
    }
}

#[derive(Debug, Deserialize)]
struct SmsKindIdArgs {
    modem: String,
    #[serde(default = "default_kind")]
    kind: LogKind,
    id: MessageId,
}

#[derive(Debug, Deserialize)]
struct SmsSendArgs {
    modem: String,
    to: String,
    body: String,
    #[serde(default)]
    ucs2: bool,
}

// LuCI's `rpc.declare` with positional args sends omitted params as
// JSON `null`, not omission. Worse, rpcd / libubox's blobmsg has no
// native null and round-trips JSON null as an empty string. Either
// shape can land at the daemon. Plain `#[serde(default = "...")]`
// only kicks in for missing fields — so without the lenient
// deserializer below, a `dcs: null` payload would fail with "invalid
// type: null, expected u8" (the LuCI USSD-compose bug found in
// production). Default application is split into a separate
// accessor so missing / null / empty all converge cleanly.

#[derive(Debug, Deserialize)]
struct UssdSendArgs {
    modem: String,
    code: String,
    #[serde(default, deserialize_with = "de_lenient_optional_num")]
    timeout_ms: Option<u32>,
    #[serde(default, deserialize_with = "de_lenient_optional_num")]
    dcs: Option<u8>,
}

impl UssdSendArgs {
    /// USSD round-trip timeout. `None` and `Some(0)` are both "use
    /// the default" — 0 is meaningless on the wire (would time out
    /// before any carrier reply) and almost always a client bug.
    /// Values above [`USSD_MAX_TIMEOUT_MS`] are clamped: a huge
    /// timeout (u32::MAX ≈ 49 days) would park a Pending session that
    /// occupies a cap slot, suppresses the stale-CUSD flush, and
    /// captures the next carrier reply.
    fn effective_timeout_ms(&self) -> u32 {
        match self.timeout_ms {
            Some(0) | None => USSD_DEFAULT_TIMEOUT_MS,
            Some(n) => n.min(USSD_MAX_TIMEOUT_MS),
        }
    }

    /// The AT+CUSD encoder packs the request body GSM-7 unconditionally
    /// (see `at_codec::commands::cusd`), so the only `<dcs>` values
    /// coherent with that wire encoding are 0 and 15 (23.038 coding
    /// group 0000, GSM-7 default alphabet). Any other value would stamp
    /// a self-contradictory DCS on a GSM-7 body — reject it at the ubus
    /// boundary instead of sending a lying AT command.
    fn validated_dcs(&self) -> Result<u8, UbusError> {
        match self.dcs {
            None => Ok(USSD_DEFAULT_DCS),
            Some(dcs @ (0 | 15)) => Ok(dcs),
            Some(other) => Err(UbusError::Method(format!(
                "invalid args: dcs {other} unsupported (request body is \
                 GSM-7 packed; use 0 or 15, or omit for the default)"
            ))),
        }
    }
}

/// Deserialize a numeric field tolerating JSON null and empty string
/// (the two wire shapes a missing optional can arrive as via LuCI →
/// rpcd → blobmsg → daemon). Genuine garbage (non-numeric strings,
/// objects) still surfaces as a serde error.
fn de_lenient_optional_num<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    use serde::de::Error as _;
    let v: Option<Value> = Option::deserialize(d)?;
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.is_empty() => Ok(None),
        Some(other) => serde_json::from_value::<T>(other)
            .map(Some)
            .map_err(D::Error::custom),
    }
}

#[derive(Debug, Deserialize)]
struct UssdStatusArgs {
    modem: String,
    session_id: u64,
}

/// USSD list args. `kind` is hard-pinned to `LogKind::Ussd` server-side
/// — exposing a `kind` selector here would just duplicate `sms_list`.
#[derive(Debug, Deserialize)]
struct UssdListArgs {
    modem: String,
    #[serde(default = "default_limit")]
    limit: usize,
    #[serde(default, deserialize_with = "de_lenient_optional_num")]
    since_ms: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct UssdDeleteArgs {
    modem: String,
    id: MessageId,
}

fn parse_args<A: for<'de> Deserialize<'de>>(buf: &[u8]) -> Result<A, UbusError> {
    let v = blobmsg_to_json(buf)?;
    serde_json::from_value::<A>(v).map_err(|e| UbusError::Method(format!("invalid args: {e}")))
}

pub fn blobmsg_to_json(buf: &[u8]) -> Result<Value, UbusError> {
    if buf.is_empty() {
        return Ok(json!({}));
    }
    // `to_json` walks via the lossy `BlobIter` and silently truncates on
    // parse errors. Validate up-front so corrupt args surface as a
    // malformed blobmsg instead of being decoded into a misleading
    // partial JSON object.
    validate_blobmsg(buf)?;
    let s = to_json(buf, true);
    serde_json::from_str(&s).map_err(|e| {
        UbusError::Method(format!(
            "blobmsg decode failed: {e} (raw: {} bytes)",
            buf.len()
        ))
    })
}

fn validate_blobmsg(buf: &[u8]) -> Result<(), UbusError> {
    let mut it = BlobIter::new(buf);
    while let Some(a) = it.try_next()? {
        match a.value()? {
            BlobValue::Table(p) | BlobValue::Array(p) => validate_blobmsg(p)?,
            BlobValue::Double(value) if !value.is_finite() => {
                return Err(UbusError::Malformed("non-finite double in blobmsg"));
            }
            _ => {}
        }
    }
    Ok(())
}

pub fn json_reply(v: &Value) -> Result<BlobMsgTable, UbusError> {
    Ok(BlobMsgTable::build(|b| push_json_object_into(b, v)))
}

fn push_json_object_into(b: &mut BlobBuilder, v: &Value) {
    match v {
        Value::Object(map) => {
            for (k, val) in map {
                push_json_value_into(b, Some(k.as_str()), val);
            }
        }
        other => push_json_value_into(b, Some("value"), other),
    }
}

fn push_json_value_into(b: &mut BlobBuilder, name: Option<&str>, v: &Value) {
    match v {
        // libblobmsg_json represents JSON null as an empty UNSPEC attr.
        Value::Null => b.put_null(name),
        Value::Bool(x) => b.put_bool(name, *x),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                b.put_i64(name, i);
            } else if let Some(u) = n.as_u64() {
                // json-c's json_object_get_int64 clamps oversized u64 values.
                if u <= i64::MAX as u64 {
                    b.put_i64(name, u as i64);
                } else {
                    b.put_i64(name, i64::MAX);
                }
            } else if let Some(v) = n.as_f64() {
                b.put_double(name, v);
            } else {
                // serde_json numbers are i64, u64, or f64; retain a fallback for invalid values.
                b.put_str(name, &n.to_string());
            }
        }
        Value::String(s) => b.put_str(name, s),
        Value::Array(arr) => {
            b.open_array(name);
            for item in arr {
                push_json_value_into(b, None, item);
            }
            b.close_array();
        }
        Value::Object(map) => {
            b.open_table(name);
            for (k, val) in map {
                push_json_value_into(b, Some(k.as_str()), val);
            }
            b.close_table();
        }
    }
}

fn message_json(m: &sms::model::Message) -> Result<Value, MethodErr> {
    serde_json::to_value(m).map_err(|source| MethodErr::EncodeMessage { id: m.id, source })
}

fn sms_list(args: SmsListArgs, store: &dyn Storage) -> Result<Value, MethodErr> {
    let kind = args.kind;
    let limit = args.limit;
    list_log(store, kind, &args.into_filter(), limit)
}

/// Scan a log, newest-first, take up to `limit`, and shape the standard
/// `{ messages, count }` reply. `count` is the pre-`limit` total so
/// callers can tell the page was truncated. Shared by `sms_list` /
/// `ussd_list`.
fn list_log(
    store: &dyn Storage,
    kind: LogKind,
    filter: &Filter,
    limit: usize,
) -> Result<Value, MethodErr> {
    let mut msgs = store.scan(kind, filter)?;
    let count = msgs.len();
    msgs.sort_by_key(|m| core::cmp::Reverse(m.ts_unix_ms));
    let messages = msgs
        .iter()
        .take(limit)
        .map(message_json)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!({ "messages": messages, "count": count }))
}

fn sms_read(args: SmsKindIdArgs, store: &dyn Storage) -> Result<Value, MethodErr> {
    let m = store.read(args.kind, args.id)?;
    message_json(&m)
}

fn sms_send(args: SmsSendArgs, role: &RoleView<TtyTransport>) -> Result<Value, MethodErr> {
    let now_ms = crate::platform::clock_now_ns() / 1_000_000;
    let id = role
        .lock()
        .send_now(now_ms, &args.to, &args.body, args.ucs2)?;
    Ok(json!({ "id": id.0 }))
}

fn sms_delete(args: SmsKindIdArgs, store: &dyn Storage) -> Result<Value, MethodErr> {
    store.delete(args.kind, args.id)?;
    Ok(json!({ "ok": true }))
}

fn ussd_list(args: UssdListArgs, store: &dyn Storage) -> Result<Value, MethodErr> {
    let filter = Filter {
        since_ms: args.since_ms,
        ..Filter::default()
    };
    list_log(store, LogKind::Ussd, &filter, args.limit)
}

fn ussd_status_json(v: &UssdStatusView) -> Result<Value, MethodErr> {
    serde_json::to_value(v).map_err(|source| MethodErr::EncodeUssdStatus {
        session_id: v.session_id,
        source,
    })
}

fn serving_cell_json(c: Option<&ServingCell>) -> serde_json::Map<String, Value> {
    let mut m = serde_json::Map::new();
    let Some(c) = c else { return m };
    if let Some(p) = c.plmn() {
        m.insert("plmn".into(), Value::String(format!("{p}")));
    }
    if let Some(t) = c.tac() {
        m.insert("tac".into(), Value::Number((t as i64).into()));
    }
    if let Some(id) = c.cell_id() {
        m.insert("cell_id".into(), Value::Number((id as i64).into()));
    }
    if let Some(act) = c.act() {
        m.insert("act".into(), Value::Number((act as i64).into()));
    }
    if let Some(op) = c.operator() {
        m.insert("operator".into(), Value::String(op.into()));
    }
    m
}

fn extend_with_pdp(m: &mut serde_json::Map<String, Value>, p: Option<&PdpContext>, now_ms: u64) {
    let Some(p) = p else { return };
    m.insert("pdp_cid".into(), Value::Number((p.cid() as i64).into()));
    let active = p.activated_at_ms().is_some();
    m.insert("pdp_active".into(), Value::Bool(active));
    if let Some(addr) = p.ipv4() {
        m.insert("ipv4".into(), Value::String(addr.into()));
    }
    if let Some(addr) = p.ipv6() {
        m.insert("ipv6".into(), Value::String(addr.into()));
    }
    if let Some(uptime) = p.uptime_ms(now_ms) {
        m.insert(
            "session_uptime_s".into(),
            Value::Number(((uptime / 1000) as i64).into()),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use ubus::blobmsg::{lookup, BlobIter, BlobValue};

    /// Walk a built `BlobMsgTable` to its inner contents — the same
    /// stripped attribute-stream `dispatch_invoke` hands to method
    /// handlers, and the input shape `blobmsg_to_json` expects.
    fn table_contents(blob: &BlobMsgTable) -> &[u8] {
        BlobIter::new(blob.as_slice()).next().unwrap().payload
    }

    // --- Typed-args parsing (round-trip via blobmsg) ---------------

    fn parse<A: for<'de> Deserialize<'de>>(v: Value) -> Result<A, UbusError> {
        let blob = json_reply(&v).unwrap();
        parse_args::<A>(table_contents(&blob))
    }

    #[test]
    fn sms_list_args_default_when_empty() {
        let a: SmsListArgs = parse(json!({"modem": "modem0"})).unwrap();
        assert!(matches!(a.kind, LogKind::Inbox));
        assert_eq!(a.limit, 50);
        assert!(!a.unread_only);
    }

    #[test]
    fn sms_list_args_known_kind_values() {
        let a: SmsListArgs = parse(json!({"modem": "modem0", "kind": "outbox"})).unwrap();
        assert!(matches!(a.kind, LogKind::Outbox));
        let a: SmsListArgs = parse(json!({"modem": "modem0", "kind": "ussd"})).unwrap();
        assert!(matches!(a.kind, LogKind::Ussd));
    }

    #[test]
    fn sms_list_args_rejects_unknown_kind() {
        let e = parse::<SmsListArgs>(json!({"modem": "modem0", "kind": "drafts"})).unwrap_err();
        match e {
            UbusError::Method(s) => {
                assert!(s.contains("invalid args"), "{s}");
                assert!(s.contains("drafts"), "{s}");
                assert!(s.contains("inbox"), "{s}");
            }
            other => panic!("expected Method error, got {other:?}"),
        }
    }

    #[test]
    fn sms_list_args_rejects_wrong_kind_type() {
        let e = parse::<SmsListArgs>(json!({"modem": "modem0", "kind": 7})).unwrap_err();
        assert!(matches!(e, UbusError::Method(_)));
    }

    #[test]
    fn sms_list_args_rejects_string_limit() {
        let e = parse::<SmsListArgs>(json!({"modem": "modem0", "limit": "10"})).unwrap_err();
        match e {
            UbusError::Method(s) => {
                assert!(s.contains("invalid args"), "{s}");
                assert!(s.contains("string") && s.contains("usize"), "{s}");
            }
            other => panic!("expected Method error, got {other:?}"),
        }
    }

    #[test]
    fn sms_list_args_requires_modem() {
        // The multi-modem contract: `modem: <name>` is required on
        // every method except `modems_list`. Missing it must surface
        // as a Method error, not a default-modem fallback.
        let e = parse::<SmsListArgs>(json!({})).unwrap_err();
        match e {
            UbusError::Method(s) => assert!(s.contains("modem"), "{s}"),
            other => panic!("expected Method error, got {other:?}"),
        }
    }

    #[test]
    fn sms_list_args_silently_ignores_unknown_fields() {
        // Framework-injected metadata (e.g. LuCI rpcd's `ubus_rpc_session`
        // ACL token) and caller typos must not cause arg parsing to fail.
        let a: SmsListArgs = parse(json!({
            "modem": "modem0",
            "kinde": "inbox",
            "ubus_rpc_session": "00000000000000000000000000000000",
        }))
        .unwrap();
        assert!(matches!(a.kind, LogKind::Inbox));
    }

    #[test]
    fn sms_list_args_accepts_filter_fields() {
        let a: SmsListArgs = parse(json!({
            "modem": "modem0",
            "from": "+1",
            "from_prefix": "+1",
            "body_contains": "hi",
            "since_ms": 1_700_000_000_000u64,
            "unread_only": true,
        }))
        .unwrap();
        let f = a.into_filter();
        assert!(f.unread_only);
        assert_eq!(f.since_ms, Some(1_700_000_000_000u64));
        assert_eq!(f.from.as_deref(), Some("+1"));
    }

    #[test]
    fn sms_send_args_requires_to_and_body() {
        let e = parse::<SmsSendArgs>(json!({"modem": "modem0", "body": "hi"})).unwrap_err();
        match e {
            UbusError::Method(s) => assert!(s.contains("to"), "{s}"),
            other => panic!("expected Method error, got {other:?}"),
        }
        let e = parse::<SmsSendArgs>(json!({"modem": "modem0", "to": "+1"})).unwrap_err();
        match e {
            UbusError::Method(s) => assert!(s.contains("body"), "{s}"),
            other => panic!("expected Method error, got {other:?}"),
        }
    }

    #[test]
    fn sms_send_args_requires_modem() {
        let e = parse::<SmsSendArgs>(json!({"to": "+1", "body": "hi"})).unwrap_err();
        match e {
            UbusError::Method(s) => assert!(s.contains("modem"), "{s}"),
            other => panic!("expected Method error, got {other:?}"),
        }
    }

    #[test]
    fn sms_send_args_rejects_string_ucs2() {
        let e = parse::<SmsSendArgs>(
            json!({"modem": "modem0", "to": "+1", "body": "hi", "ucs2": "true"}),
        )
        .unwrap_err();
        match e {
            UbusError::Method(s) => {
                assert!(s.contains("invalid args"), "{s}");
                assert!(s.contains("boolean"), "{s}");
            }
            other => panic!("expected Method error, got {other:?}"),
        }
    }

    #[test]
    fn sms_send_args_default_ucs2_false() {
        let a: SmsSendArgs = parse(json!({"modem": "modem0", "to": "+1", "body": "hi"})).unwrap();
        assert!(!a.ucs2);
    }

    #[test]
    fn sms_kind_id_args_requires_id() {
        let e = parse::<SmsKindIdArgs>(json!({"modem": "modem0", "kind": "inbox"})).unwrap_err();
        match e {
            UbusError::Method(s) => assert!(s.contains("id"), "{s}"),
            other => panic!("expected Method error, got {other:?}"),
        }
    }

    #[test]
    fn sms_kind_id_args_accepts_bare_id() {
        let a: SmsKindIdArgs = parse(json!({"modem": "modem0", "id": 42})).unwrap();
        assert!(matches!(a.kind, LogKind::Inbox));
        assert_eq!(a.id.0, 42);
    }

    #[test]
    fn modem_arg_requires_modem_field() {
        let e = parse::<ModemArg>(json!({})).unwrap_err();
        match e {
            UbusError::Method(s) => assert!(s.contains("modem"), "{s}"),
            other => panic!("expected Method error, got {other:?}"),
        }
        let a: ModemArg = parse(json!({"modem": "modem0"})).unwrap();
        assert_eq!(a.modem, "modem0");
    }

    // --- Encoder symmetry ------------------------------------------

    #[test]
    fn blobmsg_to_json_empty_buf_is_empty_object() {
        assert_eq!(blobmsg_to_json(&[]).unwrap(), json!({}));
    }

    #[test]
    fn json_reply_round_trips_scalars_and_arrays() {
        let v = json!({
            "i": 7,
            "s": "hi",
            "b": true,
            "n": Value::Null,
            "arr": [1, 2, 3],
            "nested": {"k": "v"}
        });
        let blob = json_reply(&v).unwrap();
        let decoded = blobmsg_to_json(table_contents(&blob)).unwrap();
        assert_eq!(decoded.get("i").and_then(|x| x.as_i64()), Some(7));
        assert_eq!(decoded.get("s").and_then(|x| x.as_str()), Some("hi"));
        assert_eq!(decoded.get("b").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(decoded.get("n"), Some(&Value::Null));
        assert_eq!(
            decoded
                .get("arr")
                .and_then(|x| x.as_array())
                .map(|a| a.len()),
            Some(3)
        );
        assert_eq!(
            decoded
                .get("nested")
                .and_then(|x| x.get("k"))
                .and_then(|x| x.as_str()),
            Some("v")
        );
    }

    #[test]
    fn json_reply_u64_high_bit_clamps_like_json_c() {
        let v = json!({"big": (u64::MAX)});
        let blob = json_reply(&v).unwrap();
        let decoded = blobmsg_to_json(table_contents(&blob)).unwrap();
        assert_eq!(decoded.get("big").and_then(|x| x.as_i64()), Some(i64::MAX));
    }

    #[test]
    fn json_reply_null_round_trips_as_null() {
        let blob = json_reply(&json!({"n": null})).unwrap();
        let contents = table_contents(&blob);
        assert_eq!(contents, &[0x80, 0, 0, 0x08, 0, 1, b'n', 0]);
        assert_eq!(blobmsg_to_json(contents).unwrap(), json!({"n": null}));
    }

    #[test]
    fn blobmsg_to_json_rejects_non_finite_double() {
        let table = BlobMsgTable::build(|builder| builder.put_double(Some("x"), f64::NAN));
        assert!(matches!(
            blobmsg_to_json(table_contents(&table)),
            Err(UbusError::Malformed("non-finite double in blobmsg"))
        ));
    }

    #[test]
    fn json_reply_double_round_trips() {
        let v = json!({"v": 2.5, "negative": -0.5});
        let blob = json_reply(&v).unwrap();
        let buf = table_contents(&blob);
        let value = lookup(buf, "v").unwrap();
        assert_eq!(value.ty, ubus::blobmsg::BlobType::Double);
        assert_eq!(value.value().unwrap(), BlobValue::Double(2.5));
        assert_eq!(
            lookup(buf, "negative").unwrap().value().unwrap(),
            BlobValue::Double(-0.5)
        );
        let decoded = blobmsg_to_json(table_contents(&blob)).unwrap();
        assert_eq!(decoded.get("v").and_then(|x| x.as_f64()), Some(2.5));
        assert_eq!(decoded.get("negative").and_then(|x| x.as_f64()), Some(-0.5));
    }

    #[test]
    fn json_reply_preserves_integral_vs_fractional_number_kinds() {
        let v: Value = serde_json::from_str(r#"{"integer":2,"double":2.0}"#).unwrap();
        let blob = json_reply(&v).unwrap();
        let buf = table_contents(&blob);
        assert!(matches!(
            lookup(buf, "integer").unwrap().value().unwrap(),
            BlobValue::Int32(2) | BlobValue::Int64(2)
        ));
        assert_eq!(
            lookup(buf, "double").unwrap().value().unwrap(),
            BlobValue::Double(2.0)
        );
    }

    #[test]
    fn json_reply_blobmsg_lookup_finds_keys() {
        let blob = json_reply(&json!({"pong": true, "id": 42})).unwrap();
        let buf = table_contents(&blob);
        let pong = lookup(buf, "pong").unwrap().value().unwrap();
        match pong {
            BlobValue::Int8(b) => assert_eq!(b, 1),
            other => panic!("unexpected pong value: {other:?}"),
        }
        let id = lookup(buf, "id").unwrap().value().unwrap();
        match id {
            BlobValue::Int32(n) => assert_eq!(n, 42),
            BlobValue::Int64(n) => assert_eq!(n, 42),
            other => panic!("unexpected id value: {other:?}"),
        }
    }

    #[test]
    fn message_serde_shape_matches_sms_cli() {
        // The ubus reply shape and the `cellctl sms` JSONL output
        // share `Message::Serialize` so a wire-format change in one
        // can't drift from the other.
        let m = sms::model::Message {
            id: MessageId(7),
            ts_unix_ms: 1_700_000_000_000,
            direction: sms::model::Direction::In,
            peer: "+14155551212".into(),
            body: "hello".into(),
            raw_pdu_hex: alloc::string::String::new(),
            dcs: 0,
            status: sms::model::Status::Received,
            modem_index: None,
            concat: None,
            tags: alloc::vec::Vec::new(),
        };
        let v = message_json(&m).unwrap();
        assert_eq!(v.get("id").and_then(|x| x.as_u64()), Some(7));
        assert_eq!(v.get("direction").and_then(|x| x.as_str()), Some("in"));
        assert_eq!(
            v.get("status")
                .and_then(|x| x.get("kind"))
                .and_then(|x| x.as_str()),
            Some("received")
        );
    }

    #[test]
    fn serving_cell_json_empty_when_none() {
        assert!(serving_cell_json(None).is_empty());
    }

    #[test]
    fn ussd_send_args_default_dcs_and_timeout() {
        let a: UssdSendArgs = parse(json!({"modem": "modem0", "code": "*100#"})).unwrap();
        assert_eq!(a.validated_dcs().unwrap(), USSD_DEFAULT_DCS);
        assert_eq!(a.effective_timeout_ms(), USSD_DEFAULT_TIMEOUT_MS);
        assert_eq!(a.code, "*100#");
    }

    /// Regression: LuCI's `rpc.declare` sends positional args that
    /// weren't passed as JSON `null`. Whether that arrives at the
    /// daemon as `null` (rpcd passthrough) or `""` (blobmsg's null
    /// substitution), the default must apply. Without this, every
    /// USSD send from the LuCI frontend failed with "invalid type:
    /// null, expected u8" and the polling loop got `{}` + undefined
    /// session_id → infinite poll storm (see sms.js fix).
    #[test]
    fn ussd_send_args_null_dcs_and_timeout_map_to_defaults() {
        let a: UssdSendArgs = parse(json!({
            "modem": "modem0",
            "code": "*100#",
            "timeout_ms": Value::Null,
            "dcs": Value::Null,
        }))
        .unwrap();
        assert_eq!(a.validated_dcs().unwrap(), USSD_DEFAULT_DCS);
        assert_eq!(a.effective_timeout_ms(), USSD_DEFAULT_TIMEOUT_MS);
    }

    /// Belt-and-braces: timeout_ms = 0 is meaningless (USSD round-trip
    /// would immediately time out) and almost certainly a client bug,
    /// so it also maps to default. Keeps the surface area small.
    #[test]
    fn ussd_send_args_zero_timeout_maps_to_default() {
        let a: UssdSendArgs = parse(json!({
            "modem": "modem0",
            "code": "*100#",
            "timeout_ms": 0,
        }))
        .unwrap();
        assert_eq!(a.effective_timeout_ms(), USSD_DEFAULT_TIMEOUT_MS);
    }

    /// Upper clamp: a huge client-supplied timeout (u32::MAX ≈ 49 days)
    /// must not park a Pending session that occupies a cap slot and
    /// captures the next carrier reply. Values above the max clamp to
    /// it; values at or below pass through unchanged.
    #[test]
    fn ussd_send_args_huge_timeout_clamps_to_max() {
        let a: UssdSendArgs = parse(json!({
            "modem": "modem0",
            "code": "*100#",
            "timeout_ms": u32::MAX,
        }))
        .unwrap();
        assert_eq!(a.effective_timeout_ms(), USSD_MAX_TIMEOUT_MS);
        let a: UssdSendArgs = parse(json!({
            "modem": "modem0",
            "code": "*100#",
            "timeout_ms": USSD_MAX_TIMEOUT_MS,
        }))
        .unwrap();
        assert_eq!(a.effective_timeout_ms(), USSD_MAX_TIMEOUT_MS);
        let a: UssdSendArgs = parse(json!({
            "modem": "modem0",
            "code": "*100#",
            "timeout_ms": 30_000,
        }))
        .unwrap();
        assert_eq!(a.effective_timeout_ms(), 30_000);
    }

    /// The AT+CUSD request body is always GSM-7 packed, so a dcs other
    /// than 0/15 would produce a self-contradictory AT command (e.g.
    /// dcs=72 claims UCS-2 over a GSM-7 body). Reject at the boundary
    /// with the same `invalid args:` shape other arg errors use; 0 and
    /// 15 still pass.
    #[test]
    fn ussd_send_args_non_gsm7_dcs_rejected() {
        for dcs in [17u8, 72, 255] {
            let a: UssdSendArgs = parse(json!({
                "modem": "modem0",
                "code": "*100#",
                "dcs": dcs,
            }))
            .unwrap();
            match a.validated_dcs() {
                Err(UbusError::Method(s)) => {
                    assert!(s.contains("invalid args"), "dcs={dcs}: {s}");
                    assert!(s.contains(&format!("dcs {dcs}")), "dcs={dcs}: {s}");
                }
                other => panic!("dcs={dcs}: expected Method error, got {other:?}"),
            }
        }
        for dcs in [0u8, 15] {
            let a: UssdSendArgs = parse(json!({
                "modem": "modem0",
                "code": "*100#",
                "dcs": dcs,
            }))
            .unwrap();
            assert_eq!(a.validated_dcs().unwrap(), dcs);
        }
    }

    /// `session_id` stays REQUIRED — silently defaulting it would let
    /// the missing-session_id bug return: callers polling for any
    /// in-flight session would get a back-channel "first pending"
    /// rather than an error. The blobmsg round-trip maps null to ""
    /// so the wire-level error here is "invalid type: string ...,
    /// expected u64"; we assert on parse-fail rather than the exact
    /// message so a future blobmsg refactor doesn't break this.
    #[test]
    fn ussd_status_args_null_session_id_still_rejected() {
        let r = parse::<UssdStatusArgs>(json!({
            "modem": "modem0",
            "session_id": Value::Null,
        }));
        assert!(
            matches!(r, Err(UbusError::Method(_))),
            "null session_id must be rejected, got: {r:?}"
        );
    }

    /// As above but bypassing the blobmsg round-trip so we exercise
    /// the JSON-null path directly — that's the shape production
    /// rpcd actually delivered (per debug log capture). Without the
    /// lenient deserializer the request would fail with "invalid
    /// type: null, expected u8" and the LuCI USSD flow would be
    /// broken end-to-end.
    #[test]
    fn ussd_send_args_raw_json_null_maps_to_defaults() {
        let a: UssdSendArgs = serde_json::from_value(json!({
            "modem": "modem0",
            "code": "*100#",
            "timeout_ms": Value::Null,
            "dcs": Value::Null,
        }))
        .unwrap();
        assert_eq!(a.validated_dcs().unwrap(), USSD_DEFAULT_DCS);
        assert_eq!(a.effective_timeout_ms(), USSD_DEFAULT_TIMEOUT_MS);
    }

    /// Garbage strings still error — we only collapse the two
    /// observed "looks like missing" shapes (null and "") to default.
    /// A literal string like "abc" or "fifteen" is a client bug we
    /// want to surface, not a default.
    #[test]
    fn ussd_send_args_non_numeric_string_dcs_rejected() {
        let r: Result<UssdSendArgs, _> = serde_json::from_value(json!({
            "modem": "modem0",
            "code": "*100#",
            "dcs": "fifteen",
        }));
        assert!(r.is_err(), "non-numeric string dcs must be rejected");
    }

    #[test]
    fn ussd_send_args_requires_modem_and_code() {
        let e = parse::<UssdSendArgs>(json!({"code": "*100#"})).unwrap_err();
        match e {
            UbusError::Method(s) => assert!(s.contains("modem"), "{s}"),
            other => panic!("expected Method err, got {other:?}"),
        }
        let e = parse::<UssdSendArgs>(json!({"modem": "modem0"})).unwrap_err();
        match e {
            UbusError::Method(s) => assert!(s.contains("code"), "{s}"),
            other => panic!("expected Method err, got {other:?}"),
        }
    }

    #[test]
    fn ussd_status_args_requires_session_id() {
        let e = parse::<UssdStatusArgs>(json!({"modem": "modem0"})).unwrap_err();
        match e {
            UbusError::Method(s) => assert!(s.contains("session_id"), "{s}"),
            other => panic!("expected Method err, got {other:?}"),
        }
        let a: UssdStatusArgs = parse(json!({"modem": "modem0", "session_id": 7u64})).unwrap();
        assert_eq!(a.session_id, 7);
    }

    #[test]
    fn ussd_list_args_defaults_limit() {
        let a: UssdListArgs = parse(json!({"modem": "modem0"})).unwrap();
        assert_eq!(a.limit, 50);
        assert_eq!(a.since_ms, None);
    }

    /// Regression: LuCI sends `since_ms` as a trailing positional arg
    /// that lands as null or (via blobmsg) `""`. Without the lenient
    /// decoder on `since_ms`, the `""` shape fails plain `Option<u64>`
    /// deserialization and breaks the list poll — the same bug class as
    /// USSD's `dcs`. Both list args must collapse null/empty to `None`.
    #[test]
    fn list_args_null_and_empty_since_ms_map_to_none() {
        let u: UssdListArgs = parse(json!({"modem": "modem0", "since_ms": Value::Null})).unwrap();
        assert_eq!(u.since_ms, None);
        let u: UssdListArgs = parse(json!({"modem": "modem0", "since_ms": ""})).unwrap();
        assert_eq!(u.since_ms, None);
        let s: SmsListArgs = parse(json!({"modem": "modem0", "since_ms": ""})).unwrap();
        assert_eq!(s.since_ms, None);
        // A real value still flows through.
        let s: SmsListArgs = parse(json!({"modem": "modem0", "since_ms": 42})).unwrap();
        assert_eq!(s.since_ms, Some(42));
    }

    #[test]
    fn ussd_delete_args_requires_modem_and_id() {
        let e = parse::<UssdDeleteArgs>(json!({"id": 1})).unwrap_err();
        match e {
            UbusError::Method(s) => assert!(s.contains("modem"), "{s}"),
            other => panic!("expected Method err, got {other:?}"),
        }
        let a: UssdDeleteArgs = parse(json!({"modem": "modem0", "id": 4u64})).unwrap();
        assert_eq!(a.id.0, 4);
    }
}
