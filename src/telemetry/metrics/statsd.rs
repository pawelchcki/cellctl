//! StatsD UDP sink. M4 lands the actual UDP socket via `rustix::net`; this
//! file builds the wire format so the recorder/exporter pipeline can be
//! exercised end-to-end first.

use alloc::format;
use alloc::string::{String, ToString};

use crate::observe::event::{Event, MetricKind, MetricValue};
use crate::observe::observer::Observer;

pub struct StatsdSink {
    endpoint: String,
}

impl StatsdSink {
    pub fn from_url(url: &str) -> Self {
        // Real impl resolves and binds a UDP socket here.
        StatsdSink {
            endpoint: url.to_string(),
        }
    }

    /// Render a metric event into a StatsD line. Public for tests.
    pub fn render(&self, ev: &Event<'_>) -> Option<String> {
        let m = match ev {
            Event::Metric(m) => m,
            _ => return None,
        };
        let kind = match m.kind {
            MetricKind::Counter => "c",
            MetricKind::Gauge => "g",
            MetricKind::Histogram => "h",
            MetricKind::Distribution => "d",
        };
        let val = match m.value {
            MetricValue::I64(v) => format!("{v}"),
            MetricValue::F64(v) => format!("{v}"),
        };
        let mut s = format!("{}:{}|{}", m.name, val, kind);
        if !m.tags.is_empty() {
            s.push_str("|#");
            for (i, t) in m.tags.iter().enumerate() {
                if i > 0 {
                    s.push(',');
                }
                s.push_str(t.key);
                s.push(':');
                s.push_str(&t.value);
            }
        }
        Some(s)
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }
}

impl Observer for StatsdSink {
    fn record(&self, event: &Event<'_>) {
        if let Some(_line) = self.render(event) {
            // M4: send_to(udp_socket, line.as_bytes(), &self.endpoint).
        }
    }
}
