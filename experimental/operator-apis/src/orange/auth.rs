//! Orange CAAP authentication — two modes:
//!
//! **4a — First-time bootstrap** (browser-assisted OAuth2 Authorization Code):
//!   1. Caller opens the SSOLO portal URL from [`ssolo_auth_url`] in a browser.
//!   2. User logs in with their Orange account credentials.
//!   3. SSOLO redirects to the caller-supplied `redirect_uri` with `?code=<execution_code>`.
//!   4. Caller passes the code to [`exchange_code`] → [`BootstrappedCredentials`].
//!
//! **4b — Headless re-login** (`prompt=NONE`) using a saved `offline_token`:
//!   1. POST `/caap/caaptoken/v1/authorize` → `authenticationId` (one-shot code)
//!   2. POST `/caap/caaptoken/v1/token` (`grant_type=execution_code`) → `access_token`

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use serde::Deserialize;

use crate::error::{short_body, Error};
use crate::http::{HttpClient, HttpRequest, Method};

use super::API_HOST;

const MOBIAPP_CLIENT_ID: &str = "mobiapp";
/// Fixed per `API_NOTES.md` — public client id, not a secret.
pub const X_API_KEY: &str = "AkWwc1UIBmg049NurALAr7kUdKfgrsqF";

/// CAAP SSO portal — handles the interactive browser leg of the OAuth2 flow.
pub const SSOLO_AUTH_HOST: &str = "https://ssolo.online.orange.pl";

#[derive(Clone)]
pub struct Credentials {
    /// MSISDN in international form, e.g. `48xxxxxxxxx`.
    pub msisdn: String,
    /// Long-lived `offline_token` minted by the SMS bootstrap flow.
    pub offline_token: String,
    /// Optional device token saved alongside the offline token. Some accounts
    /// require this in `login_hint`; absent on freshly-bootstrapped tokens.
    pub device_token: Option<String>,
    /// Friendly device name announced to the gateway. Defaults to `cellctl`
    /// when constructed via [`Credentials::new`].
    pub device_name: String,
}

// Manual Debug — `offline_token` and `device_token` are bearer-equivalent
// secrets; never let a `tracing` / `log` / panic message leak them.
impl core::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Credentials")
            .field("msisdn", &self.msisdn)
            .field("offline_token", &"<redacted>")
            .field(
                "device_token",
                &self.device_token.as_ref().map(|_| "<redacted>"),
            )
            .field("device_name", &self.device_name)
            .finish()
    }
}

impl Credentials {
    pub fn new(msisdn: impl Into<String>, offline_token: impl Into<String>) -> Self {
        Self {
            msisdn: msisdn.into(),
            offline_token: offline_token.into(),
            device_token: None,
            device_name: "cellctl".to_string(),
        }
    }

    pub fn with_device_token(mut self, device_token: impl Into<String>) -> Self {
        self.device_token = Some(device_token.into());
        self
    }

