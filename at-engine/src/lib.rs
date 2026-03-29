//! Sync AT-command session/framing engine.
//!
//! Contains the `Transport` I/O seam, the per-port `Session` that gates
//! command dispatch on quiet windows / preconditions / re-probes, and
//! supporting state. Telemetry, clock, and dump-sink concerns are injected
//! through traits (see `metrics`, `clock`, `dump`) so the engine has no
//! direct dependency on `cellctl::observe` / `cellctl::platform`.
#![no_std]

extern crate alloc;

pub mod clock;
pub mod dump;
pub mod metrics;
pub mod recording;
#[cfg(feature = "replay")]
pub mod replay;
pub mod retry;
pub mod session;
pub mod state;
pub mod transport;
pub mod urc;

pub use clock::Clock;
#[cfg(any(test, feature = "testing"))]
pub use clock::{NoClock, NO_CLOCK};
pub use dump::{Direction, DumpSink, ErrCtx, ErrKind, NoDumpSink, NO_DUMP_SINK};
pub use metrics::{NoTelemetry, Telemetry, NO_TELEMETRY};
