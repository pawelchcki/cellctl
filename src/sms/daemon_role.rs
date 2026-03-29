//! SMS role for the single `cellctl daemon` process.
//!
//! Cold-start drains the modem's stored inbox once via `+CMGL=4`; the
//! URC reactor (`crate::sms::urc_handlers` + `urc_queue`) then pushes
//! parsed `+CMTI:` / `+CMT:` / `+CDS:` / `+CUSD:` events onto a
//! drop-oldest queue that `tick` persists. URC → inbox.jsonl latency is
//! bounded by `DRAIN_SLICE` rather than `POLL_INTERVAL`.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::time::Duration;

use at_codec::command::PreconditionMask;
use at_codec::commands::cnum::CnumQuery;
use at_codec::commands::creg::CregQuery;
use at_codec::commands::cusd::CusdSet;
use at_codec::urc::Urc;
use at_engine::session::Session;
use at_engine::transport::Transport;

use sms::api::{
    decode_inbound, decode_status_report, move_from_modem, send_built_with, Submission,
};
use sms::encode::build_submits_with;
use sms::error::SmsErr;
use sms::metrics::Telemetry;
use sms::model::{Direction, LogKind, Message, MessageId, MessageRecord, Status};
use sms::modem::ModemBus;
use sms::storage::Storage;

use crate::collector::config::SessionConfig;
use crate::collector::pdp::PdpContext;
use crate::collector::serving_cell::ServingCell;
use crate::engine::bringup::{
    fm350_default, BringupOrchestrator, BringupOutcome, PlatformClock, SessionState,
};
use crate::sms::bringup_reconciler::{BringupReconciler, ReconcileDecision};
use crate::sms::session_modem::{
    cusd_m_failure_reason, decode_ussd_text, SessionModemBus, BARE_CUSD_FABRICATED_DCS,
};
use crate::sms::telemetry_adapter::OBSERVE_SMS_TELEMETRY;
use crate::sms::urc_queue;

/// Default DCS for `AT+CUSD=1,"<hex>",<dcs>`: 15 is the wildcard "carrier
/// picks" value matching what `cellctl ussd send` already uses.
pub const USSD_DEFAULT_DCS: u8 = 15;
/// Default async-USSD timeout. 15 s comfortably exceeds the longest
/// carrier round-trip observed (Play PL ~7 s) while keeping LuCI's
/// pending-status window finite.
pub const USSD_DEFAULT_TIMEOUT_MS: u32 = 15_000;
/// Upper clamp on client-supplied USSD timeouts. Without it a caller
/// passing u32::MAX (~49 days) parks a Pending session that occupies a
/// [`USSD_MAX_PENDING`] slot, suppresses the stale-CUSD flush, and
/// captures the next carrier reply. 60 s matches `CusdSet`'s own meta
/// timeout — no carrier round-trip legitimately outlives it.
pub const USSD_MAX_TIMEOUT_MS: u32 = 60_000;
/// How long a completed USSD session lingers in memory after Done /
/// Failed / TimedOut, so a slow LuCI poller still picks up the result.
const USSD_COMPLETED_GRACE_MS: u64 = 60_000;
/// Per-modem in-flight USSD session cap. Carriers serialise USSD per
/// session, so this is mostly a runaway-script guard.
pub const USSD_MAX_PENDING: usize = 8;

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum UssdSessionStatus {
    Pending,
    Done,
    Failed { reason: String },
    TimedOut,
}

#[derive(Clone, Debug)]
struct UssdSession {
    id: u64,
    code: String,
    started_at_ms: u64,
    timeout_ms: u32,
    /// Set on Done / Failed / TimedOut; drives the 60 s GC.
    completed_at_ms: Option<u64>,
    status: UssdSessionStatus,
    response_text: Option<String>,
    response_dcs: Option<u8>,
    response_stat: Option<u8>,
}

/// Caller-visible USSD session snapshot. `text` / `dcs` / `stat` are
/// populated once the response (or timeout) lands.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct UssdStatusView {
    pub session_id: u64,
    pub code: String,
    #[serde(flatten)]
    pub status: UssdSessionStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dcs: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stat: Option<u8>,
}

pub struct SmsRole<T: Transport> {
    bus: SessionModemBus<T>,
    store: Arc<dyn Storage>,
    /// `None` until a CEREG/COPS query (or other URC path) has updated
    /// it; the URC handler that wires this in lives on top of this
    /// branch, so for now the field is the read seam the ubus
    /// `modems_list` / `status_serving_cell` methods consume.
    serving_cell: Option<ServingCell>,
    /// PDP-context cache (CID=1, the default Internet APN). `None`
    /// until the first sweep observes it; after that, kept up-to-date
    /// (or marked inactive) by `run_collector_sweep`.
    pdp: Option<PdpContext>,
    /// TP-UDH concatenation reference (3GPP 23.040 §9.2.3.24.1); bumped
    /// only on submit success so pre-submit failures don't burn a value.
    concat_ref: u8,
    /// Backoff + terminal-failure tracker for the bringup reconciler.
    reconciler: BringupReconciler,
    /// Subscriber's own MSISDN as read from `+CNUM` at bootstrap.
    /// `None` if the SIM has none provisioned (common on EU prepaid)
    /// or if the query failed — both surface to LuCI as "no MSISDN".
    msisdn: Option<String>,
    /// In-flight + recently-completed async USSD sessions, keyed by id.
    /// FIFO match order is preserved by iterating sorted keys; carriers
    /// already serialise USSD per session so realistically only one is
    /// ever truly in flight at a time.
    pending_ussd: BTreeMap<u64, UssdSession>,
    next_ussd_id: u64,
}

impl<T: Transport> SmsRole<T> {
    pub fn new(bus: SessionModemBus<T>, store: Arc<dyn Storage>) -> Self {
        Self {
            bus,
            store,
            serving_cell: None,
            pdp: None,
            concat_ref: 0,
            reconciler: BringupReconciler::new(),
            msisdn: None,
            pending_ussd: BTreeMap::new(),
            next_ussd_id: 0,
        }
    }

    pub fn msisdn(&self) -> Option<&str> {
        self.msisdn.as_deref()
    }

    pub fn last_serving_cell(&self) -> Option<&ServingCell> {
        self.serving_cell.as_ref()
    }

    pub fn update_serving_cell(&mut self, cell: ServingCell) {
        self.serving_cell = Some(cell);
    }

    pub fn last_pdp_context(&self) -> Option<&PdpContext> {
        self.pdp.as_ref()
    }

    /// Without periodic sweep ticks `last_serving_cell()` stays `None`
    /// and `status_serving_cell` reports `available: false` even on a
    /// registered modem — the URC-driven SMS tick never queries
    /// registration on its own.
    pub fn run_collector_sweep(&mut self, cfg: &crate::collector::sweep::SweepConfig) {
        let mut cell = self.serving_cell.take().unwrap_or_default();
        let mut pdp = self.pdp.take().unwrap_or_else(|| PdpContext::new(1));
        let now_ms = crate::platform::clock_now_unix_ms();
        crate::collector::sweep::run_one(
            cfg,
            self.bus.session_mut(),
            &mut cell,
            Some(&mut pdp),
            now_ms,
            None,
        );
        self.serving_cell = Some(cell);
        self.pdp = Some(pdp);
    }

