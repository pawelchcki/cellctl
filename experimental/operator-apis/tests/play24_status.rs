#![cfg(feature = "play24")]

mod common;

use common::{CannedResponse, MockHttpClient};
use operator_apis::play24::{self, Cookies, Credentials};
use operator_apis::{Bytes, PlnGrosze, Seconds};

const FIXTURE: &[u8] = include_bytes!("../fixtures/play24_balances_main.json");

#[test]
fn play24_status_decodes_fixture() {
    let mut http = MockHttpClient::new(vec![CannedResponse::ok(FIXTURE.to_vec())]);
    let cookies = Cookies::new("JSID-fixture", "XSRF-fixture").with_route_id(".2");
    let creds = Credentials::new("USER42", cookies).with_msisdn("48000000000");

    let s = play24::status(&mut http, &creds).expect("status decode");

    assert_eq!(s.msisdn.as_deref(), Some("48000000000"));
    assert_eq!(s.plan_name.as_deref(), Some("Bez limitu Polska"));
    // 12.34 PLN → 1234 grosze.
    assert_eq!(s.balance, Some(PlnGrosze(1234)));
    // 5 GB Polish internet → 5 * 1024^3 bytes.
    assert_eq!(s.data, Some(Bytes(5_u64 * 1024 * 1024 * 1024)));
    // 480 minutes → 28800 seconds.
    assert_eq!(s.voice, Some(Seconds(28800)));
    assert_eq!(s.sms, Some(250));
    // Account validity is the wallet (`main`) expiry, not the earlier date
    // the packages roll over on — the fixture deliberately separates them.
    assert_eq!(s.expiry.as_deref(), Some("2026-08-12T23:59:59+02:00"));
    assert!(
        s.packages
            .iter()
            .all(|p| p.expiry.as_deref() != s.expiry.as_deref()),
        "account expiry must not be a package expiry"
    );
    // All four wire-balance entries get re-emitted as packages so callers
    // can show the full breakdown.
    assert_eq!(s.packages.len(), 4);
    assert_eq!(s.packages[0].name, "Bez limitu Polska");
    assert_eq!(s.packages[2].name, "Internet w Polsce");

    assert_eq!(http.seen.len(), 1);
    assert!(http.seen[0]
        .url
        .ends_with("/cloud/play24/gateway/ms-balances/v3/balances/USER42/main"));
    let cookie_header = http.seen[0]
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("Cookie"))
        .expect("Cookie header");
    assert!(cookie_header.1.contains("JSESSIONID=JSID-fixture"));
    assert!(cookie_header.1.contains("XSRF-TOKEN=XSRF-fixture"));
    assert!(cookie_header.1.contains("ROUTEID=.2"));
}

#[test]
fn play24_expiry_falls_back_to_longest_package_without_main() {
    // Postpaid responses omit the `main` wallet balance entirely; with no
    // account-level date to read, the longest package expiry is the best
    // available proxy.
    let body = br#"{"balances":[
        {"type":"MINUTES","name":"A","expiresAt":"2026-05-12T23:59:59+02:00"},
        {"type":"SMS_MMS","name":"B","expiresAt":"2026-06-30T23:59:59+02:00"}
    ]}"#;
    let mut http = MockHttpClient::new(vec![CannedResponse::ok(body.to_vec())]);
    let creds = Credentials::new("USER42", Cookies::new("J", "X"));

    let s = play24::status(&mut http, &creds).expect("status decode");
    assert_eq!(s.expiry.as_deref(), Some("2026-06-30T23:59:59+02:00"));
}

#[test]
fn play24_session_expiry_surfaces_as_auth_error() {
    let mut http = MockHttpClient::new(vec![CannedResponse {
        status: 401,
        body: b"".to_vec(),
        ..Default::default()
    }]);
    let cookies = Cookies::new("expired", "expired");
    let creds = Credentials::new("USER42", cookies);
    let err = play24::status(&mut http, &creds).expect_err("must fail");
    assert!(matches!(
        err,
        operator_apis::Error::Auth { status: 401, .. }
    ));
}

#[test]
fn play24_403_is_auth() {
    let mut http = MockHttpClient::new(vec![CannedResponse {
        status: 403,
        body: b"".to_vec(),
        ..Default::default()
    }]);
    let cookies = Cookies::new("expired", "expired");
    let creds = Credentials::new("USER42", cookies);
    let err = play24::status(&mut http, &creds).expect_err("must fail");
    assert!(matches!(
        err,
        operator_apis::Error::Auth { status: 403, .. }
    ));
}

#[test]
fn play24_5xx_is_operator() {
    let mut http = MockHttpClient::new(vec![CannedResponse {
        status: 502,
        body: b"<html>".to_vec(),
        ..Default::default()
    }]);
    let cookies = Cookies::new("a", "b");
    let creds = Credentials::new("USER42", cookies);
    let err = play24::status(&mut http, &creds).expect_err("must fail");
    assert!(matches!(
        err,
        operator_apis::Error::Operator { status: 502, .. }
    ));
}

