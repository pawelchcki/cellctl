//! Transport seam.
//!
//! The library only knows how to *form* requests and *decode* responses. The
//! caller plugs in whatever bytes-in/bytes-out implementation fits its
//! environment — reqwless on no_std, hyper on a host, a canned mock in tests.

use alloc::string::String;
use alloc::vec::Vec;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Method {
    Get,
    Post,
}

impl Method {
    pub fn as_str(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Post => "POST",
        }
    }
}

/// One HTTP request. URL is absolute (`https://host/path?query`); the
/// transport is responsible for parsing scheme/host/port from it.
#[derive(Clone)]
pub struct HttpRequest {
    pub method: Method,
    pub url: String,
    /// Header tuples in `(name, value)` order. Owned so the caller doesn't
    /// have to keep the request alive across the async boundary.
    pub headers: Vec<(String, String)>,
    /// Empty for GET. Owned because we may compute it from a serializer
    /// whose output the caller shouldn't have to keep alive.
    pub body: Vec<u8>,
}

// Manual Debug — requests routinely carry bearer-equivalent secrets: the URL
// can hold `offline_token=<secret>` query params and the headers hold
// `Authorization` / `Cookie` / `X-XSRF-TOKEN` values. A derived Debug would
// defeat the hand-written redacting Debug on `Credentials` / `Cookies`, so
// redact here in the same style: names stay visible, values don't.
impl core::fmt::Debug for HttpRequest {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("HttpRequest")
            .field("method", &self.method)
            .field("url", &redact_url(&self.url))
            .field("headers", &RedactedHeaders(&self.headers))
            .field("body_len", &self.body.len())
            .finish()
    }
}

/// Header names whose values must never appear in Debug output.
fn is_sensitive_header(name: &str) -> bool {
    name.eq_ignore_ascii_case("authorization")
        || name.eq_ignore_ascii_case("cookie")
        || name.eq_ignore_ascii_case("set-cookie")
        || name.eq_ignore_ascii_case("x-xsrf-token")
}

struct RedactedHeaders<'a>(&'a [(String, String)]);

impl core::fmt::Debug for RedactedHeaders<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let mut list = f.debug_list();
        for (name, value) in self.0 {
            if is_sensitive_header(name) {
                list.entry(&(name.as_str(), "<redacted>"));
            } else if name.eq_ignore_ascii_case("location") {
                // A redirect target isn't a secret in itself — losing it
                // would gut redirect debugging — but Play24's SIM-login 302
                // carries the OAuth `code` in its query. Same query-level
                // redaction the request URL gets.
                list.entry(&(name.as_str(), redact_url(value).as_str()));
            } else {
                list.entry(&(name.as_str(), value.as_str()));
            }
        }
        list.finish()
    }
}

/// Copy of `url` with sensitive query values replaced by `<redacted>`.
/// Keys stay visible. Sensitive keys are anything containing `token`
/// (case-insensitive), plus OAuth/device-token carrier keys `login_hint`
/// and `code`.
fn redact_url(url: &str) -> String {
    let Some((base, query)) = url.split_once('?') else {
        return url.into();
    };
    let mut out = String::with_capacity(url.len());
    out.push_str(base);
    out.push('?');
    for (i, pair) in query.split('&').enumerate() {
        if i > 0 {
            out.push('&');
        }
        match pair.split_once('=') {
            Some((key, _))
                if key.to_ascii_lowercase().contains("token")
                    || key.eq_ignore_ascii_case("login_hint")
                    || key.eq_ignore_ascii_case("code") =>
            {
                out.push_str(key);
                out.push_str("=<redacted>");
            }
            _ => out.push_str(pair),
        }
    }
    out
}

#[derive(Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

// Manual Debug — responses can carry bearer-equivalent secrets too: token
// endpoints return access/offline/device tokens in the body and servers may
// return session material in `Set-Cookie`. Mirror `HttpRequest`: metadata
// stays visible, secret-bearing values and body bytes do not.
impl core::fmt::Debug for HttpResponse {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("HttpResponse")
            .field("status", &self.status)
            .field("headers", &RedactedHeaders(&self.headers))
            .field("body_len", &self.body.len())
            .finish()
    }
}

#[derive(Debug)]
#[non_exhaustive]
pub enum HttpError {
    /// DNS / TCP / TLS handshake failed before any HTTP bytes were exchanged.
    Connect(String),
    /// I/O failed mid-exchange.
    Io(String),
    /// Transport-level malformedness (truncated headers, bad status line).
    Malformed(String),
    /// Catch-all for transport-specific failures the library can't classify.
    Other(String),
}