    /// One-shot at startup: `+CEREG=2` so later `+CEREG?` carries
    /// `<tac>/<ci>/<AcT>`, and a numeric `+COPS?` to capture the PLMN
    /// (alpha-format readouts don't carry it).
    pub fn run_collector_bootstrap(&mut self) {
        let mut cell = self.serving_cell.take().unwrap_or_default();
        crate::collector::sweep::bootstrap(self.bus.session_mut(), &mut cell);
        self.serving_cell = Some(cell);
        // Best-effort MSISDN. Many SIMs return `+CNUM:` with an empty
        // number or no `+CNUM` at all — both decode as `None` and
        // surface to LuCI's modem picker as "no MSISDN". A dispatch
        // error here is non-fatal: cellctl runs fine without it.
        if let Ok(num) = self.bus.session_mut().dispatch(&CnumQuery) {
            self.msisdn = num;
        }
    }

    /// `now_ms` must use the same wall-clock the reconciler's backoff
    /// arithmetic was fed.
    pub fn run_bringup_reconcile(
        &mut self,
        cfg: &SessionConfig,
        now_ms: u64,
    ) -> Option<BringupOutcome> {
        if self.reconciler.decide(self.pdp.as_ref(), now_ms) == ReconcileDecision::Skip {
            return None;
        }
        let recipe = fm350_default(cfg);
        let outcome = BringupOrchestrator::new(&recipe, PlatformClock).run(self.bus.session_mut());
        self.reconciler.record_outcome(&outcome, now_ms);

        let outcome_tag = match &outcome.state {
            SessionState::Up(_) => "up",
            SessionState::Skipped(_) => "skipped",
            SessionState::Failed(_) => "failed",
            _ => "other",
        };
        crate::metric_counter!(
            "cellctl.modem.bearer.bringup.attempts",
            1i64;
            outcome = outcome_tag
        );
        crate::metric_gauge!(
            "cellctl.modem.bearer.bringup.failures_consecutive",
            self.reconciler.consecutive_failures() as i64
        );

        Some(outcome)
    }

    /// Does NOT dispatch any AT commands — only clears backoff state,
    /// keeping `bringup_now` ubus calls' role-lock hold time to
    /// microseconds.
    pub fn force_bringup_reconcile(&mut self) {
        self.reconciler.force();
    }

    /// Cached `ServingCell`/`PdpContext` survive (still last-known-good),
    /// but precondition bits and reconciler state are cleared — the
    /// modem may have rebooted while the TTY was being re-opened.
    pub fn handle_transport_failure<F, E>(&mut self, factory: F) -> Result<(), E>
    where
        F: FnOnce() -> Result<Session<T>, E>,
    {
        let new = match factory() {
            Ok(s) => s,
            Err(e) => {
                crate::metric_counter!(
                    "cellctl.modem.transport.reopen", 1i64;
                    outcome = "failed"
                );
                return Err(e);
            }
        };
        self.bus.replace_session(new);
        // Modem may have rebooted while we were re-opening; drop every
        // precondition bit so the next dispatch re-proves them rather
        // than going by a stale cached state.
        let mask = PreconditionMask::SIM_READY
            .union(PreconditionMask::REGISTERED)
            .union(PreconditionMask::PDP_ACTIVE);
        self.bus.session_mut().state().clear(mask);
        self.reconciler = BringupReconciler::new();
        crate::metric_counter!(
            "cellctl.modem.transport.reopen", 1i64;
            outcome = "ok"
        );
        Ok(())
    }

    pub fn send_now(
        &mut self,
        now_ms: u64,
        to: &str,
        body: &str,
        force_ucs2: bool,
    ) -> Result<MessageId, SmsErr> {
        let pdus = build_submits_with(to, body, self.concat_ref, force_ucs2)?;
        let r = send_built_with(
            self.store.as_ref(),
            &mut self.bus,
            &OBSERVE_SMS_TELEMETRY,
            now_ms,
            Submission {
                to,
                body,
                pdus: &pdus,
            },
        );
        if r.is_ok() {
            self.concat_ref = self.concat_ref.wrapping_add(1);
        }
        r
    }

    /// Fire `AT+CUSD=1,"<hex>",<dcs>` and register an in-memory
    /// session — but DO NOT wait for the `+CUSD:` URC. The carrier
    /// round-trip can take 5–15 s; the daemon's ubus dispatch loop must
    /// stay responsive. The URC lands later via `handle_cusd_urc` from
    /// the normal `tick_one_slice` drain.
    ///
    /// Returns the assigned session id; LuCI polls `ussd_status` until
    /// the entry's state flips out of `Pending`.
    pub fn ussd_dispatch_async(
        &mut self,
        code: &str,
        dcs: u8,
        timeout_ms: u32,
    ) -> Result<u64, SmsErr> {
        let in_flight = self
            .pending_ussd
            .values()
            .filter(|s| matches!(s.status, UssdSessionStatus::Pending))
            .count();
        if in_flight >= USSD_MAX_PENDING {
            return Err(SmsErr::BadArg("too many in-flight USSD sessions"));
        }

        // Pre-flight: read +CREG. If the network granted only an
        // SMS-over-SGs CS attach (stat ∈ {6, 7} per 3GPP TS 27.007
        // §7.2 — "SMS only" home/roaming), USSD has no transport and
        // the carrier will silently drop the request. Without this
        // check the caller waits the full 15 s for a +CUSD URC that's
        // never coming. Discovered on Orange + Play prepaid LTE SIMs.
        //
        // CREG-query failure is best-effort (counter only) so a CREG-
        // less firmware doesn't block USSD on networks where the
        // field would otherwise have allowed it; the dispatch +
        // timeout path stays the ultimate safety net.
        let preflight = match self.bus.session_mut().dispatch(&CregQuery) {
            Ok(creg) => Some(creg),
            Err(_) => {
                OBSERVE_SMS_TELEMETRY.counter(
                    "cellctl.modem.ussd.preflight_creg_unavailable",
                    1,
                    &[],
                );
                None
            }
        };
        ussd_preflight_decision(preflight.as_ref())?;

        // Flush stale `+CUSD:` left over from a prior CLI round-trip —
        // mirrors what the synchronous `session_modem::ussd` does. With
        // an async waiter, leaving the stale URC in the queue would
        // immediately resolve our brand-new session. Guarded so it only
        // runs when no async session is in flight (see the helper).
        self.flush_stale_cusd_if_idle();

        self.bus
            .session_mut()
            .dispatch(&CusdSet { n: 1, code, dcs })
            .map_err(|e| {
                OBSERVE_SMS_TELEMETRY.counter("cellctl.modem.ussd.send.err", 1, &[]);
                SmsErr::Modem(format!("{e}"))
            })?;
        OBSERVE_SMS_TELEMETRY.counter("cellctl.modem.ussd.send.ok", 1, &[]);

        // Stamp the session's birth AFTER the CREG pre-flight and the
        // CusdSet dispatch: those can burn seconds on a slow modem
        // (CusdSet's meta timeout is 60 s), and a caller-side timestamp
        // captured before them would birth the session with most of its
        // `timeout_ms` already spent — the first `service_pending_ussd`
        // tick could then mislabel it `timed_out`. Same wall-clock as
        // the tick/drain paths that later compute the deadline.
        let started_at_ms = crate::platform::clock_now_unix_ms();
        self.next_ussd_id = self.next_ussd_id.wrapping_add(1);
        let id = self.next_ussd_id;
        let session = UssdSession {
            id,
            code: code.to_string(),
            started_at_ms,
            timeout_ms,
            completed_at_ms: None,
            status: UssdSessionStatus::Pending,
            response_text: None,
            response_dcs: None,
            response_stat: None,
        };
        self.pending_ussd.insert(id, session);
        self.persist_ussd_query(started_at_ms, id, code);
        Ok(id)
    }

