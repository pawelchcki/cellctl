//! Telemetry seam.
//!
//! `Session` emits counters through a `Telemetry` trait so the engine has
//! no direct dependency on `cellctl::observe` / `cellctl::telemetry`. The
//! cellctl binary provides one impl backed by the `metric_counter!` macro;
//! tests / host tools that don't care wire `NoTelemetry`.

pub trait Telemetry {
    /// Emit a counter increment.
    ///
    /// `name` is a static string (e.g. `"at.dispatch.ok"`). `tags` is a
    /// borrowed slice of `(key, value)` pairs; tag values borrow from the
    /// call site so no allocation is needed at the seam.
    fn counter(&self, name: &'static str, n: i64, tags: &[(&'static str, &str)]);
}

/// No-op telemetry. Inject in tests and host tools that don't observe.
#[derive(Copy, Clone, Debug, Default)]
pub struct NoTelemetry;

impl Telemetry for NoTelemetry {
    fn counter(&self, _name: &'static str, _n: i64, _tags: &[(&'static str, &str)]) {}
}

pub static NO_TELEMETRY: NoTelemetry = NoTelemetry;
