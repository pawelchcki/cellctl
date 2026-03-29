//! Bin-crate concrete impls of the `sms` workspace crate's seams:
//! `JsonlStorage` over rustix fs and `SessionModemBus` over a `Session<TtyTransport>`.
//!
//! Telemetry is plumbed through `telemetry_adapter::ObserveSmsTelemetry`,
//! which forwards into the existing `crate::observe::record` path. The
//! `daemon_role` module owns the URC drain + persist loop that the
//! single `cellctl daemon` entrypoint installs.

pub mod bringup_reconciler;
pub mod daemon_role;
pub mod jsonl_storage;
pub mod multi_modem;
pub mod redact;
pub mod session_modem;
pub mod telemetry_adapter;
pub mod urc_handlers;
pub mod urc_queue;

pub use jsonl_storage::JsonlStorage;
pub use session_modem::SessionModemBus;
pub use telemetry_adapter::OBSERVE_SMS_TELEMETRY;