    pub fn with_device_name(mut self, name: impl Into<String>) -> Self {
        self.device_name = name.into();
        self
    }
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct AuthorizeResp {
    #[serde(rename = "authenticationId")]
    authentication_id: String,
    #[serde(default)]
    state: String,
}

/// Credentials obtained from a first-time [`exchange_code`] call.
/// Save both values — `offline_token` is required for every subsequent
/// headless re-login; `device_token`, when present, must be passed as
/// `--device-token` so the gateway's `login_hint` check passes.
#[derive(Clone)]
pub struct BootstrappedCredentials {
    pub offline_token: String,
    /// Present on some accounts. Absent on freshly-bootstrapped tokens.
    pub device_token: Option<String>,
}

// Manual Debug — both tokens are bearer-equivalent secrets.
impl core::fmt::Debug for BootstrappedCredentials {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("BootstrappedCredentials")
            .field("offline_token", &"<redacted>")
            .field(
                "device_token",
                &self.device_token.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

#[derive(Debug, Deserialize)]
struct TokenResp {
    access_token: String,
    /// Present when the gateway rotates / issues a new `offline_token`.
    #[serde(default)]
    offline_token: Option<String>,
    /// Device-scoped token issued alongside `offline_token` on some accounts.
    #[serde(default)]
    device_token: Option<String>,
}

/// Build the SSOLO browser-login URL for the first-time OAuth2 bootstrap.
///
/// Direct a browser (or WebView) to the returned URL. After the user
/// authenticates on the Orange SSO portal, the browser redirects to
/// `redirect_uri?code=<execution_code>&state=<state>`. Extract `code`
/// from the redirect and pass it to [`exchange_code`].
pub fn ssolo_auth_url(redirect_uri: &str, state: &str, nonce: &str) -> alloc::string::String {
    format!(
        "{SSOLO_AUTH_HOST}/capGui/\
?client_id={MOBIAPP_CLIENT_ID}\
&redirect_uri={redirect}\
&response_type=code\
&scope=openid+session+identity_customer\
&state={state}\
&nonce={nonce}",
        redirect = url_encode(redirect_uri),
        state = url_encode(state),
        nonce = url_encode(nonce),
    )
}

/// Exchange a one-shot `execution_code` (from the SSOLO redirect) for a
/// long-lived `offline_token`.
///
/// This is step 4a — the interactive bootstrap. Call it once, save the
/// returned [`BootstrappedCredentials`], and use them with [`login`]
/// for all subsequent headless re-logins.
pub fn exchange_code<C: HttpClient>(
    client: &mut C,
    code: &str,
    state: &str,
) -> Result<BootstrappedCredentials, Error> {
    let token_url = format!(
        "{API_HOST}/caap/caaptoken/v1/token\
?grant_type=execution_code\
&code={code}\
&client_id={MOBIAPP_CLIENT_ID}\
&state={state}",
        code = url_encode(code),
        state = url_encode(state),
    );

    let resp = client.request(HttpRequest {
        method: Method::Post,
        url: token_url,
        headers: common_headers(),
        body: Vec::new(),
    })?;

    let tok: TokenResp = decode_status(resp.status, &resp.body, "bootstrap/token")?;

    let offline_token = tok.offline_token.ok_or_else(|| {
        Error::decode_msg("bootstrap/token", "response missing offline_token field")
    })?;

    Ok(BootstrappedCredentials {
        offline_token,
        device_token: tok.device_token,
    })
}

/// Tokens minted by a headless re-login ([`login`]).
pub struct LoginTokens {
    /// Short-lived bearer for subsequent `/wia/...` calls.
    pub access_token: String,
    /// `Some` when the gateway rotated the long-lived credentials during the
    /// re-login. The caller MUST persist these — the previously saved
    /// `offline_token` may stop working once its replacement is issued.
    pub rotated: Option<BootstrappedCredentials>,
}

// Manual Debug — every field is a bearer-equivalent secret.
impl core::fmt::Debug for LoginTokens {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("LoginTokens")
            .field("access_token", &"<redacted>")
            .field("rotated", &self.rotated.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// Drive the two-step caap flow and return the minted tokens. The caller
/// tags `access_token` as `Authorization: Bearer ...` on subsequent
/// /wia/... calls and persists `rotated` when present.
pub fn login<C: HttpClient>(client: &mut C, creds: &Credentials) -> Result<LoginTokens, Error> {
    // State+nonce are required by the OAuth params shape but the gateway
    // doesn't validate them server-side; a fixed pair is sufficient and
    // avoids dragging an RNG into a no_std lib that has no other use for one.
    let state = "cellctl-state";
    let nonce = "cellctl-nonce";

    let mut authorize_url = format!(
        "{API_HOST}/caap/caaptoken/v1/authorize\
?scope=openid+session+identity_customer\
&prompt=NONE\
&response_type=code\
&state={state}&nonce={nonce}\
&client_id={MOBIAPP_CLIENT_ID}\
&offline_token={token}",
        token = url_encode(&creds.offline_token),
    );
    if let Some(dt) = creds.device_token.as_deref() {
        // login_hint is wrapped in literal quotes per the API doc:
        //   login_hint=%22DEVICE_TOKEN%3D<saved device_token>%22
        authorize_url.push_str("&login_hint=");
        authorize_url.push_str(&url_encode(&format!("\"DEVICE_TOKEN={dt}\"")));
    }

    let body = serde_json::to_vec(&serde_json::json!({
        "DEVICE_NAME": creds.device_name,
    }))
    .map_err(|e| Error::decode_msg("authorize/body", e.to_string()))?;

    let resp = client.request(HttpRequest {
        method: Method::Post,
        url: authorize_url,
        headers: common_headers(),
        body,
    })?;
    let auth: AuthorizeResp = decode_status(resp.status, &resp.body, "authorize")?;

    let token_url = format!(
        "{API_HOST}/caap/caaptoken/v1/token\
?grant_type=execution_code\
&code={code}&client_id={MOBIAPP_CLIENT_ID}&state={state}",
        code = url_encode(&auth.authentication_id),
    );

    let resp = client.request(HttpRequest {
        method: Method::Post,
        url: token_url,
        headers: common_headers(),
        body: Vec::new(),
    })?;
    let tok: TokenResp = decode_status(resp.status, &resp.body, "token")?;
    // The gateway may rotate the long-lived tokens on re-login. Surface them
    // instead of silently dropping them — otherwise the caller's saved
    // offline_token goes permanently stale.
    let rotated = tok
        .offline_token
        .map(|offline_token| BootstrappedCredentials {
            offline_token,
            device_token: tok.device_token,
        });
    Ok(LoginTokens {
        access_token: tok.access_token,
        rotated,
    })
}

pub fn common_headers() -> Vec<(String, String)> {
    vec![
        ("X-Api-Key".into(), X_API_KEY.into()),
        ("X-OPL-AppVersion".into(), "5.142.1".into()),
        ("X-OPL-Platform".into(), "Android".into()),
        // Per API_NOTES the gateway doesn't actually verify this, only the
        // shape (64-char hex). A fixed value is sufficient for replay.
        (
            "X-OPL-Device".into(),
            "0000000000000000000000000000000000000000000000000000000000000000".into(),
        ),
        ("X-OPL-RequestSource".into(), "mobiapp".into()),
        ("Content-Type".into(), "application/json".into()),
        ("Accept".into(), "application/json".into()),
    ]
}

fn decode_status<T: for<'de> Deserialize<'de>>(
    status: u16,
    body: &[u8],
    stage: &str,
) -> Result<T, Error> {
    if !(200..300).contains(&status) {
        // Auth failures (400/401/403 from the caap stage) are categorically
        // different from /wia/... 5xx — surface them as `Auth` so the CLI
        // can suggest "refresh your offline_token".
        if matches!(status, 400 | 401 | 403) {
            return Err(Error::auth(
                status,
                format!("{stage}: {}", short_body(body)),
            ));
        }
        return Err(Error::operator(
            status,
            format!("{stage}: {}", short_body(body)),
        ));
    }
    serde_json::from_slice(body).map_err(|e| Error::decode(stage, &e))
}

/// Minimal RFC 3986 percent-encoder for query parameters. Encodes everything
/// outside the unreserved set — that's the conservative default and keeps
/// round-trip stability with the gateway, which echoes some tokens back.
pub(crate) fn url_encode(s: &str) -> alloc::string::String {
    let mut out = alloc::string::String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push('%');
                out.push(hex_nib(b >> 4));
                out.push(hex_nib(b & 0xF));
            }
        }
    }
    out
}

fn hex_nib(n: u8) -> char {
    match n {
        0..=9 => (b'0' + n) as char,
        10..=15 => (b'A' + (n - 10)) as char,
        _ => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{HttpError, HttpResponse};

    #[test]
    fn ssolo_auth_url_percent_encodes_state_and_nonce() {
        // `=`, `&`, `+` in a caller-supplied state must not splice new query
        // parameters into the URL (or turn into a space server-side).
        let url = ssolo_auth_url("http://127.0.0.1:7777/callback", "a=b&c+d", "n=1&x");
        assert!(url.contains("&state=a%3Db%26c%2Bd&"), "url: {url}");
        assert!(url.ends_with("&nonce=n%3D1%26x"), "url: {url}");
        assert!(!url.contains("state=a=b"), "url: {url}");
    }

    /// Captures request URLs; always answers with a canned 200.
    struct CaptureClient {
        body: &'static [u8],
        urls: alloc::vec::Vec<String>,
    }

    impl HttpClient for CaptureClient {
        fn request(&mut self, req: HttpRequest) -> Result<HttpResponse, HttpError> {
            self.urls.push(req.url);
            Ok(HttpResponse {
                status: 200,
                headers: alloc::vec::Vec::new(),
                body: self.body.to_vec(),
            })
        }
    }

    #[test]
    fn exchange_code_percent_encodes_state() {
        let mut http = CaptureClient {
            body: br#"{"access_token":"a","offline_token":"o"}"#,
            urls: alloc::vec::Vec::new(),
        };
        let creds = exchange_code(&mut http, "the-code", "s=1&evil=2+3").unwrap();
        assert_eq!(creds.offline_token, "o");
        assert!(
            http.urls[0].ends_with("&state=s%3D1%26evil%3D2%2B3"),
            "url: {}",
            http.urls[0]
        );
    }

    #[test]
    fn login_surfaces_rotated_tokens() {
        let mut http = CaptureClient {
            body: br#"{"authenticationId":"id","access_token":"at","offline_token":"new-ot","device_token":"new-dt"}"#,
            urls: alloc::vec::Vec::new(),
        };
        let tokens = login(&mut http, &Credentials::new("48000000000", "old-ot")).unwrap();
        assert_eq!(tokens.access_token, "at");
        let rotated = tokens.rotated.expect("rotated tokens must surface");
        assert_eq!(rotated.offline_token, "new-ot");
        assert_eq!(rotated.device_token.as_deref(), Some("new-dt"));
    }

    #[test]
    fn login_without_rotation_reports_none() {
        let mut http = CaptureClient {
            body: br#"{"authenticationId":"id","access_token":"at"}"#,
            urls: alloc::vec::Vec::new(),
        };
        let tokens = login(&mut http, &Credentials::new("48000000000", "ot")).unwrap();
        assert_eq!(tokens.access_token, "at");
        assert!(tokens.rotated.is_none());
    }

    #[test]
    fn login_tokens_debug_redacts_secrets() {
        let tokens = LoginTokens {
            access_token: "sekret-at".into(),
            rotated: Some(BootstrappedCredentials {
                offline_token: "sekret-ot".into(),
                device_token: None,
            }),
        };
        let dbg = format!("{tokens:?}");
        assert!(!dbg.contains("sekret"), "debug leaked a token: {dbg}");
        assert!(dbg.contains("<redacted>"));
    }
}