impl core::fmt::Display for HttpError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Connect(s) => write!(f, "http connect: {s}"),
            Self::Io(s) => write!(f, "http io: {s}"),
            Self::Malformed(s) => write!(f, "http malformed: {s}"),
            Self::Other(s) => write!(f, "http: {s}"),
        }
    }
}

impl core::error::Error for HttpError {}

/// Sync, owned-bytes HTTP transport. The library calls this once per
/// roundtrip and never escapes futures across the boundary, which keeps
/// `no_std` callers free to drive their own async stack however they like.
pub trait HttpClient {
    fn request(&mut self, req: HttpRequest) -> Result<HttpResponse, HttpError>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::format;
    use alloc::string::ToString;
    use alloc::vec;

    #[test]
    fn debug_redacts_sensitive_header_values_but_keeps_names() {
        let req = HttpRequest {
            method: Method::Post,
            url: "https://example.test/api".to_string(),
            headers: vec![
                ("Authorization".to_string(), "Bearer sekret-at".to_string()),
                ("Cookie".to_string(), "JSESSIONID=sekret-js".to_string()),
                ("X-XSRF-TOKEN".to_string(), "sekret-xsrf".to_string()),
                ("Accept".to_string(), "application/json".to_string()),
            ],
            body: b"{}".to_vec(),
        };
        let dbg = format!("{req:?}");
        assert!(!dbg.contains("sekret"), "debug leaked a secret: {dbg}");
        for name in ["Authorization", "Cookie", "X-XSRF-TOKEN"] {
            assert!(dbg.contains(name), "header name {name} missing: {dbg}");
        }
        assert!(dbg.contains("application/json"), "benign value kept: {dbg}");
        // Body stays out of Debug entirely — only its length shows.
        assert!(dbg.contains("body_len: 2"), "{dbg}");
    }

    #[test]
    fn debug_redacts_sensitive_query_params_in_url() {
        let req = HttpRequest {
            method: Method::Post,
            url: "https://example.test/authorize\
?client_id=mobiapp&offline_token=sekret-ot&STATE=ok&device_TOKEN=sekret-dt\
&login_hint=%22DEVICE_TOKEN%3Dsekret-hint%22&code=sekret-code"
                .to_string(),
            headers: vec![],
            body: vec![],
        };
        let dbg = format!("{req:?}");
        assert!(!dbg.contains("sekret"), "debug leaked a secret: {dbg}");
        assert!(dbg.contains("offline_token=<redacted>"), "{dbg}");
        assert!(dbg.contains("device_TOKEN=<redacted>"), "{dbg}");
        assert!(dbg.contains("login_hint=<redacted>"), "{dbg}");
        assert!(dbg.contains("code=<redacted>"), "{dbg}");
        assert!(dbg.contains("client_id=mobiapp"), "{dbg}");
        assert!(dbg.contains("STATE=ok"), "{dbg}");
    }

    #[test]
    fn debug_redacts_the_oauth_code_in_a_location_header() {
        // Play24's SIM auto-login answers 302 with the authorization code in
        // the redirect target — bearer-equivalent, so it must not survive a
        // Debug print. The path stays visible so redirects remain debuggable.
        let resp = HttpResponse {
            status: 302,
            headers: vec![(
                "Location".to_string(),
                "https://play24.pl/callback?code=sekret-code&state=ok".to_string(),
            )],
            body: vec![],
        };
        let dbg = format!("{resp:?}");
        assert!(
            !dbg.contains("sekret"),
            "debug leaked the OAuth code: {dbg}"
        );
        assert!(dbg.contains("code=<redacted>"), "{dbg}");
        assert!(dbg.contains("play24.pl/callback"), "{dbg}");
        assert!(dbg.contains("state=ok"), "{dbg}");
    }

    #[test]
    fn debug_redacts_response_headers_and_hides_body() {
        let resp = HttpResponse {
            status: 200,
            headers: vec![
                ("Set-Cookie".to_string(), "session=SECRET".to_string()),
                ("Content-Type".to_string(), "application/json".to_string()),
            ],
            body: br#"{"offline_token":"SECRET"}"#.to_vec(),
        };
        let dbg = format!("{resp:?}");
        assert!(
            !dbg.contains("SECRET"),
            "debug leaked a response secret: {dbg}"
        );
        assert!(dbg.contains("Set-Cookie"), "{dbg}");
        assert!(dbg.contains("Set-Cookie\", \"<redacted>"), "{dbg}");
        assert!(dbg.contains("application/json"), "{dbg}");
        assert!(dbg.contains("body_len"), "{dbg}");
        assert!(!dbg.contains("offline_token"), "{dbg}");
    }
}
