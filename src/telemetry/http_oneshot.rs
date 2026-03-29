//! Sync, owned-bytes HTTP client backed by reqwless+embedded-tls.
//!
//! Adapter only — bridges `operator_apis::HttpClient` to the existing async
//! reqwless stack via `crate::telemetry::net::block_on`. Lives under
//! `telemetry/` because that's where the reqwless wiring lives, but no
//! telemetry concepts leak through.
//!
//! # Security posture
//!
//! TLS is on, **certificate verification is off** (`TlsVerify::None`) — same
//! posture as `crate::telemetry::net::http_post`. That is acceptable for
//! telemetry to a known host, but the operator subcommand carries
//! `offline_token` / session cookies that an MITM could harvest. Until
//! `webpki-roots` is wired into `embedded-tls`:
//!   - the dispatcher prints a one-shot warning to stderr (and a structured
//!     `Warn` log) on first construction so the disclaimer survives stdout
//!     piping;
//!   - do not run `cellctl operator` over an untrusted network without
//!     out-of-band link encryption (e.g. a tunnel).

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use core::net::Ipv4Addr;

use operator_apis::{HttpClient, HttpError, HttpRequest, HttpResponse, Method as OpMethod};

use crate::telemetry::net::{block_on, tls_resources_for, DnsResolver, RustixTcp};
use crate::telemetry::sink::parse_url;

/// Default scratch buffer for the response. Account-status / balances bodies
/// observed in `API_NOTES.md` fit comfortably in 64 KB; bump via
/// [`ReqwlessClient::with_rx_capacity`] for endpoints with larger payloads.
const RX_BUF_BYTES: usize = 64 * 1024;

pub struct ReqwlessClient {
    rx_capacity: usize,
    /// Source IPv4 to bind the TCP + DNS sockets to. `None` means "let the
    /// kernel route." Set via [`ReqwlessClient::with_bind`] from
    /// `cellctl operator --bind <ip>` so a request can be pinned to the
    /// cellular WAN interface (or any other) when the default route would
    /// otherwise pick the LAN side.
    bind: Option<Ipv4Addr>,
}

impl Default for ReqwlessClient {
    fn default() -> Self {
        Self {
            rx_capacity: RX_BUF_BYTES,
            bind: None,
        }
    }
}

impl ReqwlessClient {
    pub fn new() -> Self {
        // Print to stderr so operators piping `cellctl operator status` JSON
        // through `jq` still see the disclaimer (stdlog targets get filtered
        // out by env var; stderr survives any normal redirection of stdout).
        // Cheap — only fires once per invocation.
        nolibc_rt::eprintln!(
            "warning: TLS certificate verification is disabled; credentials \
             carried by `cellctl operator` are vulnerable to MITM. Do not run \
             over untrusted networks until webpki-roots lands."
        );
        crate::log_warn!(
            target: "telemetry::http_oneshot",
            "TLS certificate verification is disabled (TlsVerify::None)"
        );
        Self::default()
    }

    /// Override the scratch RX buffer size. The default is sized for the
    /// operator-apis bodies; bump for endpoints with larger payloads.
    pub fn with_rx_capacity(mut self, bytes: usize) -> Self {
        self.rx_capacity = bytes;
        self
    }

    /// Pin outgoing TCP + DNS to a specific source IPv4. Use when the
    /// default routing table would pick the wrong interface — e.g. running
    /// on a router whose LAN side is not the desired path.
    pub fn with_bind(mut self, bind: Ipv4Addr) -> Self {
        self.bind = Some(bind);
        self
    }
}

