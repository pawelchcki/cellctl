//! Submission abstraction shared by all metric backends.
//!
//! Each backend (StatsD UDP, Datadog v2 HTTPS, OTLP/HTTP+protobuf) implements
//! [`MetricSubmitter`]. The exporter pump buffers events into the sink via
//! [`Observer::record`](crate::observe::observer::Observer); when the buffer
//! fills or [`Observer::flush`](crate::observe::observer::Observer::flush) is
//! called, the sink hands the batch to its `submit` impl.
//!
//! Keeping the submission seam separate from the per-event `Observer` trait
//! lets us test the wire format pure-functionally and swap transports
//! (mock TCP, real TLS, UDP) without touching the encoder.

use alloc::string::{String, ToString};

use crate::observe::owned::OwnedMetricEvent;

/// Submission failure surfaced by every backend. Marked `#[non_exhaustive]`
/// so adding variants (e.g. `Auth`, `Throttled`) doesn't break callers.
///
/// Underlying transport detail (`NetError`, `reqwless::Error`) is logged at
/// the boundary in `net::http_post` rather than carried in the variant.
#[derive(Debug)]
#[non_exhaustive]
pub enum SubmitError {
    /// DNS, TCP connect, or TLS handshake failed before any HTTP bytes
    /// were exchanged. Retry-eligible.
    Connect,
    /// Network I/O failed mid-exchange, or the response was malformed.
    /// Retry-eligible.
    Io,
    /// `4xx` — intake rejected the request. Drop the batch.
    ClientStatus(u16),
    /// `5xx`, `408`, or `429` — server-side or transient. Retry-eligible.
    ServerStatus(u16),
    /// Body serialization failed (e.g. non-finite f64 in a gauge).
    Encode,
    /// `getrandom(2)` failed — the TLS handshake never even started.
    Entropy,
    /// Endpoint config is invalid (empty host, unsupported scheme, …).
    BadEndpoint,
}

impl core::fmt::Display for SubmitError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Connect => f.write_str("connect/handshake failed"),
            Self::Io => f.write_str("network i/o failed"),
            Self::ClientStatus(c) => write!(f, "client status {c}"),
            Self::ServerStatus(c) => write!(f, "server status {c}"),
            Self::Encode => f.write_str("body encode failed"),
            Self::Entropy => f.write_str("getrandom failed"),
            Self::BadEndpoint => f.write_str("bad endpoint"),
        }
    }
}

impl core::error::Error for SubmitError {}

impl SubmitError {
    /// True if a caller should requeue the batch and retry later. False if
    /// the batch should be dropped because retrying won't help.
    pub fn is_retryable(&self) -> bool {
        match self {
            SubmitError::Connect | SubmitError::Io | SubmitError::ServerStatus(_) => true,
            SubmitError::Encode
            | SubmitError::Entropy
            | SubmitError::BadEndpoint
            | SubmitError::ClientStatus(_) => false,
        }
    }

    /// Stable, low-cardinality tag for submit-failure metrics and logs.
    pub fn kind(&self) -> &'static str {
        match self {
            SubmitError::Connect => "connect",
            SubmitError::Io => "io",
            SubmitError::Encode => "encode",
            SubmitError::Entropy => "entropy",
            SubmitError::BadEndpoint => "bad_endpoint",
            SubmitError::ClientStatus(_) => "client_status",
            SubmitError::ServerStatus(_) => "server_status",
        }
    }

    /// HTTP status code if the variant carries one, else `None`. Lets
    /// dashboards distinguish "no code" from "code 0" instead of folding
    /// both into a magic-number sentinel.
    pub fn status_code(&self) -> Option<u16> {
        match self {
            SubmitError::ClientStatus(c) | SubmitError::ServerStatus(c) => Some(*c),
            _ => None,
        }
    }
}

pub trait MetricSubmitter: Send + Sync {
    fn submit(&self, batch: &[OwnedMetricEvent]) -> Result<(), SubmitError>;
}

