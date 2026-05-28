//! Live POST to `api.${DD_SITE}/api/v2/series`. Gated on `DD_API_KEY` and
//! `DD_SITE`; never reads or writes the key from disk and the key is never
//! embedded in any panic message. The `live_step_*` diagnostic probes hit
//! a fixed `api.datadoghq.com` / cloudflare target as known-good DNS+TLS
//! anchors and don't depend on `DD_SITE`.

#![cfg(all(feature = "testing", feature = "advanced-telemetry-sink"))]

use core::net::SocketAddr;
use std::time::{SystemTime, UNIX_EPOCH};

use embedded_nal_async::{AddrType, Dns, TcpConnect};
use reqwless::client::{HttpClient, TlsConfig, TlsVerify};
use reqwless::request::Method;

use cellctl::observe::event::{MetricKind, MetricValue, Unit};
use cellctl::observe::owned::{OwnedMetricEvent, OwnedTag};
use cellctl::telemetry::metrics::datadog_v2::DatadogV2Sink;
use cellctl::telemetry::net::{block_on, tls_seed, DnsResolver, RustixTcp};
use cellctl::telemetry::sink::MetricSubmitter;

fn now_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64
}

#[test]
#[ignore = "diagnostic-only; pokes 1.1.1.1 and api.datadoghq.com:443"]
fn live_step_dns_then_tcp() {
    let dns = DnsResolver::new([1, 1, 1, 1], 53);
    let tcp = RustixTcp::new();

    let ip = block_on(dns.get_host_by_name("api.datadoghq.com", AddrType::IPv4))
        .expect("DNS resolve failed");
    eprintln!("DNS  ok: api.datadoghq.com -> {ip}");

    let addr = SocketAddr::new(ip, 443);
    let _stream = block_on(tcp.connect(addr)).expect("TCP connect failed");
    eprintln!("TCP  ok: connected to {addr}");
}

/// Bypasses our lib wrapper so the reqwless `Error` is printable.
#[test]
#[ignore = "diagnostic; raw reqwless error against a TLS 1.3 site (cloudflare)"]
fn live_step_tls_handshake_against_tls13_site() {
    let dns = DnsResolver::new([1, 1, 1, 1], 53);
    let tcp = RustixTcp::new();

    let mut tls_read = [0u8; 16640];
    let mut tls_write = [0u8; 16640];

    let seed = tls_seed().expect("getrandom");
    block_on(async {
        let cfg = TlsConfig::new(seed, &mut tls_read, &mut tls_write, TlsVerify::None);
        let mut client = HttpClient::new_with_tls(&tcp, &dns, cfg);
        match client
            .request(Method::GET, "https://www.cloudflare.com/cdn-cgi/trace")
            .await
        {
            Ok(_) => eprintln!("TLS+HTTP request() ok against cloudflare TLS 1.3"),
            Err(e) => panic!("reqwless request() error: {e:?}"),
        }
    });
}

#[test]
#[ignore = "diagnostic; raw reqwless error against api.datadoghq.eu"]
fn live_step_tls_handshake_against_dd_eu() {
    let dns = DnsResolver::new([1, 1, 1, 1], 53);
    let tcp = RustixTcp::new();

    let mut tls_read = [0u8; 16640];
    let mut tls_write = [0u8; 16640];

    let seed = tls_seed().expect("getrandom");
    block_on(async {
        let cfg = TlsConfig::new(seed, &mut tls_read, &mut tls_write, TlsVerify::None);
        let mut client = HttpClient::new_with_tls(&tcp, &dns, cfg);
        match client
            .request(Method::GET, "https://api.datadoghq.eu/api/v1/validate")
            .await
        {
            Ok(_) => eprintln!("api.datadoghq.eu TLS handshake ok"),
            Err(e) => panic!("reqwless error: {e:?}"),
        }
    });
}

#[test]
#[ignore = "requires DD_API_KEY; hits api.${DD_SITE}"]
fn live_post_one_metric() {
    let key = std::env::var("DD_API_KEY").expect("set DD_API_KEY for the live test");
    // `DD_SITE` follows the dd-agent / pup CLI convention: full domain
    // suffix (`datadoghq.eu`, `us3.datadoghq.com`, …). No default —
    // forcing the caller to set it avoids surprising someone whose
    // `pup` is configured for a different region than ours and avoids
    // burning a request against the wrong intake.
    let site = std::env::var("DD_SITE").expect("set DD_SITE for the live test");
    let url = format!("https://api.{site}/api/v2/series");
    eprintln!("endpoint: {url}");

    let sink = DatadogV2Sink::from_url(&url)
        .expect("CELLCTL_DD_SITE produced an invalid URL")
        .with_api_key(key);

    let ts = now_ns();
    let ev = OwnedMetricEvent {
        name: "cellctl.live_test.rsrp".into(),
        kind: MetricKind::Gauge,
        value: MetricValue::I64(-95),
        unit: Unit::Dbm,
        tags: vec![
            OwnedTag {
                key: "test_run".into(),
                value: "live_post".into(),
            },
            OwnedTag {
                key: "ts".into(),
                value: format!("{ts}"),
            },
        ],
        ts_ns: ts,
    };

    eprintln!("posting metric ts={ts} to {url}…");
    let res = sink.submit(&[ev]);
    eprintln!("submit result: {res:?}");
    res.expect("submit failed");
}