impl HttpClient for ReqwlessClient {
    fn request(&mut self, req: HttpRequest) -> Result<HttpResponse, HttpError> {
        // Echo the request through its redacting `Debug`, never `req.url`
        // verbatim: operator URLs carry bearer-equivalent query params
        // (`offline_token=`, `code=`, `login_hint=`) that would land in
        // stderr/logs on every parse failure.
        let endpoint = parse_url(&req.url, "/")
            .map_err(|e| HttpError::Other(format!("bad url: {e} ({req:?})")))?;

        // Hand the parsed endpoint to the existing TLS resource helper so the
        // 16 KiB record buffers + entropy seeding are gated identically to
        // the telemetry sinks.
        let mut tls_bufs = tls_resources_for(&endpoint)
            .map_err(|e| HttpError::Connect(format!("tls resources unavailable: {e}")))?;

        // TODO(dns-config): the telemetry stack also hardcodes 1.1.1.1 — see
        // `net::http_post`. Same caveat applies; lift both at once when
        // /etc/resolv.conf reading lands.
        let mut dns = DnsResolver::new([1, 1, 1, 1], 53);
        let mut tcp = RustixTcp::new();
        if let Some(src) = self.bind {
            tcp = RustixTcp::with_bind(src);
            dns = dns.with_bind(src);
        }

        let mut rx: Vec<u8> = vec![0u8; self.rx_capacity];

        let url_for_send_ref = req.url.as_str();

        let header_refs: Vec<(&str, &str)> = req
            .headers
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();

        let body_slice: &[u8] = &req.body;

        block_on(async {
            use reqwless::client::{HttpClient as ReqClient, TlsConfig, TlsVerify};
            use reqwless::request::{Method as ReqMethod, RequestBuilder};

            let method = match req.method {
                OpMethod::Get => ReqMethod::GET,
                OpMethod::Post => ReqMethod::POST,
            };

            let mut client = if let Some((tls_read, tls_write, seed)) = tls_bufs.as_mut() {
                let tls_cfg = TlsConfig::new(*seed, tls_read, tls_write, TlsVerify::None);
                ReqClient::new_with_tls(&tcp, &dns, tls_cfg)
            } else {
                ReqClient::new(&tcp, &dns)
            };

            let mut http_req = client
                .request(method, url_for_send_ref)
                .await
                .map_err(|e| HttpError::Connect(format!("{e:?}")))?
                .body(body_slice)
                .headers(&header_refs);

            let resp = http_req
                .send(&mut rx)
                .await
                .map_err(|e| HttpError::Io(format!("{e:?}")))?;

            let status = resp.status.0;
            // Copy headers out before `body()` consumes the response (it
            // reuses the header buffer for body bytes). reqwless hands back
            // fixed 64-slot httparse output where unused slots have empty
            // names — skip those. Values are bytes per RFC 9110; real-world
            // operator APIs send UTF-8/ASCII, so lossy conversion is safe.
            let headers: Vec<(String, String)> = resp
                .headers()
                .filter(|(name, _)| !name.is_empty())
                .map(|(name, value)| {
                    (
                        name.to_string(),
                        String::from_utf8_lossy(value).into_owned(),
                    )
                })
                .collect();

            crate::log_warn!(
                target: "telemetry::http_oneshot",
                "response status={} header_count={}",
                status,
                headers.len()
            );

            let body = resp
                .body()
                .read_to_end()
                .await
                .map_err(|e| HttpError::Io(format!("body: {e:?}")))?;

            Ok(HttpResponse {
                status,
                headers,
                body: body.to_vec(),
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;
    use alloc::vec;

    #[test]
    fn bad_url_error_does_not_leak_query_secrets() {
        // Regression: the parse-failure message interpolated `req.url`
        // verbatim, so an unparseable operator URL printed the bearer-
        // equivalent query params to stderr. `parse_url` rejects the scheme
        // before any socket is opened, so this stays offline.
        let mut client = ReqwlessClient::default();
        let err = client
            .request(HttpRequest {
                method: OpMethod::Get,
                url: "ftp://apigateway-prd.orange.pl/wia?offline_token=sekret&code=sekret-code"
                    .to_string(),
                headers: vec![("Authorization".to_string(), "Bearer sekret-at".to_string())],
                body: vec![],
            })
            .expect_err("unsupported scheme must fail");

        let msg = format!("{err}");
        assert!(!msg.contains("sekret"), "error leaked a secret: {msg}");
        assert!(msg.contains("offline_token=<redacted>"), "{msg}");
        assert!(msg.contains("code=<redacted>"), "{msg}");
    }
}
