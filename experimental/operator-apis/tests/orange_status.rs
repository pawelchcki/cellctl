#![cfg(feature = "orange")]

mod common;

use common::{CannedResponse, MockHttpClient};
use operator_apis::orange::{self, Credentials};
use operator_apis::{Bytes, PlnGrosze, Seconds};

const AUTHORIZE: &[u8] = include_bytes!("../fixtures/orange_authorize.json");
const TOKEN: &[u8] = include_bytes!("../fixtures/orange_token.json");
const STATUS: &[u8] = include_bytes!("../fixtures/orange_account_status.json");

#[test]
fn orange_status_decodes_fixture() {
    let mut http = MockHttpClient::new(vec![
        CannedResponse::ok(AUTHORIZE.to_vec()),
        CannedResponse::ok(TOKEN.to_vec()),
        CannedResponse::ok(STATUS.to_vec()),
    ]);
    let creds = Credentials::new("48000000000", "fixture-offline-token");

    let outcome = orange::status(&mut http, &creds).expect("status decode");
    // The token fixture rotates the offline_token — the rotation must
    // surface so the caller can persist the replacement.
    let rotated = outcome.rotated.as_ref().expect("rotated tokens surface");
    assert_eq!(rotated.offline_token, "fixture-offline-token-rotated");
    let s = outcome.account;

    assert_eq!(s.msisdn.as_deref(), Some("48000000000"));
    assert_eq!(s.plan_name.as_deref(), Some("Orange Free na Kartę"));
    assert_eq!(s.balance, Some(PlnGrosze(1234)));
    // 5 242 880 KB → 5 GiB exactly.
    assert_eq!(s.data, Some(Bytes(5_242_880 * 1024)));
    assert_eq!(s.voice, Some(Seconds(1800)));
    assert_eq!(s.sms, Some(250));
    assert_eq!(s.expiry.as_deref(), Some("2026-08-12 00:00:00"));
    assert_eq!(s.packages.len(), 2);
    assert_eq!(s.packages[0].name, "Pakiet GB Free");
    assert_eq!(
        s.packages[0].description.as_deref(),
        Some("5 GB Internet w Polsce")
    );
    assert_eq!(s.packages[0].expiry.as_deref(), Some("2026-05-12 23:59:59"));

    // Three roundtrips: authorize, token, account/status.
    assert_eq!(http.seen.len(), 3);
    assert!(http.seen[0].url.contains("/caap/caaptoken/v1/authorize"));
    assert!(http.seen[1].url.contains("/caap/caaptoken/v1/token"));
    assert!(http.seen[2]
        .url
        .ends_with("/wia/api/v1/account/status/48000000000"));
    // Bearer token from the fixture should be wired into headers[2].
    let auth_header = http.seen[2]
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("Authorization"))
        .expect("Authorization header on /wia call");
    assert_eq!(auth_header.1, "Bearer fixture-access-token");
}

#[test]
fn orange_auth_failure_surfaces_as_auth_error() {
    let mut http = MockHttpClient::new(vec![CannedResponse {
        status: 401,
        body: br#"{"code":-1,"message":"Unauthorized"}"#.to_vec(),
        ..Default::default()
    }]);
    let creds = Credentials::new("48000000000", "expired-token");
    let err = orange::status(&mut http, &creds).expect_err("auth must fail");
    match err.error {
        operator_apis::Error::Auth { status: 401, .. } => {}
        other => panic!("expected Auth(status=401), got {other:?}"),
    }
}

#[test]
fn orange_authorize_400_is_auth() {
    let mut http = MockHttpClient::new(vec![CannedResponse {
        status: 400,
        body: br#"{"error":"invalid_grant"}"#.to_vec(),
        ..Default::default()
    }]);
    let creds = Credentials::new("48000000000", "tok");
    let err = orange::status(&mut http, &creds).expect_err("must fail");
    assert!(matches!(
        err.error,
        operator_apis::Error::Auth { status: 400, .. }
    ));
}

#[test]
fn orange_authorize_403_is_auth() {
    let mut http = MockHttpClient::new(vec![CannedResponse {
        status: 403,
        body: br#"{"error":"forbidden"}"#.to_vec(),
        ..Default::default()
    }]);
    let creds = Credentials::new("48000000000", "tok");
    let err = orange::status(&mut http, &creds).expect_err("must fail");
    assert!(matches!(
        err.error,
        operator_apis::Error::Auth { status: 403, .. }
    ));
}

