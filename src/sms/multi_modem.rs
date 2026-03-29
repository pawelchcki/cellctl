//! Per-modem entry the daemon's main loop iterates over.
//!
//! The single-modem path is structurally a one-entry `Vec<ModemEntry>`;
//! multi-modem deployments build one entry per `[[modem]]`. Each
//! entry owns its own `Arc<Mutex<SmsRole<...>>>` so per-modem ubus
//! handlers don't contend with each other.
//!
//! Lookups go through [`require_by_name`] which returns
//! `UbusError::Method` on miss. There is intentionally no implicit
//! "first modem" fallback — every ubus method except `modems_list`
//! requires an explicit `modem: <name>` arg from the caller. Avoids
//! the "which modem did that hit?" footgun on multi-modem boxes.

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;

use spin::Mutex;
use ubus::error::UbusError;

use sms::storage::Storage;

use crate::collector::config::SessionConfig;
use crate::collector::sweep::SweepConfig;
use crate::platform::tty::TtyTransport;
use crate::sms::daemon_role::SmsRole;

/// One modem the daemon supervises. Owns its own role lock, sweep
/// config, and SMS store so per-modem reconcile / collector / SMS
/// handlers stay independent. IP plane goes out via netifd: when the
/// `proto_attach` ubus method binds a netifd interface to this modem,
/// the bound iface name lands in `proto_iface`; the collector sweep
/// then publishes addr/route/dns to `network.interface.<iface>` over
/// ubus on every PDP-state change.
pub struct ModemEntry {
    /// Operator-visible name, e.g. `modem0`. Used as the `modem`
    /// arg on ubus calls.
    pub name: String,
    pub role: Arc<Mutex<SmsRole<TtyTransport>>>,
    pub session_cfg: SessionConfig,
    pub sweep_cfg: SweepConfig,
    pub tty: String,
    pub baud: u32,
    /// Per-modem SMS storage. Inbox / outbox / USSD logs live under
    /// `{state_dir}/{name}/sms/` so multi-modem deployments can't
    /// interleave messages from different SIMs into the same JSONL.
    pub store: Arc<dyn Storage>,
    /// Snapshot of the last `IpPlane` we successfully published. The
    /// daemon main loop's `drain_and_publish` short-circuits when
    /// the next plane equals this — saves the connect+HELLO+LOOKUP
    /// +INVOKE round-trip on the steady-state common case (sweep
    /// re-emitting identical state every 30 s).
    pub last_published: Mutex<Option<crate::platform::netifd_ubus::IpPlane>>,
}

impl ModemEntry {
    /// netifd interface bound to this modem via `proto_attach`. The
    /// `Arc` lives on `sweep_cfg`; this is just a convenience reader
    /// for the daemon main loop and ubus method handlers.
    pub fn proto_iface(&self) -> &Arc<Mutex<Option<String>>> {
        &self.sweep_cfg.proto_iface
    }

    /// Outbound publish mailbox. The collector sweep drops the
    /// desired `IpPlane` into the `Arc` on `sweep_cfg`; the daemon
    /// main loop drains it AFTER releasing this entry's
    /// `role.lock()` so the ubus round-trip to netifd doesn't block
    /// SMS handlers / AT URC processing / control-plane ubus
    /// methods on a slow broker. Latest-write-wins semantics: if
    /// the sweep stashes plane A and the loop hasn't drained yet,
    /// plane B from the next sweep supersedes A — the older plane
    /// was already obsolete.
    pub fn pending_plane(&self) -> &Arc<Mutex<Option<crate::platform::netifd_ubus::IpPlane>>> {
        &self.sweep_cfg.pending_plane
    }
}

/// Look up an entry by name. On miss returns `UbusError::Method` so
/// the dispatcher reports STATUS=-3 with a legible breadcrumb to the
/// caller (the only way a typo in `--modem=` shows up).
pub fn require_by_name<'a>(
    entries: &'a [ModemEntry],
    name: &str,
) -> Result<&'a ModemEntry, UbusError> {
    entries
        .iter()
        .find(|e| e.name == name)
        .ok_or_else(|| UbusError::Method(format!("unknown modem: {name}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn require_by_name_unknown_returns_method_err() {
        // Empty fixture is enough to exercise the miss path without
        // having to construct a real `SmsRole<TtyTransport>` (which
        // would need a platform TTY open this test process can't
        // satisfy). A live happy-path test runs against a populated
        // `Vec<ModemEntry>` in `tests/daemon_ubus.rs`.
        let entries: alloc::vec::Vec<ModemEntry> = alloc::vec::Vec::new();
        match require_by_name(&entries, "modem0") {
            Err(UbusError::Method(s)) => assert!(s.contains("unknown modem"), "{s}"),
            Ok(_) => panic!("expected Method err, got Ok"),
            Err(other) => panic!("expected Method err, got {other:?}"),
        }
    }
}