#[test]
fn play24_without_msisdn_leaves_field_none() {
    // Regression: callers who don't pass `--msisdn` must not get a blank
    // string in the JSON output (which downstream tools confuse with
    // "operator returned empty"). `None` is the only honest answer.
    let mut http = MockHttpClient::new(vec![CannedResponse::ok(FIXTURE.to_vec())]);
    let cookies = Cookies::new("J", "X");
    let creds = Credentials::new("USER42", cookies);
    let s = play24::status(&mut http, &creds).expect("decode");
    assert_eq!(s.msisdn, None);
}

#[test]
fn play24_decode_failure_carries_stage() {
    let mut http = MockHttpClient::new(vec![CannedResponse::ok(b"not-json".to_vec())]);
    let cookies = Cookies::new("a", "b");
    let creds = Credentials::new("USER42", cookies);
    let err = play24::status(&mut http, &creds).expect_err("must fail");
    match err {
        operator_apis::Error::Decode { stage, .. } => assert_eq!(stage, "ms-balances"),
        other => panic!("expected Decode, got {other:?}"),
    }
}

#[test]
fn play24_sim_auto_login_extracts_cookies_and_code() {
    // Happy path: 302 from authorize-ip carries Set-Cookie + Location.
    // Mirrors the wire shape from API_NOTES §3a.
    let mut http = MockHttpClient::new(vec![CannedResponse::with(
        302,
        vec![
            ("Set-Cookie", "JSESSIONID=ABC123; Path=/; Secure; HttpOnly"),
            ("Set-Cookie", "XSRF-TOKEN=XYZ; Path=/; Secure"),
            ("Set-Cookie", "ROUTEID=.2; Path=/"),
            (
                "Location",
                "https://firebase.play.pl/oauth-callback/?code=DEADBEEF&state=xyz",
            ),
        ],
        Vec::new(),
    )]);

    let (cookies, code) = play24::sim_auto_login(&mut http, "48000000000").expect("sim_auto_login");
    assert_eq!(cookies.jsessionid, "ABC123");
    assert_eq!(cookies.xsrf_token, "XYZ");
    assert_eq!(cookies.route_id.as_deref(), Some(".2"));
    assert_eq!(code, "DEADBEEF");

    // The driver must hit oauth.play.pl with the documented query shape.
    assert_eq!(http.seen.len(), 1);
    let url = &http.seen[0].url;
    assert!(url.starts_with("https://oauth.play.pl/oauth/authorize-ip?"));
    assert!(url.contains("hint=48000000000"));
    assert!(url.contains("client_id=play24_app"));
    assert!(url.contains("response_type=code"));
    assert!(url.contains("redirect_uri=https%3A%2F%2Ffirebase.play.pl%2Foauth-callback%2F"));
}

#[test]
fn play24_sim_auto_login_surfaces_ggsn_block_with_hint() {
    // Off-network probe: IdP redirects with access_denied + GGSN hint.
    // Operator should get an actionable --bind suggestion, not "no code".
    let mut http = MockHttpClient::new(vec![CannedResponse::with(
        302,
        vec![(
            "Location",
            "https://firebase.play.pl/oauth-callback/?error=access_denied&error_description=hint+does+not+match+GGSN+server+name+pattern",
        )],
        Vec::new(),
    )]);

    let err = play24::sim_auto_login(&mut http, "48000000000").expect_err("must fail");
    match err {
        operator_apis::Error::Auth { status, reason } => {
            assert_eq!(status, 302);
            assert!(reason.contains("--bind"), "reason was: {reason}");
            assert!(reason.contains("GGSN"));
        }
        other => panic!("expected Auth, got {other:?}"),
    }
}

#[test]
fn play24_sim_auto_login_rejects_non_302() {
    // If the IdP returns 200 with an HTML page, treat that as auth failure
    // rather than blindly looking for a Location header.
    let mut http = MockHttpClient::new(vec![CannedResponse::with(
        200,
        Vec::<(&str, &str)>::new(),
        b"<html>login form</html>".to_vec(),
    )]);

    let err = play24::sim_auto_login(&mut http, "48000000000").expect_err("must fail");
    match err {
        operator_apis::Error::Auth { status, .. } => assert_eq!(status, 200),
        other => panic!("expected Auth, got {other:?}"),
    }
}

#[test]
fn play24_sim_auto_login_rejects_302_without_cookies() {
    // 302 with a code but no Set-Cookie — defensive check; the IdP has
    // never been observed to do this, but we'd rather fail loudly than
    // hand back an unusable Cookies.
    let mut http = MockHttpClient::new(vec![CannedResponse::with(
        302,
        vec![(
            "Location",
            "https://firebase.play.pl/oauth-callback/?code=ABC",
        )],
        Vec::new(),
    )]);

    let err = play24::sim_auto_login(&mut http, "48000000000").expect_err("must fail");
    match err {
        operator_apis::Error::Auth { status, reason } => {
            assert_eq!(status, 302);
            assert!(reason.contains("JSESSIONID"));
        }
        other => panic!("expected Auth, got {other:?}"),
    }
}
