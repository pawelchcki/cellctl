//! Subcommand handlers.

pub mod at;
pub mod bringup;
pub mod capture;
pub mod ctl;
pub mod daemon;
pub mod dump;
pub mod metrics;
pub mod modems;
// `operator` is not here: it lives in `experimental/operator-subcommand`,
// wired into the dispatch table in `super::dispatch` behind `cli-operator`.
pub mod probe;
pub mod sms;
pub mod ssh;
pub mod status;
pub mod ussd;
