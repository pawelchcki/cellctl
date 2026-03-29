//! AT command codec: parser primitives and per-command request/response
//! codecs. `no_std` + `alloc`. No telemetry, no I/O.
//!
//! URC line *parsing* (the `Urc` enum, `parse_cmti`, `UrcStream`) lives
//! in `urc` here — it's pure decoding. URC *dispatch* (registry +
//! per-line routing) lives in `at-engine::urc` because it's coupled to
//! the framing/session loop.
#![no_std]

extern crate alloc;

pub mod command;
pub mod commands;
pub mod encode;
pub mod parser;
pub mod pdu;
pub mod plmn;
pub mod urc;
