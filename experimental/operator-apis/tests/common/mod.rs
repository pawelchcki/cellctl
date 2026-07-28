//! `MockHttpClient` shared by the per-operator integration tests.
//!
//! Mirrors the shape of cellctl's `tests/cli_dispatch.rs::CannedTransport`:
//! the test queues up the (status, body) responses the operator's protocol
//! is expected to consume, in order. Each `request()` pops the front of the
//! queue. Per-call URL/method *equality* assertions are left to the dedicated
//! per-operator tests; we enforce one cheap invariant here — the URL must
//! contain no ASCII whitespace — so that a future multi-line `format!` with
//! a missing line-continuation can't sneak through unnoticed.

use std::collections::VecDeque;

use operator_apis::{HttpClient, HttpError, HttpRequest, HttpResponse};

#[derive(Default)]
pub struct CannedResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl CannedResponse {
    pub fn ok(body: impl Into<Vec<u8>>) -> Self {
        Self {
            status: 200,
            headers: Vec::new(),
            body: body.into(),
        }
    }

    /// Build a response with explicit status + headers + body. Used by the
    /// auth flow tests that need to surface `Set-Cookie` and `Location`.
    ///
    /// This module is compiled into every per-operator test binary, but only
    /// the auth-flow ones call this — `dead_code` fires in the others.
    #[allow(dead_code)]
    pub fn with(
        status: u16,
        headers: Vec<(impl Into<String>, impl Into<String>)>,
        body: impl Into<Vec<u8>>,
    ) -> Self {
        Self {
            status,
            headers: headers
                .into_iter()
                .map(|(k, v)| (k.into(), v.into()))
                .collect(),
            body: body.into(),
        }
    }
}

pub struct MockHttpClient {
    pub responses: VecDeque<CannedResponse>,
    pub seen: Vec<HttpRequest>,
}

impl MockHttpClient {
    pub fn new(responses: Vec<CannedResponse>) -> Self {
        Self {
            responses: responses.into(),
            seen: Vec::new(),
        }
    }
}

impl HttpClient for MockHttpClient {
    fn request(&mut self, req: HttpRequest) -> Result<HttpResponse, HttpError> {
        // Failure message prints the whole request via its redacting Debug
        // impl (never `req.url` directly) so a CI log can't leak tokens.
        assert!(
            !req.url.chars().any(|c| c.is_ascii_whitespace()),
            "URL contains ASCII whitespace (likely a missing line-continuation \
             or stray indent in a multi-line `format!`): {req:?}",
        );
        self.seen.push(req);
        let next = self
            .responses
            .pop_front()
            .ok_or_else(|| HttpError::Other("no canned response left".into()))?;
        Ok(HttpResponse {
            status: next.status,
            headers: next.headers,
            body: next.body,
        })
    }
}