/// Metric-name prefix used by `report_submit`. Sinks should refuse to
/// buffer events whose name starts with this (see [`is_self_metric`]) —
/// otherwise a wedged HTTP sink keeps generating its own failure metrics,
/// which then flow back through the same fanout and amplify the wedge.
pub const SUBMIT_METRIC_PREFIX: &str = "cellctl.telemetry.submit.";

/// Test whether `name` is one of the self-instrumenting metrics emitted by
/// [`report_submit`]. Sinks use this to break the failure feedback loop:
/// the exporter still sees the failure (via the log line and the queue
/// counter), but the failing sink itself doesn't try to ship it.
#[inline]
pub fn is_self_metric(name: &str) -> bool {
    name.starts_with(SUBMIT_METRIC_PREFIX)
}

/// Surface the result of a `submit()` call without unwinding into the
/// exporter loop. Sinks must call this from their `Observer::record` /
/// `Observer::flush` auto-flush sites — without it, every non-2xx response
/// and every transport error vanishes silently and metrics simply stop
/// arriving.
///
/// Retryable failures (transient network/server) log at `Warn`; terminal
/// failures (4xx, encode, entropy, bad-endpoint) log at `Error` so
/// operators can alert on the latter without flap noise.
pub fn report_submit(sink_id: &'static str, result: &Result<(), SubmitError>, batch_len: usize) {
    let Err(e) = result else {
        return;
    };
    let kind = e.kind();
    let batch_len_u64 = batch_len as u64;
    let retryable = e.is_retryable();
    // `code = -1` is the "no status" sentinel; keep it distinct from a real
    // HTTP 0 so dashboards can filter cleanly.
    let code: i64 = e.status_code().map(|c| c as i64).unwrap_or(-1);
    let detail = alloc::format!("{e}");
    let detail_ref = detail.as_str();
    if retryable {
        crate::log_warn!(
            target: "telemetry::submit",
            "sink submit failed (retryable)";
            sink = sink_id,
            kind = kind,
            code = code,
            batch_len = batch_len_u64,
            retryable = retryable,
            detail = detail_ref,
        );
    } else {
        crate::log_error!(
            target: "telemetry::submit",
            "sink submit failed";
            sink = sink_id,
            kind = kind,
            code = code,
            batch_len = batch_len_u64,
            retryable = retryable,
            detail = detail_ref,
        );
    }
    crate::metric_counter!(
        "cellctl.telemetry.submit.failure",
        1i64;
        sink = sink_id,
        kind = kind,
    );
}

pub fn classify_status(code: u16) -> Result<(), SubmitError> {
    match code {
        200..=299 => Ok(()),
        408 | 429 | 500..=599 => Err(SubmitError::ServerStatus(code)),
        _ => Err(SubmitError::ClientStatus(code)),
    }
}

/// Parsed `scheme://host:port/path` for the HTTP-based sinks.
///
/// Build via [`parse_url`] — it's the one constructor that enforces the
/// "non-empty host, non-zero port, IPv4-only, no userinfo" invariants.
/// `http_post` re-checks `host.is_empty()` as defense in depth so an
/// in-crate `Endpoint::for_test` constructor (or a future `from_endpoint`
/// caller) can't surprise the network code.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Endpoint {
    pub(crate) host: String,
    pub(crate) port: u16,
    pub(crate) path: String,
    pub(crate) tls: bool,
}

impl Endpoint {
    pub fn host(&self) -> &str {
        &self.host
    }
    pub fn port(&self) -> u16 {
        self.port
    }
    pub fn path(&self) -> &str {
        &self.path
    }
    pub fn tls(&self) -> bool {
        self.tls
    }

    /// Test-only escape hatch for constructing endpoints that intentionally
    /// violate `parse_url`'s invariants — used by sink-level failure tests
    /// to drive `SubmitError::BadEndpoint` without hitting the network.
    #[cfg(any(test, feature = "testing"))]
    pub fn for_test(host: String, port: u16, path: String, tls: bool) -> Self {
        Endpoint {
            host,
            port,
            path,
            tls,
        }
    }
}

