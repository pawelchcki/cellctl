//! Bridges the sms crate's `Telemetry` trait to `crate::observe::record`.

use sms::Telemetry;

pub struct ObserveSmsTelemetry;

impl Telemetry for ObserveSmsTelemetry {
    fn counter(&self, name: &'static str, n: i64, tags: &[(&'static str, &str)]) {
        crate::observe::emit_counter(name, n, tags);
    }
}

pub static OBSERVE_SMS_TELEMETRY: ObserveSmsTelemetry = ObserveSmsTelemetry;