    /// Flush stale `+CUSD:` URCs left over from a prior synchronous CLI
    /// round-trip — but ONLY when no async session is in flight. While a
    /// session is `Pending` its carrier response may already be sitting
    /// in the queue, drained on a later tick; a blind discard would drop
    /// that real reply and force the session into a spurious timeout (or
    /// silently lose a network-initiated push). Returns the number of
    /// URCs discarded — `0` when a `Pending` session guards the queue.
    fn flush_stale_cusd_if_idle(&self) -> usize {
        let in_flight = self
            .pending_ussd
            .values()
            .any(|s| matches!(s.status, UssdSessionStatus::Pending));
        if in_flight {
            return 0;
        }
        let stale = urc_queue::discard_matching(|u| matches!(u, Urc::Cusd { .. }));
        if stale > 0 {
            OBSERVE_SMS_TELEMETRY.counter(
                "cellctl.modem.ussd.urc.stale_discarded",
                stale as i64,
                &[],
            );
        }
        stale
    }

    pub fn ussd_status_snapshot(&self, id: u64) -> Option<UssdStatusView> {
        self.pending_ussd.get(&id).map(|s| UssdStatusView {
            session_id: s.id,
            code: s.code.clone(),
            status: s.status.clone(),
            text: s.response_text.clone(),
            dcs: s.response_dcs,
            stat: s.response_stat,
        })
    }

    /// Replace the `cellctl.sms.urc.cusd_unhandled` drop with a
    /// real match-and-persist. Pops the oldest Pending session and
    /// transitions it to Done; if no pending session, persists the URC
    /// as standalone unsolicited Response (network-initiated push).
    fn handle_cusd_urc(&mut self, now_ms: u64, stat: u8, hex: &[u8], dcs: u8) {
        let text = match decode_ussd_text(hex, dcs) {
            Ok(t) => t,
            Err(e) => {
                let reason = e.reason_tag();
                OBSERVE_SMS_TELEMETRY.counter(
                    "cellctl.sms.urc.cusd_decode_err",
                    1,
                    &[("reason", reason)],
                );
                // The URC did arrive — it just didn't decode. Fail the
                // oldest Pending session now instead of returning and
                // letting it sit until `service_pending_ussd` reports a
                // (misattributed) `timed_out` up to `timeout_ms` later.
                let failed = self
                    .pending_ussd
                    .values_mut()
                    .find(|s| matches!(s.status, UssdSessionStatus::Pending))
                    .map(|s| {
                        s.status = UssdSessionStatus::Failed {
                            reason: reason.to_string(),
                        };
                        s.completed_at_ms = Some(now_ms);
                        s.id
                    });
                if let Some(id) = failed {
                    self.persist_ussd_failure(now_ms, id, reason);
                }
                return;
            }
        };
        // BTreeMap iterates by id, so the first Pending session is the
        // oldest. Transition it in place, then drop the borrow before
        // persisting (persist_ussd_response needs `&self`).
        let matched = self
            .pending_ussd
            .values_mut()
            .find(|s| matches!(s.status, UssdSessionStatus::Pending))
            .map(|s| {
                s.status = UssdSessionStatus::Done;
                s.response_text = Some(text.clone());
                s.response_dcs = Some(dcs);
                s.response_stat = Some(stat);
                s.completed_at_ms = Some(now_ms);
                s.id
            });
        match matched {
            Some(id) => {
                self.persist_ussd_response(now_ms, Some(id), &text, dcs, stat, false);
                OBSERVE_SMS_TELEMETRY.counter("cellctl.modem.ussd.recv.ok", 1, &[]);
            }
            None => {
                // Network-initiated push (e.g. low-balance notice). No
                // pending session to attach to; persist standalone.
                self.persist_ussd_response(now_ms, None, &text, dcs, stat, true);
                OBSERVE_SMS_TELEMETRY.counter("cellctl.modem.ussd.recv.unsolicited", 1, &[]);
            }
        }
    }

    /// Bare `+CUSD: <m>` — no `<str>,<dcs>` on the wire (27.007 §7.15
    /// makes them optional). `<m>` ≤ 1 ends the dialogue without text:
    /// the oldest Pending session resolves Done with an empty body.
    /// `<m>` ≥ 2 is a terminal error report (2 = USSD terminated by
    /// network, 4 = operation not supported, ...): fail the session
    /// promptly so it doesn't ride out `timeout_ms` and get mislabelled
    /// `timed_out`.
    fn handle_cusd_urc_no_string(&mut self, now_ms: u64, m: u8) {
        let resolved = self
            .pending_ussd
            .values_mut()
            .find(|s| matches!(s.status, UssdSessionStatus::Pending))
            .map(|s| {
                if m <= 1 {
                    s.status = UssdSessionStatus::Done;
                } else {
                    s.status = UssdSessionStatus::Failed {
                        reason: cusd_m_failure_reason(m).to_string(),
                    };
                }
                s.response_stat = Some(m);
                if m <= 1 {
                    s.response_dcs = Some(BARE_CUSD_FABRICATED_DCS);
                }
                s.completed_at_ms = Some(now_ms);
                s.id
            });
        match resolved {
            Some(id) if m <= 1 => {
                // Match the sync `SessionModemBus::ussd` bare-CUSD path:
                // no DCS was on the wire, so persist 15 ("language
                // unspecified") rather than fabricating 0 ("German").
                self.persist_ussd_response(
                    now_ms,
                    Some(id),
                    "",
                    BARE_CUSD_FABRICATED_DCS,
                    m,
                    false,
                );
                OBSERVE_SMS_TELEMETRY.counter("cellctl.modem.ussd.recv.ok", 1, &[]);
            }
            Some(id) => {
                self.persist_ussd_failure(now_ms, id, cusd_m_failure_reason(m));
                OBSERVE_SMS_TELEMETRY.counter(
                    "cellctl.modem.ussd.recv.no_string",
                    1,
                    &[("reason", cusd_m_failure_reason(m))],
                );
            }
            None => {
                // Nothing pending and nothing to persist (no text) —
                // e.g. a stale network-side release. Count it so the
                // loss stays observable.
                OBSERVE_SMS_TELEMETRY.counter(
                    "cellctl.modem.ussd.recv.no_string_unmatched",
                    1,
                    &[("reason", cusd_m_failure_reason(m))],
                );
            }
        }
    }