#[derive(Debug)]
#[non_exhaustive]
pub enum EndpointParseError {
    MissingScheme,
    UnsupportedScheme,
    EmptyHost,
    BadPort,
    /// IPv6 literal — the rest of the stack is IPv4-only (see `net.rs`).
    UnsupportedHost,
    /// `user:pass@` userinfo is not parsed; reject at the boundary so a
    /// typo'd config URL surfaces as a clear parse error rather than a
    /// later `Connect` failure with a garbled host.
    UnsupportedUserinfo,
}

impl core::fmt::Display for EndpointParseError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::MissingScheme => f.write_str("missing scheme://"),
            Self::UnsupportedScheme => f.write_str("scheme must be http or https"),
            Self::EmptyHost => f.write_str("empty host"),
            Self::BadPort => f.write_str("bad port"),
            Self::UnsupportedHost => {
                f.write_str("unsupported host (IPv6 literals are not supported)")
            }
            Self::UnsupportedUserinfo => f.write_str("user:pass@ userinfo is not supported"),
        }
    }
}

impl core::error::Error for EndpointParseError {}

/// `default_path` is used when the URL has no path component.
pub fn parse_url(url: &str, default_path: &str) -> Result<Endpoint, EndpointParseError> {
    let (scheme, rest) = url
        .split_once("://")
        .ok_or(EndpointParseError::MissingScheme)?;
    let tls = match scheme {
        "https" => true,
        "http" => false,
        _ => return Err(EndpointParseError::UnsupportedScheme),
    };
    let (authority, path) = match rest.split_once('/') {
        Some((a, p)) => {
            let mut s = String::from("/");
            s.push_str(p);
            (a, s)
        }
        None => (rest, default_path.to_string()),
    };
    if authority.contains('@') {
        return Err(EndpointParseError::UnsupportedUserinfo);
    }
    // Reject IPv6 literals up front. `rsplit_once(':')` would happily slice
    // through `[::1]:443` and produce a "host" of `[::1]` plus port `443`,
    // which the IPv4-only DNS/connect path can't handle. DNS labels can't
    // legally contain `:` (RFC 1035), so the substring check is conservative
    // by construction — false positives are spec-violations.
    if authority.starts_with('[') || authority.contains("::") {
        return Err(EndpointParseError::UnsupportedHost);
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => {
            let parsed: u16 = p.parse().map_err(|_| EndpointParseError::BadPort)?;
            if parsed == 0 {
                return Err(EndpointParseError::BadPort);
            }
            (h.to_string(), parsed)
        }
        None => (authority.to_string(), if tls { 443 } else { 80 }),
    };
    if host.is_empty() {
        return Err(EndpointParseError::EmptyHost);
    }
    Ok(Endpoint {
        host,
        port,
        path,
        tls,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_https_url_with_path() {
        let e = parse_url("https://api.datadoghq.com/api/v2/series", "/default").unwrap();
        assert_eq!(e.host, "api.datadoghq.com");
        assert_eq!(e.port, 443);
        assert_eq!(e.path, "/api/v2/series");
        assert!(e.tls);
    }

    #[test]
    fn parse_http_url_with_port() {
        let e = parse_url("http://127.0.0.1:8080/v1/metrics", "/default").unwrap();
        assert_eq!(e.host, "127.0.0.1");
        assert_eq!(e.port, 8080);
        assert!(!e.tls);
    }

    #[test]
    fn parse_url_falls_back_to_default_path() {
        let e = parse_url("https://otlp.example.com", "/v1/metrics").unwrap();
        assert_eq!(e.path, "/v1/metrics");
        assert_eq!(e.port, 443);
    }

    #[test]
    fn parse_url_rejects_missing_scheme() {
        assert!(matches!(
            parse_url("api.datadoghq.com/api/v2/series", "/x"),
            Err(EndpointParseError::MissingScheme)
        ));
    }

    #[test]
    fn parse_url_rejects_unsupported_scheme() {
        assert!(matches!(
            parse_url("ftp://example.com/foo", "/x"),
            Err(EndpointParseError::UnsupportedScheme)
        ));
    }

    #[test]
    fn parse_url_rejects_empty_host() {
        assert!(matches!(
            parse_url("https:///path", "/x"),
            Err(EndpointParseError::EmptyHost)
        ));
    }

    #[test]
    fn parse_url_rejects_bad_port() {
        assert!(matches!(
            parse_url("https://api.example.com:notaport/x", "/y"),
            Err(EndpointParseError::BadPort)
        ));
    }

    #[test]
    fn parse_url_rejects_zero_port() {
        assert!(matches!(
            parse_url("https://api.example.com:0/x", "/y"),
            Err(EndpointParseError::BadPort)
        ));
    }

    #[test]
    fn parse_url_rejects_userinfo() {
        assert!(matches!(
            parse_url("https://user:pass@api.example.com/x", "/y"),
            Err(EndpointParseError::UnsupportedUserinfo)
        ));
        assert!(matches!(
            parse_url("http://user@api.example.com:8080/x", "/y"),
            Err(EndpointParseError::UnsupportedUserinfo)
        ));
    }

    #[test]
    fn parse_url_default_port_follows_scheme() {
        let https = parse_url("https://api.example.com", "/x").unwrap();
        assert_eq!(https.port, 443);
        assert!(https.tls);
        let http = parse_url("http://api.example.com", "/x").unwrap();
        assert_eq!(http.port, 80);
        assert!(!http.tls);
    }

    #[test]
    fn submit_error_display_is_human_readable() {
        assert_eq!(
            alloc::format!("{}", SubmitError::ClientStatus(401)),
            "client status 401"
        );
        assert_eq!(
            alloc::format!("{}", SubmitError::BadEndpoint),
            "bad endpoint"
        );
    }

    #[test]
    fn parse_url_rejects_ipv6_literal() {
        assert!(matches!(
            parse_url("https://[::1]:443/v1/metrics", "/x"),
            Err(EndpointParseError::UnsupportedHost)
        ));
        assert!(matches!(
            parse_url("https://[2001:db8::1]/v1/metrics", "/x"),
            Err(EndpointParseError::UnsupportedHost)
        ));
    }

    #[test]
    fn classify_status_buckets() {
        assert!(classify_status(200).is_ok());
        assert!(classify_status(204).is_ok());
        assert!(matches!(
            classify_status(401),
            Err(SubmitError::ClientStatus(401))
        ));
        assert!(matches!(
            classify_status(413),
            Err(SubmitError::ClientStatus(413))
        ));
        assert!(matches!(
            classify_status(429),
            Err(SubmitError::ServerStatus(429))
        ));
        assert!(matches!(
            classify_status(503),
            Err(SubmitError::ServerStatus(503))
        ));
    }

    #[test]
    fn submit_error_retry_classification() {
        assert!(SubmitError::Connect.is_retryable());
        assert!(SubmitError::Io.is_retryable());
        assert!(SubmitError::ServerStatus(503).is_retryable());
        assert!(!SubmitError::ClientStatus(401).is_retryable());
        assert!(!SubmitError::Encode.is_retryable());
        assert!(!SubmitError::Entropy.is_retryable());
        assert!(!SubmitError::BadEndpoint.is_retryable());
    }

    #[test]
    fn submit_error_kind_tags() {
        assert_eq!(SubmitError::Connect.kind(), "connect");
        assert_eq!(SubmitError::Io.kind(), "io");
        assert_eq!(SubmitError::Encode.kind(), "encode");
        assert_eq!(SubmitError::Entropy.kind(), "entropy");
        assert_eq!(SubmitError::BadEndpoint.kind(), "bad_endpoint");
        assert_eq!(SubmitError::ClientStatus(401).kind(), "client_status");
        assert_eq!(SubmitError::ServerStatus(503).kind(), "server_status");
    }

    #[test]
    fn submit_error_status_code_only_for_status_variants() {
        assert_eq!(SubmitError::ClientStatus(429).status_code(), Some(429));
        assert_eq!(SubmitError::ServerStatus(503).status_code(), Some(503));
        assert_eq!(SubmitError::Connect.status_code(), None);
        assert_eq!(SubmitError::Encode.status_code(), None);
        assert_eq!(SubmitError::Entropy.status_code(), None);
    }

    #[test]
    fn is_self_metric_matches_submit_prefix() {
        assert!(is_self_metric("cellctl.telemetry.submit.failure"));
        assert!(is_self_metric("cellctl.telemetry.submit.something_new"));
        assert!(!is_self_metric("cellctl.telemetry.queue.dropped"));
        assert!(!is_self_metric("cellctl.csq.rssi_dbm"));
    }
}

/// Behavioral tests gated on the in-process `Recorder`. Lives in its own
/// module so the `feature = "testing"` gate doesn't pollute the public
/// `tests` block above.
///
/// All assertions run inside a single `#[test]` because the `set_global`
/// observer is process-wide; running these in parallel would race.
#[cfg(all(test, feature = "testing"))]
mod report_submit_tests {
    use super::*;
    use crate::observe::event::{MetricKind, MetricValue};
    use crate::observe::owned::OwnedEvent;
    use crate::observe::testing::Recorder;

    fn install_recorder() -> &'static Recorder {
        let rec: &'static Recorder =
            alloc::boxed::Box::leak(alloc::boxed::Box::new(Recorder::new()));
        crate::observe::set_global(rec);
        rec
    }

    #[test]
    fn report_submit_surfaces_failures_through_global_observer() {
        let _guard = crate::observe::testing::GLOBAL_OBSERVER_LOCK.lock();
        let rec = install_recorder();

        // Ok() must emit nothing — the early-return guard at the top of
        // report_submit. A future refactor that drops it would buffer a
        // failure event on every successful submit.
        report_submit("dd_v2", &Ok(()), 7);
        assert!(
            rec.is_empty(),
            "Ok result must not emit any event, got {}",
            rec.len()
        );

        // Err() must produce exactly one Log + one Counter with the right
        // shape. Regression guard for "submit failures vanish silently".
        // Variant-to-tag mapping is covered by the cheaper
        // `submit_error_kind_tags` unit test; we exercise one
        // representative variant end-to-end.
        report_submit("dd_v2", &Err(SubmitError::ServerStatus(503)), 12);
        let events = rec.drain();
        assert_eq!(events.len(), 2, "expected one log + one counter");

        let log = events
            .iter()
            .find(|e| matches!(e, OwnedEvent::Log(_)))
            .expect("log event missing");
        if let OwnedEvent::Log(l) = log {
            assert_eq!(l.target, "telemetry::submit");
            // Retryable failure logs at Warn so transient flap doesn't
            // burn alert pagers.
            assert_eq!(l.level, crate::observe::event::Level::Warn);
        }

        let counter = events
            .iter()
            .find(|e| matches!(e, OwnedEvent::Metric(_)))
            .expect("counter event missing");
        if let OwnedEvent::Metric(m) = counter {
            assert_eq!(m.name, "cellctl.telemetry.submit.failure");
            assert_eq!(m.kind, MetricKind::Counter);
            assert!(matches!(m.value, MetricValue::I64(1)));
            let kind = m.tags.iter().find(|t| t.key == "kind").expect("kind tag");
            assert_eq!(kind.value, "server_status");
            let sink = m.tags.iter().find(|t| t.key == "sink").expect("sink tag");
            assert_eq!(sink.value, "dd_v2");
        }

        // Terminal failure (4xx, encode, entropy, bad-endpoint) must log
        // at Error so operators can alert on the non-retryable bucket.
        report_submit("dd_v2", &Err(SubmitError::BadEndpoint), 1);
        let terminal = rec.drain();
        let log = terminal
            .iter()
            .find(|e| matches!(e, OwnedEvent::Log(_)))
            .expect("terminal log event missing");
        if let OwnedEvent::Log(l) = log {
            assert_eq!(l.level, crate::observe::event::Level::Error);
        }
    }
}
