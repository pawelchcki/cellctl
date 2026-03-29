//! Telemetry seam — counters only. The bin crate plugs in an adapter
//! that forwards to `crate::observe::record`.

pub trait Telemetry: Send + Sync {
    fn counter(&self, name: &'static str, n: i64, tags: &[(&'static str, &str)]);
}

#[derive(Copy, Clone, Default)]
pub struct NoTelemetry;

impl Telemetry for NoTelemetry {
    fn counter(&self, _name: &'static str, _n: i64, _tags: &[(&'static str, &str)]) {}
}

pub static NO_TELEMETRY: NoTelemetry = NoTelemetry;