    /// Times out stale sessions and GCs ones completed > 60 s ago.
    /// Called from the normal tick after each URC drain.
    pub fn service_pending_ussd(&mut self, now_ms: u64) {
        if self.pending_ussd.is_empty() {
            return;
        }
        // Two-phase: collect ids first to keep the borrow simple, since
        // timing out a session also wants to persist a Failed entry.
        let mut to_timeout: Vec<u64> = Vec::new();
        let mut to_gc: Vec<u64> = Vec::new();
        for (id, s) in self.pending_ussd.iter() {
            match s.status {
                UssdSessionStatus::Pending => {
                    let deadline = s.started_at_ms.saturating_add(s.timeout_ms as u64);
                    if now_ms >= deadline {
                        to_timeout.push(*id);
                    }
                }
                _ => {
                    if let Some(done) = s.completed_at_ms {
                        if now_ms.saturating_sub(done) >= USSD_COMPLETED_GRACE_MS {
                            to_gc.push(*id);
                        }
                    }
                }
            }
        }
        for id in to_timeout {
            if let Some(s) = self.pending_ussd.get_mut(&id) {
                s.status = UssdSessionStatus::TimedOut;
                s.completed_at_ms = Some(now_ms);
            }
            self.persist_ussd_failure(now_ms, id, "timed_out");
            OBSERVE_SMS_TELEMETRY.counter("cellctl.modem.ussd.send.timeout", 1, &[]);
        }
        for id in to_gc {
            self.pending_ussd.remove(&id);
        }
    }

    fn persist_ussd_query(&self, now_ms: u64, session_id: u64, code: &str) {
        let mut m = ussd_message(now_ms, Direction::Query, Status::Sent);
        m.peer = code.to_string();
        m.body = code.to_string();
        m.tags = vec![format!("session={session_id}")];
        self.persist_ussd("query", m);
    }

    fn persist_ussd_response(
        &self,
        now_ms: u64,
        session_id: Option<u64>,
        text: &str,
        dcs: u8,
        stat: u8,
        unsolicited: bool,
    ) {
        let mut tags = Vec::new();
        if let Some(id) = session_id {
            tags.push(format!("session={id}"));
        }
        if unsolicited {
            tags.push("unsolicited".to_string());
        }
        tags.push(format!("stat={stat}"));
        let mut m = ussd_message(now_ms, Direction::Response, Status::Received);
        m.body = text.to_string();
        m.dcs = dcs;
        m.tags = tags;
        self.persist_ussd("response", m);
    }

    fn persist_ussd_failure(&self, now_ms: u64, session_id: u64, reason: &str) {
        let mut m = ussd_message(
            now_ms,
            Direction::Response,
            Status::Failed {
                reason: reason.to_string(),
            },
        );
        m.tags = vec![format!("session={session_id}")];
        self.persist_ussd("failure", m);
    }

    /// Append a USSD log entry, counting a `cellctl.modem.ussd.store.err{stage}`
    /// on failure. The three `persist_ussd_*` builders share this tail so
    /// the store + telemetry contract stays in one place.
    fn persist_ussd(&self, stage: &'static str, m: Message) {
        if let Err(e) = self.store.append(LogKind::Ussd, &MessageRecord::new(m)) {
            OBSERVE_SMS_TELEMETRY.counter(
                "cellctl.modem.ussd.store.err",
                1,
                &[("stage", stage), ("reason", e.reason_tag())],
            );
        }
    }

    /// One-shot reconcile + cold-start sweep at daemon startup. The
    /// sweep covers messages that landed while the daemon was offline:
    /// the modem will not re-emit a `+CMTI:` for them after reboot, so
    /// without this call they'd be invisible to URC-driven delivery
    /// until they were manually `sms sync`'d.
    pub fn install(&mut self, now_ms: u64) -> Result<(), SmsErr> {
        self.bus.reconcile()?;
        let drained = move_from_modem(
            self.store.as_ref(),
            &mut self.bus,
            &OBSERVE_SMS_TELEMETRY,
            now_ms,
            true,
        )?;
        // "Drained 0" and "reactor never ran" are otherwise indistinguishable
        // — emit even on zero so the absence of this counter is itself a
        // signal that the cold-start path was skipped.
        OBSERVE_SMS_TELEMETRY.counter("cellctl.sms.recv.coldstart_drained", drained as i64, &[]);
        Ok(())
    }

    /// One iteration of the daemon main loop. The body alternates short
    /// `passive_drain` slices (so URCs land on the queue) with full queue
    /// drains (so they're persisted promptly), keeping URC → inbox.jsonl
    /// latency bounded by `DRAIN_SLICE` rather than `POLL_INTERVAL`.
    /// Returns the number of messages persisted in this tick.
    ///
    /// Prefer [`Self::tick_one_slice`] when the caller needs to interleave
    /// other I/O (e.g. ubus drain) with URC processing — `tick` blocks for
    /// the full `POLL_INTERVAL` and would starve concurrent work for that
    /// long. `tick` remains for tests and any code that wants a full
    /// poll-interval of SMS-only progress in one call.
    pub fn tick(&mut self, now_ms: u64) -> Result<usize, SmsErr> {
        let mut persisted = 0usize;
        // `iters * DRAIN_SLICE` ≈ POLL_INTERVAL. The .max(1) covers the
        // pathological case of `POLL_INTERVAL < DRAIN_SLICE` so a tick
        // never silently no-ops.
        let iters = (POLL_INTERVAL.as_millis() / DRAIN_SLICE.as_millis()).max(1) as usize;
        for i in 0..iters {
            // Sample now once per slice; the first iteration uses the
            // caller's `now_ms` so it matches the previous tick's
            // semantics for the entry-time pre-drain.
            let slice_now = if i == 0 {
                now_ms
            } else {
                crate::platform::clock_now_unix_ms()
            };
            persisted += self.tick_one_slice(slice_now)?;
        }
        Ok(persisted)
    }

