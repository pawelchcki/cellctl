//! Play24 (P4 sp. z o.o.) prepaid status.
//!
//! Auth model is session cookies, not Bearer tokens. v1 of this module only
//! implements the "I already have cookies" replay path — the full FIDO2
//! token-refresh dance is out of scope for embedded/CLI use cases.

use crate::error::Error;
use crate::http::HttpClient;
use crate::types::AccountStatus;

mod api;
mod auth;
mod dto;

pub use auth::{sim_auto_login, Cookies, Credentials, SimAutoLogin};

pub const API_HOST: &str = "https://play24-cloud.play.pl";
pub const OAUTH_HOST: &str = "https://oauth.play.pl";

/// Fetch the prepaid plan + remaining minutes / GB / SMS for the line
/// identified by `creds.user_id`. Plays the cookies the caller supplies as-is
/// against `ms-balances/v3/balances/{userId}/main`.
pub fn status<C: HttpClient>(client: &mut C, creds: &Credentials) -> Result<AccountStatus, Error> {
    api::main_balances(client, creds)
}
