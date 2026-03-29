//! Datadog Logs HTTP sink. Stub.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::observe::event::Event;
use crate::observe::observer::Observer;
use crate::observe::owned::OwnedEvent;

pub struct DatadogLogsSink {
    #[allow(dead_code)] // wired in M4
    endpoint: String,
}

impl DatadogLogsSink {
    pub fn from_url(url: &str) -> Self {
        DatadogLogsSink {
            endpoint: url.to_string(),
        }
    }

    /// Encode a batch of events into the body of a single
    /// `POST /api/v2/logs` request. One batch = one HTTP body.
    ///
    /// Stub: do not call from production code paths until M4 implements
    /// the encoder. Golden tests in `tests/datadog_logs_golden.rs` use a
    /// `#[should_panic]` ratchet to lock the wire format spec in advance.
    #[doc(hidden)]
    pub fn encode_batch(_events: &[OwnedEvent]) -> Vec<u8> {
        unimplemented!("M4: Datadog Logs JSON encoder")
    }
}

impl Observer for DatadogLogsSink {
    fn record(&self, _event: &Event<'_>) {}
}
