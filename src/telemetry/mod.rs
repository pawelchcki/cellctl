//! Concrete sink implementations.
//!
//! `at`, `engine`, and `platform` MUST NOT import from this module — that's
//! the whole point of the addendum. They emit through `crate::observe`; we
//! plug in here at startup via `build_observer`.

pub mod exporter;
pub mod http_min;
#[cfg(feature = "cli-operator")]
pub mod http_oneshot;
#[cfg(feature = "advanced-telemetry-sink")]
pub mod net;
#[cfg(feature = "advanced-telemetry-sink")]
pub mod proto;
pub mod sink;

pub mod log {
    #[cfg(feature = "advanced-telemetry-sink")]
    pub mod datadog;
    pub mod syslog;
}

pub mod metrics {
    #[cfg(feature = "advanced-telemetry-sink")]
    pub mod datadog_v2;
    #[cfg(feature = "advanced-telemetry-sink")]
    pub mod otlp_http;
    pub mod statsd;
}

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use crate::observe::fanout::Fanout;
use crate::observe::filter::Filter;
use crate::observe::observer::Observer;
use crate::observe::queue::QueueObserver;

/// Flags collected from the CLI. Each `Option<String>` is the endpoint URL;
/// missing means "this sink is not configured." Heavy sinks (TLS-bearing)
/// are feature-gated; cheap sinks are always present.
#[derive(Default)]
pub struct ObserverFlags {
    pub log_level: Option<crate::observe::event::Level>,
    pub queue_cap: Option<usize>,

    pub log_syslog: Option<String>,
    pub metrics_statsd: Option<String>,

    #[cfg(feature = "advanced-telemetry-sink")]
    pub log_datadog: Option<String>,
    #[cfg(feature = "advanced-telemetry-sink")]
    pub metrics_datadog: Option<String>,
    #[cfg(feature = "advanced-telemetry-sink")]
    pub metrics_otlp: Option<String>,
}

/// Compose the configured sinks into a `QueueObserver -> Fanout([sinks])`
/// chain and return the queue. Caller does:
///
/// 1. spawn the exporter thread on `consumer = queue.consumer()`
/// 2. `let static_obs: &'static dyn Observer = Box::leak(Box::new(queue));`
/// 3. `crate::observe::set_global(static_obs)`
/// 4. optionally install `LogBridge` to forward `log` crate output;
///    always available, gated only by a runtime CLI flag
pub fn build_observer(flags: &ObserverFlags) -> BuiltObserver {
    let mut fan: Vec<Box<dyn Observer>> = Vec::new();

    if let Some(url) = &flags.log_syslog {
        fan.push(Box::new(log::syslog::SyslogSink::from_url(url)));
    }
    if let Some(url) = &flags.metrics_statsd {
        fan.push(Box::new(metrics::statsd::StatsdSink::from_url(url)));
    }
    #[cfg(feature = "advanced-telemetry-sink")]
    if let Some(url) = &flags.log_datadog {
        fan.push(Box::new(log::datadog::DatadogLogsSink::from_url(url)));
    }
    #[cfg(feature = "advanced-telemetry-sink")]
    if let Some(url) = &flags.metrics_datadog {
        match metrics::datadog_v2::DatadogV2Sink::from_url(url) {
            Ok(sink) => fan.push(Box::new(sink)),
            Err(e) => {
                let url_s = url.as_str();
                let err_s = alloc::format!("{e}");
                let err_ref = err_s.as_str();
                crate::log_warn!(
                    target: "telemetry::config",
                    "metrics_datadog url rejected; sink not installed";
                    url = url_s,
                    error = err_ref,
                );
            }
        }
    }
    #[cfg(feature = "advanced-telemetry-sink")]
    if let Some(url) = &flags.metrics_otlp {
        match metrics::otlp_http::OtlpHttpSink::from_url(url) {
            Ok(sink) => fan.push(Box::new(sink)),
            Err(e) => {
                let url_s = url.as_str();
                let err_s = alloc::format!("{e}");
                let err_ref = err_s.as_str();
                crate::log_warn!(
                    target: "telemetry::config",
                    "metrics_otlp url rejected; sink not installed";
                    url = url_s,
                    error = err_ref,
                );
            }
        }
    }

    let mut composed = Fanout::with_capacity(fan.len());
    for s in fan {
        composed.push(s);
    }

    let inner: Box<dyn Observer> = if let Some(level) = flags.log_level {
        Box::new(Filter::new(Box::new(composed), level))
    } else {
        Box::new(composed)
    };

    let cap = flags
        .queue_cap
        .unwrap_or(crate::observe::queue::OBSERVE_QUEUE_CAP);
    let queue = QueueObserver::new(cap);
    let consumer = queue.consumer();

    BuiltObserver {
        queue,
        consumer,
        inner_for_exporter: inner,
    }
}

pub struct BuiltObserver {
    pub queue: QueueObserver,
    pub consumer: crate::observe::queue::QueueConsumer,
    /// The composed `Fanout` (optionally wrapped in `Filter`) that the
    /// exporter thread dispatches dequeued events to.
    pub inner_for_exporter: Box<dyn Observer>,
}
