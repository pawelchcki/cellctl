//! Re-export shim over the `at-engine` workspace crate.
//!
//! Wires cellctl's `Telemetry` and `Clock` impls (`ObserveTelemetry`,
//! `PlatformClock`) so consumers can construct sessions through
//! `engine::session::cellctl_session(transport)` and get the real seams.
//! Re-exports `at_engine::{retry, state, transport, session}` only —
//! other modules (`clock`, `dump`, `metrics`, `recording`, `replay`,
//! `urc`) are reachable as `at_engine::*` directly; the shim does not
//! mirror them.

pub use at_engine::{retry, state, transport};

/// Bringup orchestrator and recipe — drives the FM350 from "freshly
/// enumerated" to "PDN connection up". Lives in `cellctl` rather than
/// `at-engine` because it depends on telemetry (`crate::log_*!` macros)
/// and platform-specific clock + nanosleep glue, neither of which the
/// extracted engine crate is allowed to import.
pub mod bringup;

pub mod session {
    pub use at_engine::session::*;

    use at_engine::clock::Clock;
    use at_engine::metrics::Telemetry;
    use at_engine::transport::Transport;

    /// Telemetry seam backed by `crate::observe::record` — the same path the
    /// `metric_counter!` macro forwards through. Tag values are borrowed at
    /// the call site, so this impl never allocates.
    pub struct ObserveTelemetry;

    impl Telemetry for ObserveTelemetry {
        fn counter(&self, name: &'static str, n: i64, tags: &[(&'static str, &str)]) {
            crate::observe::emit_counter(name, n, tags);
        }
    }

    pub static OBSERVE_TELEMETRY: ObserveTelemetry = ObserveTelemetry;

    /// Clock backed by `crate::platform::clock_now_ns`.
    pub struct PlatformClock;

    impl Clock for PlatformClock {
        fn now_ns(&self) -> u64 {
            crate::platform::clock_now_ns()
        }
    }

    pub static PLATFORM_CLOCK: PlatformClock = PlatformClock;

    /// Construct a `Session<T>` wired to cellctl's real telemetry+clock
    /// seams. Use this from any production code path that needs a session;
    /// tests pick up the engine's `Session::new` (which wires `TestClock` +
    /// `NoTelemetry` under `cfg(test)` / `feature = "testing"`).
    ///
    /// SMS / USSD URC routing is installed up front: every CLI flow and
    /// the daemon role share the same session builder, and the handlers
    /// are static `fn` pointers that no-op when the underlying URCs do
    /// not arrive — there is no benefit to having a parallel "SMS-aware"
    /// constructor.
    pub fn cellctl_session<T: Transport>(transport: T) -> Session<T> {
        let mut s = Session::with_seams(transport, &OBSERVE_TELEMETRY, &PLATFORM_CLOCK);
        crate::sms::urc_handlers::install(&mut s);
        crate::collector::cell_history::install(&mut s);
        s
    }
}
