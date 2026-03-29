//! RFC 5424 syslog over UDP. Stub.

use alloc::string::{String, ToString};

use crate::observe::event::Event;
use crate::observe::observer::Observer;

pub struct SyslogSink {
    #[allow(dead_code)] // wired in M4
    endpoint: String,
}

impl SyslogSink {
    pub fn from_url(url: &str) -> Self {
        SyslogSink {
            endpoint: url.to_string(),
        }
    }
}

impl Observer for SyslogSink {
    fn record(&self, _event: &Event<'_>) {}
}
