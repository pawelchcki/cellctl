//! Orange Polska ("Mój Orange") prepaid status.
//!
//! Auth model is OAuth2 with a long-lived `offline_token`. Two modes:
//!
//! - **4a (bootstrap)**: open [`ssolo_auth_url`] in a browser, capture the
//!   redirect code, call [`exchange_code`] → [`BootstrappedCredentials`].
//!   Run once; save the returned tokens.
//! - **4b (headless re-login)**: pass the saved `offline_token` as
//!   [`Credentials`] to [`status`]. Mints a fresh short-lived access token
//!   on every invocation via `prompt=NONE`.

use crate::error::Error;
use crate::http::HttpClient;
use crate::types::AccountStatus;

mod api;
mod auth;
mod dto;

pub use auth::{exchange_code, ssolo_auth_url};
pub use auth::{BootstrappedCredentials, Credentials, LoginTokens, SSOLO_AUTH_HOST};

pub const API_HOST: &str = "https://apigateway-prd.orange.pl";

/// Result of a [`status`] call.
#[derive(Debug)]
pub struct StatusOutcome {
    pub account: AccountStatus,
    /// `Some` when the login leg rotated the long-lived credentials — the
    /// caller must persist these, or the saved `offline_token` goes stale.
    pub rotated: Option<BootstrappedCredentials>,
}

/// A failed [`status`] call.
///
/// Rotation happens on the login leg, which runs *before* the account call.
/// Once the gateway has issued a replacement `offline_token`, the caller's
/// saved one may already be dead — so a transient failure downstream must not
/// swallow the replacement, or the account is stranded with no working
/// credential and no way to re-bootstrap headlessly. `rotated` carries it out
/// alongside the error for exactly that case.
#[derive(Debug, thiserror::Error)]
#[error("{error}")]
pub struct StatusError {
    pub error: Error,
    pub rotated: Option<BootstrappedCredentials>,
}

impl From<Error> for StatusError {
    /// Failures before the login leg completes have nothing to preserve.
    fn from(error: Error) -> Self {
        Self {
            error,
            rotated: None,
        }
    }
}

/// Fetch the current prepaid plan + remaining minutes / GB / SMS for `msisdn`.
///
/// Mints a fresh access token from the offline token on every call — that's
/// per-design for v1 (see plan §"Deferred"), since the offline token is the
/// durable credential and we want a stateless "give me the status" entrypoint.
pub fn status<C: HttpClient>(
    client: &mut C,
    creds: &Credentials,
) -> Result<StatusOutcome, StatusError> {
    let tokens = auth::login(client, creds)?;
    let rotated = tokens.rotated;
    match api::account_status(client, &creds.msisdn, &tokens.access_token) {
        Ok(account) => Ok(StatusOutcome { account, rotated }),
        Err(error) => Err(StatusError { error, rotated }),
    }
}
