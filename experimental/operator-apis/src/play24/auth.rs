//! Play24 session-cookie credentials.
//!
//! Two entry points:
//!   * [`sim_auto_login`] — drives `oauth.play.pl/oauth/authorize-ip` and
//!     returns the minted [`Cookies`] + the `?code=` from the redirect.
//!     Only succeeds when the request transits Play's GGSN, i.e. from a
//!     device on a Play SIM; from a workstation it surfaces a typed
//!     `--bind` hint rather than failing opaquely.
//!   * The "I already have cookies" replay path — construct [`Cookies`]
//!     and [`Credentials`] directly and pass them to `play24::status`.
//!
//! Mapping the `oauth_code` to a Play SSO `userId` is **out of scope**
//! for this module: the apk does that exchange inside a WebView and the
//! wire shape isn't documented. The CLI either probes for it separately
//! or accepts `--user-id <id>` from a one-time manual extraction.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::error::Error;
use crate::http::{HttpClient, HttpRequest, Method};

#[derive(Clone)]
pub struct Cookies {
    pub jsessionid: String,
    pub xsrf_token: String,
    /// e.g. `.2`. Optional because some Play sessions don't carry it.
    pub route_id: Option<String>,
}

// Manual Debug — `jsessionid` and `xsrf_token` are bearer-equivalent session
// secrets; never let a `tracing` / `log` / panic message leak them.
impl core::fmt::Debug for Cookies {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Cookies")
            .field("jsessionid", &"<redacted>")
            .field("xsrf_token", &"<redacted>")
            .field("route_id", &self.route_id)
            .finish()
    }
}

impl Cookies {
    pub fn new(jsessionid: impl Into<String>, xsrf_token: impl Into<String>) -> Self {
        Self {
            jsessionid: jsessionid.into(),
            xsrf_token: xsrf_token.into(),
            route_id: None,
        }
    }

    pub fn with_route_id(mut self, route_id: impl Into<String>) -> Self {
        self.route_id = Some(route_id.into());
        self
    }

    /// Render the `Cookie:` header value the gateway expects.
    pub fn header_value(&self) -> String {
        let mut out = format!(
            "JSESSIONID={}; XSRF-TOKEN={}",
            self.jsessionid, self.xsrf_token
        );
        if let Some(rid) = self.route_id.as_deref() {
            out.push_str("; ROUTEID=");
            out.push_str(rid);
        }
        out
    }
}

#[derive(Clone, Debug)]
pub struct Credentials {
    /// SSO `userId` — discovered from the SSO profile bootstrap, must be
    /// pre-known by the caller for v1.
    pub user_id: String,
    /// Bearer-equivalent session cookies; redacted in `Debug`.
    pub cookies: Cookies,
    /// Optional MSISDN to stamp on the returned `AccountStatus`. Play24's
    /// `ms-balances` response keys off `userId` and doesn't echo the MSISDN,
    /// so the caller has to supply one if it wants the field populated for
    /// downstream rendering.
    pub msisdn: Option<String>,
}

impl Credentials {
    pub fn new(user_id: impl Into<String>, cookies: Cookies) -> Self {
        Self {
            user_id: user_id.into(),
            cookies,
            msisdn: None,
        }
    }

    pub fn with_msisdn(mut self, msisdn: impl Into<String>) -> Self {
        self.msisdn = Some(msisdn.into());
        self
    }
}

/// Helper describing the SIM-auto-login request. The URL builder is kept
/// public for diagnostic / scripting use; the wire driver lives in
/// [`sim_auto_login`].
#[derive(Clone, Debug)]
pub struct SimAutoLogin {
    pub msisdn: String,
}

impl SimAutoLogin {
    pub fn new(msisdn: impl Into<String>) -> Self {
        Self {
            msisdn: msisdn.into(),
        }
    }

    pub fn url(&self) -> String {
        // Per API_NOTES §3a — `display=ip end` is literal, with the space.
        format!(
            "{host}/oauth/authorize-ip?hint={hint}&client_id=play24_app&response_type=code&display=ip%20end&redirect_uri=https%3A%2F%2Ffirebase.play.pl%2Foauth-callback%2F",
            host = super::OAUTH_HOST,
            hint = self.msisdn,
        )
    }
}

