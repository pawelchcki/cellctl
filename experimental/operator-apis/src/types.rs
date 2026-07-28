//! Common DTOs, returned by every operator's `status()` call.
//!
//! Newtype wrappers (`Bytes`, `Seconds`, `PlnGrosze`) keep wire-unit confusion
//! from leaking out of the per-operator decoders — Orange reports kilobytes
//! and grosze, Play24 reports bytes/MB/GB and PLN with two decimals, and
//! callers should not have to know which.

use alloc::string::String;
use alloc::vec::Vec;

use serde::{Deserialize, Serialize};

/// Whole bytes remaining (data allowance). The Orange decoder converts from
/// kilobytes; the Play24 decoder converts from MB / GB / PCS as appropriate.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Bytes(pub u64);

/// Whole seconds remaining (voice minutes). Orange's `fractions.VOICE` is in
/// seconds already; Play24's `MIN` is converted by multiplying by 60.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Seconds(pub u64);

/// Money in grosze (1/100 PLN). Orange reports grosze directly; Play24
/// reports PLN with two decimals and the decoder multiplies by 100.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PlnGrosze(pub i64);

/// One active VAS / add-on / package on the line.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Package {
    pub name: String,
    /// Free-form one-liner provided by the operator (e.g. "minutes left",
    /// "GB free in EU"). Optional because not every operator returns one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Raw expiry timestamp string as the operator returned it. We don't
    /// pull `chrono` into a no_std lib; rendering / parsing is the caller's
    /// problem.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expiry: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct AccountStatus {
    /// `None` when the operator's response doesn't echo the MSISDN and the
    /// caller didn't supply one out-of-band — Play24's `ms-balances` keys off
    /// `userId` and never returns the line number, for example. Distinct
    /// from `Some("")` so downstream tooling can tell "unknown" from "blank".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub msisdn: Option<String>,
    /// Plan / tariff name (e.g. "Orange Free na Kartę"). Optional because
    /// some Play24 prepaid responses don't carry one explicitly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub balance: Option<PlnGrosze>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Bytes>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice: Option<Seconds>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sms: Option<u32>,
    /// Account expiry / validity date. Raw string — see the per-operator
    /// docs for the exact format (Orange uses `"YYYY-MM-DD HH:MM:SS"`;
    /// Play24 uses RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expiry: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub packages: Vec<Package>,
}