    /// One short SMS-progress slice: pre-drain queued URCs, sleep up to
    /// `DRAIN_SLICE` reading the tty (so new URCs land on the queue),
    /// then drain again with a fresh wall-clock so the persisted
    /// `ts_unix_ms` is post-drain. Caller can interleave ubus polling /
    /// other I/O between slices to keep total latency bounded by
    /// `DRAIN_SLICE` instead of the full `POLL_INTERVAL`.
    pub fn tick_one_slice(&mut self, now_ms: u64) -> Result<usize, SmsErr> {
        let emit_partial = |persisted: usize, tags: &[(&'static str, &str)]| {
            OBSERVE_SMS_TELEMETRY.counter("cellctl.sms.tick.partial", persisted as i64, tags);
        };
        let mut persisted = match self.drain_queue(now_ms) {
            Ok(n) => n,
            Err(e) => {
                emit_partial(0, &[("stage", "drain_queue"), ("reason", e.reason_tag())]);
                return Err(e);
            }
        };
        self.service_pending_ussd(now_ms);
        if let Err(e) = self.bus.passive_drain(DRAIN_SLICE) {
            emit_partial(persisted, &[("stage", "passive_drain")]);
            return Err(e);
        }
        let drain_now_ms = crate::platform::clock_now_unix_ms();
        match self.drain_queue(drain_now_ms) {
            Ok(n) => {
                persisted += n;
                self.service_pending_ussd(drain_now_ms);
                Ok(persisted)
            }
            Err(e) => {
                emit_partial(
                    persisted,
                    &[("stage", "drain_queue"), ("reason", e.reason_tag())],
                );
                Err(e)
            }
        }
    }

    fn drain_queue(&mut self, now_ms: u64) -> Result<usize, SmsErr> {
        let mut persisted = 0usize;
        while let Some(urc) = urc_queue::try_pop() {
            match urc {
                Urc::Cmti { index, .. } => {
                    if self.process_cmti(now_ms, index) {
                        persisted += 1;
                    }
                }
                Urc::Cmt { pdu } => {
                    if self.process_cmt(now_ms, &pdu) {
                        persisted += 1;
                    }
                }
                Urc::Cds { pdu } => {
                    self.process_cds(&pdu);
                }
                Urc::Cusd { m, ussd_string } => match ussd_string {
                    Some(s) => self.handle_cusd_urc(now_ms, m, &s.resp_hex, s.dcs),
                    None => self.handle_cusd_urc_no_string(now_ms, m),
                },
            }
        }
        Ok(persisted)
    }

    /// Per-URC arms return `bool` (persisted? yes/no) and never propagate
    /// errors. A bad PDU or a transient modem error on one URC must NOT
    /// abort the whole tick — siblings already on the queue would be
    /// stuck behind the failure until the next iteration.
    fn process_cmti(&mut self, now_ms: u64, index: u16) -> bool {
        let (_stat, pdu) = match self.bus.read_idx(index) {
            Ok(r) => r,
            Err(e) => {
                OBSERVE_SMS_TELEMETRY.counter(
                    "cellctl.sms.recv.err",
                    1,
                    &[("stage", "cmgr"), ("reason", e.reason_tag())],
                );
                return false;
            }
        };
        // Stage tag on the decode-error counter distinguishes the
        // CMTI/CMGR fetch path from the unsolicited `+CMT:` URC path so
        // dashboards can tell which transport produced the malformed PDU.
        if !self.persist_inbound(now_ms, Some(index), &pdu, "decode_cmgr") {
            return false;
        }
        // Best-effort delete: a stuck CMGD just leaves the message on
        // the modem; the next cold-start sweep re-picks it up. The
        // counter makes the silence observable.
        if let Err(e) = self.bus.delete(index, None) {
            OBSERVE_SMS_TELEMETRY.counter(
                "cellctl.sms.recv.delete_err",
                1,
                &[("reason", e.reason_tag())],
            );
        }
        true
    }

    fn process_cmt(&mut self, now_ms: u64, pdu: &[u8]) -> bool {
        // `+CMT:` is unsolicited (no storage index). `None` keeps the
        // record distinguishable from a CMTI/CMGR fetch of slot 0.
        self.persist_inbound(now_ms, None, pdu, "decode_cmt")
    }

    fn persist_inbound(
        &mut self,
        now_ms: u64,
        modem_index: Option<u16>,
        pdu: &[u8],
        decode_stage: &'static str,
    ) -> bool {
        let m = match decode_inbound(now_ms, modem_index, pdu) {
            Ok(m) => m,
            Err(e) => {
                OBSERVE_SMS_TELEMETRY.counter(
                    "cellctl.sms.recv.err",
                    1,
                    &[("stage", decode_stage), ("reason", e.reason_tag())],
                );
                return false;
            }
        };
        if let Err(e) = self.store.append(LogKind::Inbox, &MessageRecord::new(m)) {
            OBSERVE_SMS_TELEMETRY.counter(
                "cellctl.sms.recv.err",
                1,
                &[("stage", "store"), ("reason", e.reason_tag())],
            );
            return false;
        }
        OBSERVE_SMS_TELEMETRY.counter("cellctl.sms.recv.ok", 1, &[]);
        true
    }

    fn process_cds(&self, pdu: &[u8]) {
        // TODO: persistence needs a `Status::Delivered` variant and a
        // find-by-MR primitive before +CDS can update the local
        // record; today the counter only proves reactor wiring.
        match decode_status_report(pdu) {
            Ok(_mr) => OBSERVE_SMS_TELEMETRY.counter("cellctl.sms.cds.recv", 1, &[]),
            Err(e) => OBSERVE_SMS_TELEMETRY.counter(
                "cellctl.sms.cds.parse_err",
                1,
                &[("reason", e.reason_tag())],
            ),
        }
    }
}

pub const POLL_INTERVAL: Duration = Duration::from_secs(2);
const DRAIN_SLICE: Duration = Duration::from_millis(100);

/// Skeleton for a USSD log [`Message`]: storage assigns the id, and
/// USSD entries never carry a PDU, modem index, or concat ref. Callers
/// fill in the handful of fields that actually vary (`peer` / `body` /
/// `dcs` / `tags`).
fn ussd_message(now_ms: u64, direction: Direction, status: Status) -> Message {
    Message {
        id: MessageId(0),
        ts_unix_ms: now_ms,
        direction,
        peer: String::new(),
        body: String::new(),
        raw_pdu_hex: String::new(),
        dcs: 0,
        status,
        modem_index: None,
        concat: None,
        tags: Vec::new(),
    }
}

/// Pre-flight decision for [`SmsRole::ussd_dispatch_async`]. `None`
/// means CREG couldn't be queried (best-effort: allow dispatch); a
/// concrete CregInfo with `sms_only() == true` returns the fast-fail
/// Err so callers don't burn the 15 s timeout on a network that can't
/// deliver +CUSD. Lifted out of the role method so the decision logic
/// stays unit-testable without a scripted AT transport.
fn ussd_preflight_decision(
    creg: Option<&at_codec::commands::creg::CregInfo>,
) -> Result<(), SmsErr> {
    let Some(creg) = creg else { return Ok(()) };
    if creg.sms_only() {
        OBSERVE_SMS_TELEMETRY.counter(
            "cellctl.modem.ussd.unsupported_by_network",
            1,
            &[
                ("reason", "creg_sms_only"),
                ("stat", &alloc::format!("{}", creg.stat)[..]),
            ],
        );
        return Err(SmsErr::Modem(format!(
            "USSD not available: network granted SMS-only CS attach (+CREG stat={}); \
             needs full CS (CSFB) or IMS USSD-over-SIP",
            creg.stat
        )));
    }
    OBSERVE_SMS_TELEMETRY.counter(
        "cellctl.modem.network.creg_stat",
        1,
        &[("stat", &alloc::format!("{}", creg.stat)[..])],
    );
    Ok(())
}

/// Whether a `SmsErr` indicates the underlying TTY has gone away
/// (vs. a CME/CMS or codec issue we can keep retrying against the
/// same session). The daemon's main loop hands these to
/// [`SmsRole::handle_transport_failure`] for in-process recovery
/// instead of bouncing the whole process via procd.
///
/// Detection is by the `Display` form of the wrapped `DispatchErr`
/// (see [`crate::sms::session_modem`]'s `map` helper) — `SmsErr`
/// itself doesn't carry a typed Transport variant.
pub fn is_transport_class(e: &SmsErr) -> bool {
    match e {
        SmsErr::Modem(msg) => {
            msg.starts_with("transport error") || msg.starts_with("response timed out")
        }
        SmsErr::Timeout { .. } => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;
    use sms::model::{Filter, LogKind, Message, MessageId, MessageRecord};
    use sms::storage::{Storage, TailToken};

    use crate::engine::session::Session;
    use crate::engine::transport::{Transport, TransportError};

    /// Storage stub that satisfies the trait without writing to a real
    /// log. `handle_transport_failure` doesn't touch storage, so the
    /// stubs all error out — if the test ever pulls them into the
    /// hot path it will fail loudly.
    struct StubStorage;
    impl Storage for StubStorage {
        fn append(&self, _: LogKind, _: &MessageRecord) -> Result<MessageId, SmsErr> {
            Err(SmsErr::BadArg("stub"))
        }
        fn scan(&self, _: LogKind, _: &Filter) -> Result<Vec<Message>, SmsErr> {
            Ok(Vec::new())
        }
        fn read(&self, _: LogKind, _: MessageId) -> Result<Message, SmsErr> {
            Err(SmsErr::BadArg("stub"))
        }
        fn watch_tail(&self, _: LogKind) -> Result<TailToken, SmsErr> {
            Err(SmsErr::BadArg("stub"))
        }
        fn poll_tail(&self, _: &mut TailToken) -> Result<Vec<Message>, SmsErr> {
            Ok(Vec::new())
        }
        fn delete(&self, _: LogKind, _: MessageId) -> Result<(), SmsErr> {
            Err(SmsErr::BadArg("stub"))
        }
    }

    /// In-memory storage for USSD lifecycle tests. Records each append
    /// so the test can assert that Query / Response / Failed entries
    /// were persisted to `LogKind::Ussd`.
    struct RecordingStore {
        inner: spin::Mutex<Vec<(LogKind, MessageRecord)>>,
    }
    impl RecordingStore {
        fn new() -> Self {
            Self {
                inner: spin::Mutex::new(Vec::new()),
            }
        }
        fn entries(&self) -> Vec<(LogKind, MessageRecord)> {
            self.inner.lock().clone()
        }
    }
    impl Storage for RecordingStore {
        fn append(&self, log: LogKind, rec: &MessageRecord) -> Result<MessageId, SmsErr> {
            let id = MessageId(self.inner.lock().len() as u64 + 1);
            let mut r = rec.clone();
            r.msg.id = id;
            self.inner.lock().push((log, r));
            Ok(id)
        }
        fn scan(&self, log: LogKind, _: &Filter) -> Result<Vec<Message>, SmsErr> {
            Ok(self
                .inner
                .lock()
                .iter()
                .filter(|(l, _)| *l == log)
                .map(|(_, r)| r.msg.clone())
                .collect())
        }
        fn read(&self, _: LogKind, _: MessageId) -> Result<Message, SmsErr> {
            Err(SmsErr::NotFound("test".into()))
        }
        fn watch_tail(&self, _: LogKind) -> Result<TailToken, SmsErr> {
            Err(SmsErr::BadArg("test"))
        }
        fn poll_tail(&self, _: &mut TailToken) -> Result<Vec<Message>, SmsErr> {
            Ok(Vec::new())
        }
        fn delete(&self, _: LogKind, _: MessageId) -> Result<(), SmsErr> {
            Ok(())
        }
    }

    fn make_role(store: alloc::sync::Arc<dyn Storage>) -> SmsRole<ToggleTransport> {
        let session = Session::new(ToggleTransport);
        let bus = crate::sms::session_modem::SessionModemBus::new(session);
        SmsRole::new(bus, store)
    }

    #[test]
    fn ussd_handle_urc_marks_pending_session_done_and_persists_response() {
        let store = alloc::sync::Arc::new(RecordingStore::new());
        let mut role = make_role(store.clone());
        // Pre-seed a Pending session as `ussd_dispatch_async` would
        // have done, without going through the real AT round-trip.
        role.next_ussd_id = 1;
        role.pending_ussd.insert(
            1,
            UssdSession {
                id: 1,
                code: "*100#".into(),
                started_at_ms: 1_000,
                timeout_ms: 15_000,
                completed_at_ms: None,
                status: UssdSessionStatus::Pending,
                response_text: None,
                response_dcs: None,
                response_stat: None,
            },
        );
        // GSM-7 packed "OK" — same encoding the codec emits.
        let (packed, _) = at_codec::pdu::gsm7::encode("OK", 0).unwrap();
        let hex = at_codec::pdu::hex_encode(&packed);

        role.handle_cusd_urc(2_000, 0, hex.as_bytes(), 15);

        let snap = role.ussd_status_snapshot(1).unwrap();
        assert!(matches!(snap.status, UssdSessionStatus::Done));
        assert_eq!(snap.text.as_deref(), Some("OK"));
        let stored = store.entries();
        assert!(stored.iter().any(|(k, r)| *k == LogKind::Ussd
            && matches!(r.msg.direction, Direction::Response)
            && r.msg.body == "OK"));
    }

    #[test]
    fn ussd_handle_urc_decode_error_fails_pending_session_immediately() {
        let store = alloc::sync::Arc::new(RecordingStore::new());
        let mut role = make_role(store.clone());
        role.next_ussd_id = 1;
        role.pending_ussd.insert(
            1,
            UssdSession {
                id: 1,
                code: "*100#".into(),
                started_at_ms: 1_000,
                timeout_ms: 15_000,
                completed_at_ms: None,
                status: UssdSessionStatus::Pending,
                response_text: None,
                response_dcs: None,
                response_stat: None,
            },
        );
        // dcs 42 is unsupported, so `decode_ussd_text` errors. The
        // pending session must flip to Failed right away (with the
        // decode reason) and persist a Failed record — not linger as
        // Pending until the timeout sweep mislabels it `timed_out`.
        role.handle_cusd_urc(2_000, 0, b"4142", 42);

        let snap = role.ussd_status_snapshot(1).unwrap();
        assert!(matches!(snap.status, UssdSessionStatus::Failed { .. }));
        let stored = store.entries();
        assert!(stored
            .iter()
            .any(|(k, r)| *k == LogKind::Ussd && matches!(r.msg.status, Status::Failed { .. })));
    }

    /// Carriers answer unsupported / network-terminated USSD with a bare
    /// `+CUSD: <m>` (no `<str>,<dcs>`). The pending session must resolve
    /// promptly with a terminal status — before this fix the URC was
    /// dropped as a parse error and the session waited out the full
    /// `timeout_ms` before reporting a misattributed `timed_out`.
    #[test]
    fn ussd_bare_cusd_resolves_pending_session_promptly() {
        for (m, want_failed, reason) in [
            (2u8, true, "ussd_terminated_by_network"),
            (4u8, true, "ussd_operation_not_supported"),
            (0u8, false, ""),
        ] {
            let store = alloc::sync::Arc::new(RecordingStore::new());
            let mut role = make_role(store.clone());
            role.pending_ussd.insert(
                1,
                UssdSession {
                    id: 1,
                    code: "*100#".into(),
                    started_at_ms: 1_000,
                    timeout_ms: 15_000,
                    completed_at_ms: None,
                    status: UssdSessionStatus::Pending,
                    response_text: None,
                    response_dcs: None,
                    response_stat: None,
                },
            );

            role.handle_cusd_urc_no_string(2_000, m);

            let snap = role.ussd_status_snapshot(1).unwrap();
            assert_eq!(snap.stat, Some(m), "m={m}");
            if want_failed {
                match &snap.status {
                    UssdSessionStatus::Failed { reason: got } => {
                        assert_eq!(got, reason, "m={m}")
                    }
                    other => panic!("m={m}: expected Failed, got {other:?}"),
                }
                assert!(store.entries().iter().any(|(k, r)| *k == LogKind::Ussd
                    && matches!(&r.msg.status, Status::Failed { reason: got } if got == reason)));
            } else {
                assert!(
                    matches!(snap.status, UssdSessionStatus::Done),
                    "m={m}: bare +CUSD: 0 is a textless success"
                );
                assert_eq!(
                    snap.dcs,
                    Some(BARE_CUSD_FABRICATED_DCS),
                    "m={m}: bare success should report fabricated DCS"
                );
                assert!(store.entries().iter().any(|(k, r)| *k == LogKind::Ussd
                    && matches!(r.msg.direction, Direction::Response)
                    && r.msg.body.is_empty()
                    && r.msg.dcs == BARE_CUSD_FABRICATED_DCS));
            }
            // The later timeout sweep must NOT relabel the resolved
            // session as timed_out.
            role.service_pending_ussd(1_000 + 15_000 + 1);
            assert!(
                !matches!(
                    role.ussd_status_snapshot(1).unwrap().status,
                    UssdSessionStatus::TimedOut
                ),
                "m={m}: session already resolved, must not time out"
            );
        }
    }

    #[test]
    fn ussd_service_pending_times_out_stale_session() {
        let store = alloc::sync::Arc::new(RecordingStore::new());
        let mut role = make_role(store.clone());
        role.pending_ussd.insert(
            1,
            UssdSession {
                id: 1,
                code: "*100#".into(),
                started_at_ms: 1_000,
                timeout_ms: 5_000,
                completed_at_ms: None,
                status: UssdSessionStatus::Pending,
                response_text: None,
                response_dcs: None,
                response_stat: None,
            },
        );
        // now < deadline: nothing happens.
        role.service_pending_ussd(2_000);
        assert!(matches!(
            role.ussd_status_snapshot(1).unwrap().status,
            UssdSessionStatus::Pending
        ));
        // now > deadline: session transitions to TimedOut and a
        // Failed-record gets persisted.
        role.service_pending_ussd(10_000);
        assert!(matches!(
            role.ussd_status_snapshot(1).unwrap().status,
            UssdSessionStatus::TimedOut
        ));
        let stored = store.entries();
        assert!(stored
            .iter()
            .any(|(k, r)| *k == LogKind::Ussd && matches!(r.msg.status, Status::Failed { .. })));
    }

    #[test]
    fn ussd_service_pending_gcs_completed_after_grace_window() {
        let store = alloc::sync::Arc::new(RecordingStore::new());
        let mut role = make_role(store);
        role.pending_ussd.insert(
            7,
            UssdSession {
                id: 7,
                code: "*100#".into(),
                started_at_ms: 1_000,
                timeout_ms: 5_000,
                completed_at_ms: Some(1_500),
                status: UssdSessionStatus::Done,
                response_text: Some("done".into()),
                response_dcs: Some(15),
                response_stat: Some(0),
            },
        );
        role.service_pending_ussd(2_000);
        assert!(role.ussd_status_snapshot(7).is_some());
        // Past the 60 s grace window: GCed.
        role.service_pending_ussd(1_500 + USSD_COMPLETED_GRACE_MS);
        assert!(role.ussd_status_snapshot(7).is_none());
    }

    #[test]
    fn ussd_dispatch_async_rejects_over_cap() {
        let store = alloc::sync::Arc::new(RecordingStore::new());
        let mut role = make_role(store);
        for i in 0..USSD_MAX_PENDING as u64 {
            role.pending_ussd.insert(
                i + 1,
                UssdSession {
                    id: i + 1,
                    code: "*100#".into(),
                    started_at_ms: 1_000,
                    timeout_ms: 15_000,
                    completed_at_ms: None,
                    status: UssdSessionStatus::Pending,
                    response_text: None,
                    response_dcs: None,
                    response_stat: None,
                },
            );
        }
        // The cap check runs before any transport I/O, so the dummy
        // `ToggleTransport` never has to satisfy an AT round-trip.
        let r = role.ussd_dispatch_async("*200#", USSD_DEFAULT_DCS, 15_000);
        match r {
            Err(SmsErr::BadArg(s)) => assert!(s.contains("too many"), "{s}"),
            other => panic!("expected BadArg(\"too many ...\"), got {other:?}"),
        }
    }

    /// A `+CUSD` response for an in-flight session can already be queued
    /// (awaiting the next tick's drain) when a *second* USSD is fired.
    /// The pre-dispatch stale-flush must NOT discard it — otherwise the
    /// first session loses its real reply and times out spuriously.
    #[test]
    fn flush_stale_cusd_preserves_response_for_inflight_session() {
        let _g = urc_queue::TEST_GUARD.lock();
        urc_queue::clear();
        let store = alloc::sync::Arc::new(RecordingStore::new());
        let mut role = make_role(store);
        // The carrier reply for session 1 is sitting in the queue.
        urc_queue::try_push(Urc::Cusd {
            m: 0,
            ussd_string: None,
        });
        role.pending_ussd.insert(
            1,
            UssdSession {
                id: 1,
                code: "*100#".into(),
                started_at_ms: 1_000,
                timeout_ms: 15_000,
                completed_at_ms: None,
                status: UssdSessionStatus::Pending,
                response_text: None,
                response_dcs: None,
                response_stat: None,
            },
        );
        assert_eq!(role.flush_stale_cusd_if_idle(), 0, "must not flush");
        assert!(
            matches!(urc_queue::try_pop(), Some(Urc::Cusd { .. })),
            "the in-flight session's queued response must survive"
        );
    }

    /// With no async session in flight, a leftover `+CUSD` from a prior
    /// synchronous CLI round-trip is stale and must be flushed so it
    /// can't immediately resolve the next session.
    #[test]
    fn flush_stale_cusd_discards_leftover_when_idle() {
        let _g = urc_queue::TEST_GUARD.lock();
        urc_queue::clear();
        let store = alloc::sync::Arc::new(RecordingStore::new());
        let role = make_role(store);
        urc_queue::try_push(Urc::Cusd {
            m: 0,
            ussd_string: None,
        });
        assert_eq!(role.flush_stale_cusd_if_idle(), 1, "leftover must flush");
        assert!(urc_queue::try_pop().is_none());
    }

    /// Pre-flight regression: `+CREG: 0,6` ("SMS only, home network"
    /// — the actual production state on Orange/Play prepaid LTE SIMs)
    /// must fast-fail USSD with a message that names the cause, so the
    /// caller doesn't waste 15 s waiting for a +CUSD URC the network
    /// will never send. Lifting the decision out of `ussd_dispatch_async`
    /// lets us pin both branches without a scripted AT transport.
    #[test]
    fn ussd_preflight_rejects_sms_only_home() {
        let creg = at_codec::commands::creg::CregInfo { n: 0, stat: 6 };
        match ussd_preflight_decision(Some(&creg)) {
            Err(SmsErr::Modem(s)) => {
                assert!(s.contains("SMS-only"), "{s}");
                assert!(s.contains("stat=6"), "{s}");
            }
            other => panic!("expected fast-fail, got {other:?}"),
        }
    }

    #[test]
    fn ussd_preflight_rejects_sms_only_roaming() {
        let creg = at_codec::commands::creg::CregInfo { n: 0, stat: 7 };
        assert!(matches!(
            ussd_preflight_decision(Some(&creg)),
            Err(SmsErr::Modem(_))
        ));
    }

    /// Full CS attach (`stat=1` home / `stat=5` roaming) — USSD's
    /// normal precondition. Pre-flight must pass through so the
    /// dispatch path runs.
    #[test]
    fn ussd_preflight_passes_full_cs_home_and_roaming() {
        for stat in [1u8, 5u8] {
            let creg = at_codec::commands::creg::CregInfo { n: 0, stat };
            assert!(
                ussd_preflight_decision(Some(&creg)).is_ok(),
                "stat={stat} should pass pre-flight"
            );
        }
    }

    /// CREG query failed (None) — best-effort, must NOT block USSD.
    /// A CREG-less firmware would otherwise stop working forever on
    /// the v1 deploy when this code lands.
    #[test]
    fn ussd_preflight_allows_when_creg_unavailable() {
        assert!(ussd_preflight_decision(None).is_ok());
    }

    /// Other CREG stat values (not registered / denied / searching)
    /// pass pre-flight; the AT+CUSD dispatch itself will fail with a
    /// CME error from the modem if needed. Only the documented
    /// SMS-only states 6/7 are special-cased.
    #[test]
    fn ussd_preflight_passes_other_unregistered_states() {
        for stat in [0u8, 2, 3, 4, 8, 9, 10] {
            let creg = at_codec::commands::creg::CregInfo { n: 0, stat };
            assert!(
                ussd_preflight_decision(Some(&creg)).is_ok(),
                "stat={stat} should pass pre-flight (only 6/7 fast-fail)"
            );
        }
    }

    #[test]
    fn ussd_handle_urc_without_pending_persists_unsolicited_response() {
        let store = alloc::sync::Arc::new(RecordingStore::new());
        let mut role = make_role(store.clone());
        let (packed, _) = at_codec::pdu::gsm7::encode("hi", 0).unwrap();
        let hex = at_codec::pdu::hex_encode(&packed);

        role.handle_cusd_urc(2_000, 1, hex.as_bytes(), 15);

        let stored = store.entries();
        let resp = stored
            .iter()
            .find(|(k, _)| *k == LogKind::Ussd)
            .expect("ussd entry persisted");
        assert!(matches!(resp.1.msg.direction, Direction::Response));
        assert_eq!(resp.1.msg.body, "hi");
        assert!(resp.1.msg.tags.iter().any(|t| t == "unsolicited"));
    }

    /// Toggleable transport: write_all returns `Closed` until the test
    /// calls `recover()`, after which writes succeed. Reads are always
    /// WouldBlock so the engine surfaces the write failure cleanly.
    struct ToggleTransport;
    impl Transport for ToggleTransport {
        fn read(&mut self, _: &mut [u8]) -> Result<usize, TransportError> {
            Err(TransportError::WouldBlock)
        }
        fn write_all(&mut self, _: &[u8]) -> Result<(), TransportError> {
            Ok(())
        }
    }

    #[test]
    fn is_transport_class_recognises_dispatch_transport_strings() {
        // `SessionModemBus::map` formats DispatchErr via Display; the
        // transport-class arms produce these prefixes. Pin the
        // detection to those exact strings so a future Display-format
        // change in at-engine surfaces here as a test failure rather
        // than silently disabling in-process recovery.
        let e = SmsErr::Modem("transport error: closed".into());
        assert!(is_transport_class(&e));
        let e = SmsErr::Modem("response timed out".into());
        assert!(is_transport_class(&e));
        // CME / decode errors must NOT trigger reopen — those are
        // session-level and a fresh TTY won't help.
        let e = SmsErr::Modem("modem returned +CME ERROR: 100".into());
        assert!(!is_transport_class(&e));
        let e = SmsErr::Codec("bad pdu");
        assert!(!is_transport_class(&e));
    }

    #[test]
    fn handle_transport_failure_replaces_session() {
        let _g = crate::engine::session::test_clock::TEST_CLOCK_LOCK.lock();
        crate::engine::session::test_clock::set_ns(0);

        // Initial session — about to be discarded.
        let session = Session::new(ToggleTransport);
        let bus = crate::sms::session_modem::SessionModemBus::new(session);
        let store: alloc::sync::Arc<dyn Storage> = alloc::sync::Arc::new(StubStorage);
        let mut role = SmsRole::new(bus, store);

        // Set a precondition bit on the live session so we can
        // observe handle_transport_failure clearing it.
        role.bus
            .session_mut()
            .state()
            .set(at_codec::command::PreconditionMask::PDP_ACTIVE);
        assert!(role
            .bus
            .session_mut()
            .state()
            .snapshot()
            .contains(at_codec::command::PreconditionMask::PDP_ACTIVE));

        let factory = || -> Result<_, ()> { Ok(Session::new(ToggleTransport)) };
        role.handle_transport_failure(factory).unwrap();

        // Fresh session — preconditions reset (the modem may have
        // rebooted while we re-opened).
        assert!(!role
            .bus
            .session_mut()
            .state()
            .snapshot()
            .contains(at_codec::command::PreconditionMask::PDP_ACTIVE));
    }

    #[test]
    fn handle_transport_failure_propagates_factory_error() {
        let _g = crate::engine::session::test_clock::TEST_CLOCK_LOCK.lock();
        crate::engine::session::test_clock::set_ns(0);
        let session = Session::new(ToggleTransport);
        let bus = crate::sms::session_modem::SessionModemBus::new(session);
        let store: alloc::sync::Arc<dyn Storage> = alloc::sync::Arc::new(StubStorage);
        let mut role = SmsRole::new(bus, store);

        let factory = || -> Result<Session<ToggleTransport>, &'static str> { Err("open failed") };
        let r = role.handle_transport_failure(factory);
        assert_eq!(r, Err("open failed"));
    }
}
