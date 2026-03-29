//! SMS / USSD orchestration on top of `at-codec`.
//!
//! Pure orchestration: no tty, no fs, no telemetry exporter. The bin
//! crate plugs in concrete `Storage`, `ModemBus`, and `Telemetry`
//! implementations.
#![no_std]

extern crate alloc;

pub mod api;
pub mod concat;
pub mod encode;
pub mod error;
pub mod metrics;
pub mod model;
pub mod modem;
pub mod storage;
pub mod wait;

pub use api::{inbox, move_from_modem, read, send, ussd_send, wait_for};
pub use error::SmsErr;
pub use metrics::{NoTelemetry, Telemetry, NO_TELEMETRY};
pub use model::{
    ConcatRef, Direction, Filter, LogKind, Message, MessageId, MessageRecord, Status, UssdResponse,
};
pub use modem::ModemBus;
pub use storage::{Storage, TailToken};
pub use wait::WaitStrategy;
