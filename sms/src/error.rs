use alloc::string::String;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum SmsErr {
    #[error("PDU codec error: {0}")]
    Codec(&'static str),
    #[error("decode error: {0}")]
    Decode(&'static str),
    #[error("modem error: {0}")]
    Modem(String),
    #[error("SIM not ready: {status}")]
    SimNotReady { status: String },
    #[error("storage error: {0}")]
    Storage(String),
    #[error("operation timed out after {ms} ms")]
    Timeout { ms: u32 },
    #[error("not found: {0}")]
    NotFound(String),
    #[error("invalid argument: {0}")]
    BadArg(&'static str),
}

impl SmsErr {
    /// Stable cardinality-bounded `reason` tag for telemetry. The full
    /// `Display` form is intentionally not used — wrapped `String`
    /// payloads would explode metric cardinality on Datadog / Prometheus.
    pub const fn reason_tag(&self) -> &'static str {
        match self {
            SmsErr::Codec(_) => "codec",
            SmsErr::Decode(_) => "decode",
            SmsErr::Modem(_) => "modem",
            SmsErr::SimNotReady { .. } => "sim_not_ready",
            SmsErr::Storage(_) => "storage",
            SmsErr::Timeout { .. } => "timeout",
            SmsErr::NotFound(_) => "not_found",
            SmsErr::BadArg(_) => "bad_arg",
        }
    }
}