/// Drive the SIM-vouched cookie mint.
///
/// `GET oauth.play.pl/oauth/authorize-ip?hint=<msisdn>...` MUST be made from
/// an IP that transits Play's GGSN — i.e. the device is on a Play SIM. The
/// IdP responds with `302 Location: https://firebase.play.pl/oauth-callback/?code=<X>`
/// and a `Set-Cookie` set carrying the session. We capture both and hand
/// them back; we do **not** follow the redirect (the callback is a WebView
/// landing page, not part of this layer's contract).
///
/// Failure modes carried as typed errors:
///   * non-302 status → `Error::Auth { status, reason: short_body }`.
///   * 302 to `?error=access_denied&error_description=...GGSN server name pattern...`
///     (per API_NOTES §3a) → `Error::Auth { status: 302, reason: ... }` with
///     a hint to pass `--bind <cellular-ip>`.
///   * 302 with no `Location` or no `code=` query param → `Error::Auth`.
///   * no cookies in the response → `Error::Auth` (defensive — the IdP has
///     never been observed to mint a session without setting both
///     `JSESSIONID` and `XSRF-TOKEN`, but we'd rather fail loudly than
///     return a half-populated `Cookies`).
pub fn sim_auto_login<C: HttpClient>(
    client: &mut C,
    msisdn: &str,
) -> Result<(Cookies, String), Error> {
    let url = SimAutoLogin::new(msisdn).url();
    let resp = client.request(HttpRequest {
        method: Method::Get,
        url,
        headers: Vec::new(),
        body: Vec::new(),
    })?;

    if resp.status != 302 {
        return Err(Error::auth(
            resp.status,
            format!(
                "authorize-ip: expected 302, got {}: {}",
                resp.status,
                short_body(&resp.body)
            ),
        ));
    }

    let location = header_value(&resp.headers, "Location")
        .ok_or_else(|| Error::auth(302, "authorize-ip: 302 without Location header"))?;

    if let Some(reason) = ggsn_block_reason(location) {
        return Err(Error::auth(302, reason));
    }

    let code = code_from_location(location).ok_or_else(|| {
        Error::auth(
            302,
            format!(
                "authorize-ip: Location has no `code` query param: {}",
                location
            ),
        )
    })?;

    let cookies = parse_set_cookies(&resp.headers).ok_or_else(|| {
        Error::auth(
            302,
            "authorize-ip: 302 carried no JSESSIONID / XSRF-TOKEN cookies",
        )
    })?;

    Ok((cookies, code))
}

fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// Extract the `code` query param from a redirect URL. We don't parse the
/// URL fully — a substring scan over `?` then `&`-separated key=value pairs
/// is sufficient and avoids dragging a URL crate into `no_std`.
fn code_from_location(location: &str) -> Option<String> {
    let query = location.split_once('?').map(|(_, q)| q)?;
    for pair in query.split('&') {
        if let Some(value) = pair.strip_prefix("code=") {
            // Strip any trailing fragment.
            let v = value.split('#').next().unwrap_or(value);
            if v.is_empty() {
                return None;
            }
            return Some(v.to_string());
        }
    }
    None
}

/// API_NOTES §3a: when the request did not transit Play's GGSN the IdP
/// redirects with `error=access_denied` and an `error_description`
/// mentioning "GGSN server name pattern". Detect that case so the CLI can
/// emit an actionable hint instead of "302 without code".
fn ggsn_block_reason(location: &str) -> Option<String> {
    let query = location.split_once('?').map(|(_, q)| q)?;
    let mut error: Option<&str> = None;
    let mut description: Option<&str> = None;
    for pair in query.split('&') {
        if let Some(v) = pair.strip_prefix("error=") {
            error = Some(v);
        } else if let Some(v) = pair.strip_prefix("error_description=") {
            description = Some(v);
        }
    }
    let err = error?;
    if !err.contains("access_denied") {
        return None;
    }
    let desc = description.unwrap_or("");
    // The hint is conservative — match on "GGSN" rather than a precise
    // wording so future server-side phrasing tweaks don't silently turn
    // this into the generic "no code" error.
    if desc.contains("GGSN") || desc.contains("ggsn") {
        return Some(
            "authorize-ip blocked: not transiting Play GGSN — pass --bind <cellular-ip> on a Play SIM"
                .to_string(),
        );
    }
    // access_denied for some other reason — surface it raw rather than
    // claiming GGSN.
    Some(format!("authorize-ip access_denied: {desc}"))
}

