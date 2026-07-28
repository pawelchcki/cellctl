//! Wire-shape structs for `ms-balances/v3/balances/{userId}/main`.

use alloc::string::String;
use alloc::vec::Vec;

use serde::Deserialize;

#[derive(Debug, Default, Deserialize)]
pub(crate) struct MainBalances {
    /// Prepaid responses carry the wallet/credit balance under `main`.
    /// Postpaid omits it; we leave it optional and ignore on postpaid.
    #[serde(default)]
    pub main: Option<BalanceDto>,
    #[serde(default)]
    pub balances: Vec<BalanceDto>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[allow(dead_code)]
pub(crate) struct BalanceDto {
    #[serde(default)]
    pub id: Option<i64>,
    #[serde(default, rename = "type")]
    pub kind: Option<BalanceKind>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub value: Option<BalanceValue>,
    #[serde(default, rename = "expiresAt")]
    pub expires_at: Option<String>,
}

/// `MAIN | MINUTES | SMS_MMS | INTERNET_PL | INTERNET_EU | INTERNET_WORLD
/// | PROMO_CREDIT | TV_POINTS_CREDIT | TV_POINTS | OTHER`. New variants ship
/// without warning when the operator extends the gateway, so unknown strings
/// land in `Unknown` rather than failing the whole decode.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
pub(crate) enum BalanceKind {
    #[serde(rename = "MAIN")]
    Main,
    #[serde(rename = "MINUTES")]
    Minutes,
    #[serde(rename = "SMS_MMS")]
    SmsMms,
    #[serde(rename = "INTERNET_PL")]
    InternetPl,
    #[serde(rename = "INTERNET_EU")]
    InternetEu,
    #[serde(rename = "INTERNET_WORLD")]
    InternetWorld,
    #[serde(rename = "PROMO_CREDIT")]
    PromoCredit,
    #[serde(rename = "TV_POINTS_CREDIT")]
    TvPointsCredit,
    #[serde(rename = "TV_POINTS")]
    TvPoints,
    #[serde(rename = "OTHER")]
    Other,
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[allow(dead_code)]
pub(crate) struct BalanceValue {
    /// `Limited | Unlimited | UnlimitedWithLimit`. Informational — the
    /// decoder branches on `unit` and `current`, not on this.
    #[serde(default, rename = "type")]
    pub kind: Option<String>,
    #[serde(default)]
    pub current: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
    #[serde(default)]
    pub unit: Option<BalanceUnit>,
}

/// `GB | MB | PCS | MIN | PLN | PT | UNKNOWN`. `Unknown` covers both the
/// literal `UNKNOWN` wire value and any new unit the gateway adds — both
/// route to a no-conversion fallback in the decoder rather than guessing.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
pub(crate) enum BalanceUnit {
    #[serde(rename = "GB")]
    Gb,
    #[serde(rename = "MB")]
    Mb,
    #[serde(rename = "KB")]
    Kb,
    #[serde(rename = "PCS")]
    Pcs,
    #[serde(rename = "MIN")]
    Min,
    #[serde(rename = "S")]
    Sec,
    #[serde(rename = "PLN")]
    Pln,
    #[serde(rename = "PT")]
    Pt,
    #[default]
    #[serde(other)]
    Unknown,
}
