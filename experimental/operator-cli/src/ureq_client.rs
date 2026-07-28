//! `operator_apis::HttpClient` impl over `ureq`.
//!
//! Two posture choices that diverge from the no_std `ReqwlessClient`:
//!
//!   1. **Real cert verification.** `ureq` uses `rustls`+`webpki-roots`
//!      out of the box, so we don't carry the no_std stack's
//!      `TlsVerify::None` disclaimer. No MITM warning at startup.
//!
//!   2. **No redirect following.** `sim_auto_login` *requires* the 302
//!      from `/oauth/authorize-ip` to be visible — the redirect target
//!      and `Set-Cookie` headers are the entire payload. The status
//!      flows don't emit redirects under normal operation, so disabling
//!      them globally is the simplest correct choice.

use std::io::Read;
use std::time::Duration;

use operator_apis::{HttpClient, HttpError, HttpRequest, HttpResponse, Method as OpMethod};

pub struct UreqClient {
    agent: ureq::Agent,
}

impl UreqClient {
    pub fn new() -> Self {
        let agent = ureq::AgentBuilder::new()
            // 0 = surface 3xx as `Error::Status(302, resp)`. We unwrap that
            // back to a `HttpResponse` below.
            .redirects(0)
            .timeout_connect(Duration::from_secs(15))
            .timeout(Duration::from_secs(30))
            .build();
        Self { agent }
    }
}

impl Default for UreqClient {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpClient for UreqClient {
    fn request(&mut self, req: HttpRequest) -> Result<HttpResponse, HttpError> {
        let method = match req.method {
            OpMethod::Get => "GET",
            OpMethod::Post => "POST",
        };

        let mut r = self.agent.request(method, &req.url);
        for (k, v) in &req.headers {
            r = r.set(k, v);
        }

        // ureq picks `Result<Response, Error>` apart by status: 2xx → Ok,
        // anything else (incl. 3xx with redirects=0) → `Error::Status(code, resp)`.
        // Both branches funnel into the same owned `HttpResponse`.
        let resp_result = if matches!(req.method, OpMethod::Post) {
            r.send_bytes(&req.body)
        } else {
            r.call()
        };

        let resp = match resp_result {
            Ok(r) => r,
            Err(ureq::Error::Status(_code, r)) => r,
            Err(ureq::Error::Transport(e)) => {
                // Map ureq transport classifications onto the operator-apis
                // taxonomy. The library only really cares about the broad
                // bucket (`Connect` triggers a "rotate token / check
                // network" hint, `Io` is mid-exchange); the exact wording
                // of `e` survives in the displayed error.
                let kind = e.kind();
                let msg = format!("{e}");
                use ureq::ErrorKind::*;
                return Err(match kind {
                    Dns | ConnectionFailed | TooManyRedirects | InvalidUrl | UnknownScheme => {
                        HttpError::Connect(msg)
                    }
                    Io => HttpError::Io(msg),
                    BadStatus | BadHeader => HttpError::Malformed(msg),
                    _ => HttpError::Other(msg),
                });
            }
        };

        let status = resp.status();
        let mut headers: Vec<(String, String)> = Vec::with_capacity(resp.headers_names().len());
        for name in resp.headers_names() {
            // `ureq::Response::all(name)` returns every value for headers
            // that legitimately repeat (Set-Cookie is the canonical case).
            // Iterating `header(name)` would only ever yield the first.
            for value in resp.all(&name) {
                headers.push((name.clone(), value.to_string()));
            }
        }

        let mut body: Vec<u8> = Vec::new();
        // `into_reader().read_to_end` is the documented way to drain a
        // ureq response into bytes; ureq enforces a 10 MB cap by default
        // which is well above anything operator-apis decodes. We don't
        // rely on the size limit for safety, so we don't tighten it.
        resp.into_reader()
            .read_to_end(&mut body)
            .map_err(|e| HttpError::Io(format!("body: {e}")))?;

        Ok(HttpResponse {
            status,
            headers,
            body,
        })
    }
}