#[test]
fn orange_authorize_5xx_is_operator() {
    let mut http = MockHttpClient::new(vec![CannedResponse {
        status: 503,
        body: b"<html>maintenance</html>".to_vec(),
        ..Default::default()
    }]);
    let creds = Credentials::new("48000000000", "tok");
    let err = orange::status(&mut http, &creds).expect_err("must fail");
    assert!(matches!(
        err.error,
        operator_apis::Error::Operator { status: 503, .. }
    ));
}

#[test]
fn orange_status_401_after_token_succeeds_is_auth() {
    // Authorize + token succeed, but the /wia call rejects the bearer —
    // common scope-mismatch / device-binding case. Must surface as Auth
    // so the CLI prompts re-bootstrap rather than swallowing as 5xx.
    let mut http = MockHttpClient::new(vec![
        CannedResponse::ok(AUTHORIZE.to_vec()),
        CannedResponse::ok(TOKEN.to_vec()),
        CannedResponse {
            status: 401,
            body: br#"{"error":"insufficient_scope"}"#.to_vec(),
            ..Default::default()
        },
    ]);
    let creds = Credentials::new("48000000000", "tok");
    let err = orange::status(&mut http, &creds).expect_err("must fail");
    assert!(matches!(
        err.error,
        operator_apis::Error::Auth { status: 401, .. }
    ));
}

#[test]
fn orange_status_failure_after_rotation_preserves_new_tokens() {
    // Regression: the login leg rotated the offline_token (the TOKEN fixture
    // carries a replacement), then /wia/account/status failed. Dropping the
    // rotation here strands the account — the saved offline_token may already
    // be dead and there is no headless way to mint another.
    let mut http = MockHttpClient::new(vec![
        CannedResponse::ok(AUTHORIZE.to_vec()),
        CannedResponse::ok(TOKEN.to_vec()),
        CannedResponse {
            status: 503,
            body: b"<html>maintenance</html>".to_vec(),
            ..Default::default()
        },
    ]);
    let creds = Credentials::new("48000000000", "fixture-offline-token");
    let err = orange::status(&mut http, &creds).expect_err("must fail");
    assert!(matches!(
        err.error,
        operator_apis::Error::Operator { status: 503, .. }
    ));
    let rotated = err
        .rotated
        .as_ref()
        .expect("rotation must survive the error");
    assert_eq!(rotated.offline_token, "fixture-offline-token-rotated");
}

#[test]
fn orange_status_failure_before_login_completes_has_no_rotation() {
    // The authorize leg fails, so nothing was rotated — `rotated` must stay
    // `None` rather than being conjured from a partial flow.
    let mut http = MockHttpClient::new(vec![CannedResponse {
        status: 401,
        body: br#"{"code":-1,"message":"Unauthorized"}"#.to_vec(),
        ..Default::default()
    }]);
    let creds = Credentials::new("48000000000", "expired-token");
    let err = orange::status(&mut http, &creds).expect_err("must fail");
    assert!(err.rotated.is_none());
}

#[test]
fn orange_status_decode_failure_carries_stage() {
    // /wia/account/status returns 200 with JSON we can't deserialize —
    // the Decode error must point at the stage rather than handing the
    // user a bare serde message with no idea which call failed.
    let mut http = MockHttpClient::new(vec![
        CannedResponse::ok(AUTHORIZE.to_vec()),
        CannedResponse::ok(TOKEN.to_vec()),
        CannedResponse::ok(b"not-json".to_vec()),
    ]);
    let creds = Credentials::new("48000000000", "tok");
    let err = orange::status(&mut http, &creds).expect_err("must fail");
    match err.error {
        operator_apis::Error::Decode { stage, .. } => {
            assert_eq!(stage, "/wia/account/status");
        }
        other => panic!("expected Decode error, got {other:?}"),
    }
}

#[test]
fn orange_transport_error_surfaces_as_transport() {
    // The mock returns no canned response → its own `Other` variant fires.
    let mut http = MockHttpClient::new(vec![]);
    let creds = Credentials::new("48000000000", "tok");
    let err = orange::status(&mut http, &creds).expect_err("must fail");
    assert!(matches!(err.error, operator_apis::Error::Transport(_)));
}
