//! Periodic metrics collector.
//!
//! Replaces the shell-based `/root/fm350-metrics.sh` with a typed in-process
//! collector. See plan: "Periodic Metrics Collector — First Iteration".
//!
//! Layout:
//! - `config` — TOML-style config file parser
//! - `serving_cell` — per-modem cache of the last-known serving cell
//!   (operator/PLMN/AcT/TAC/cell ID)
//! - `emit` — typed-response → `metric_gauge!` translation with the locked
//!   tag schema that the dashboard already reads
//! - `sweep` — one-tick command list against a `Session<T>`, updating the
//!   cache and emitting metrics
//! - `schedule` — fixed-cadence deadline arithmetic
//! - `netdev` — read sysfs counters
//! - `resolve` — USB-port → tty/netdev path construction

pub mod cell_history;
pub mod config;
pub mod emit;
pub mod netdev;
pub mod pdp;
pub mod resolve;
pub mod schedule;
pub mod serving_cell;
pub mod sweep;
pub mod uci;