/// Parse the `Set-Cookie` headers from an `authorize-ip` response into a
/// [`Cookies`] struct. Returns `None` if neither `JSESSIONID` nor
/// `XSRF-TOKEN` was present — callers treat that as an auth failure rather
/// than silently constructing a half-populated session.
///
/// We only care about the `name=value` pair at the head of each
/// `Set-Cookie`; attribute soup (`Path=`, `Secure`, `HttpOnly`,
/// `Max-Age=...`) is discarded.
pub fn parse_set_cookies(headers: &[(String, String)]) -> Option<Cookies> {
    let mut jsessionid: Option<String> = None;
    let mut xsrf: Option<String> = None;
    let mut route: Option<String> = None;

    for (name, value) in headers {
        if !name.eq_ignore_ascii_case("Set-Cookie") {
            continue;
        }
        let head = value.split(';').next().unwrap_or(value).trim();
        let (k, v) = match head.split_once('=') {
            Some(kv) => kv,
            None => continue,
        };
        let v = v.trim();
        if v.is_empty() {
            continue;
        }
        match k.trim() {
            "JSESSIONID" => jsessionid = Some(v.to_string()),
            "XSRF-TOKEN" => xsrf = Some(v.to_string()),
            // Play sometimes ships the route id under a few different names;
            // we accept the common ones the gateway echoes back as ROUTEID.
            "ROUTEID" | "ROUTE_ID" | "JROUTEID" => route = Some(v.to_string()),
            _ => {}
        }
    }

    let jsessionid = jsessionid?;
    let xsrf = xsrf?;
    let mut cookies = Cookies::new(jsessionid, xsrf);
    if let Some(r) = route {
        cookies = cookies.with_route_id(r);
    }
    Some(cookies)
}

fn short_body(body: &[u8]) -> String {
    let s = core::str::from_utf8(body).unwrap_or("<binary>");
    if s.len() <= 200 {
        return s.into();
    }
    let cut = s
        .char_indices()
        .take_while(|(i, _)| *i <= 200)
        .last()
        .map(|(i, _)| i)
        .unwrap_or(0);
    let mut out = String::with_capacity(cut + 3);
    out.push_str(&s[..cut]);
    out.push_str("...");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn h(name: &str, value: &str) -> (String, String) {
        (name.to_string(), value.to_string())
    }

    #[test]
    fn parse_set_cookies_picks_name_value_pairs() {
        let hdrs = vec![
            h("Set-Cookie", "JSESSIONID=abc123; Path=/; Secure; HttpOnly"),
            h("Set-Cookie", "XSRF-TOKEN=xyz; Path=/; Secure"),
            h("Set-Cookie", "ROUTEID=.2; Path=/"),
            h("Content-Type", "text/html"),
        ];
        let c = parse_set_cookies(&hdrs).expect("cookies");
        assert_eq!(c.jsessionid, "abc123");
        assert_eq!(c.xsrf_token, "xyz");
        assert_eq!(c.route_id.as_deref(), Some(".2"));
    }

    #[test]
    fn parse_set_cookies_returns_none_when_required_pair_missing() {
        // Only XSRF-TOKEN, no JSESSIONID.
        let hdrs = vec![h("Set-Cookie", "XSRF-TOKEN=xyz; Path=/")];
        assert!(parse_set_cookies(&hdrs).is_none());
    }

    #[test]
    fn parse_set_cookies_is_header_name_case_insensitive() {
        let hdrs = vec![
            h("set-cookie", "JSESSIONID=abc; Path=/"),
            h("SET-COOKIE", "XSRF-TOKEN=xyz; Path=/"),
        ];
        let c = parse_set_cookies(&hdrs).expect("cookies");
        assert_eq!(c.jsessionid, "abc");
        assert_eq!(c.xsrf_token, "xyz");
        assert!(c.route_id.is_none());
    }

    #[test]
    fn code_from_location_extracts_param() {
        let loc = "https://firebase.play.pl/oauth-callback/?code=DEADBEEF&state=xyz";
        assert_eq!(code_from_location(loc).as_deref(), Some("DEADBEEF"));
    }

    #[test]
    fn code_from_location_returns_none_when_absent() {
        assert!(code_from_location("https://firebase.play.pl/oauth-callback/").is_none());
        assert!(code_from_location("https://firebase.play.pl/oauth-callback/?state=xyz").is_none());
    }

    #[test]
    fn ggsn_block_reason_detects_pattern() {
        let loc = "https://firebase.play.pl/oauth-callback/?error=access_denied&error_description=hint+does+not+match+GGSN+server+name+pattern";
        let reason = ggsn_block_reason(loc).expect("blocked");
        assert!(reason.contains("--bind"));
    }

    #[test]
    fn ggsn_block_reason_other_access_denied_passes_through() {
        let loc = "https://firebase.play.pl/oauth-callback/?error=access_denied&error_description=something+else";
        let reason = ggsn_block_reason(loc).expect("denied");
        assert!(reason.starts_with("authorize-ip access_denied"));
    }

    #[test]
    fn ggsn_block_reason_returns_none_on_success_path() {
        let loc = "https://firebase.play.pl/oauth-callback/?code=ABC";
        assert!(ggsn_block_reason(loc).is_none());
    }
}
