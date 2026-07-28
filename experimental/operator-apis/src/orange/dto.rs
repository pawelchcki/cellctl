//! Wire-shape structs for the `/wia/api/v1/account/status/{msisdn}` response.
//!
//! Field set is the subset we actually map into [`AccountStatus`](crate::AccountStatus);
//! everything else (`gcb`, `pc`, `xrec`, `piggy`, `ferb`, `behemotData`) is
//! ignored — `serde` drops unknown fields by default.

use alloc::string::String;
use alloc::vec::Vec;

use serde::Deserialize;

#[derive(Debug, Default, Deserialize)]
pub struct PrepaidAccountState {
    #[serde(default)]
    pub tariff: Option<String>,
    #[serde(default, rename = "accountExpiryDate")]
    pub account_expiry_date: Option<String>,
    #[serde(default)]
    pub fractions: Fractions,
    #[serde(default)]
    pub gc: Option<MoneyBucket>,
    #[serde(default)]
    pub vases: Vec<Vas>,
}

#[derive(Debug, Default, Deserialize)]
pub struct Fractions {
    #[serde(default, rename = "DATA")]
    pub data: Option<Fraction>,
    #[serde(default, rename = "VOICE")]
    pub voice: Option<Fraction>,
    #[serde(default, rename = "SMS")]
    pub sms: Option<Fraction>,
}

#[derive(Debug, Default, Deserialize)]
pub struct Fraction {
    #[serde(default)]
    pub sum: Option<Amount>,
}

/// Numeric amount with a unit string. The unit's meaning is per-fraction:
///   - DATA: kilobytes
///   - VOICE: seconds
///   - SMS: pieces (count)
///   - GC: grosze (1/100 PLN)
#[derive(Clone, Debug, Default, Deserialize)]
#[allow(dead_code)]
pub struct Amount {
    /// Some endpoints inline the value at the top level (`amount`); some wrap
    /// it inside `value.amount`. We accept either — `amount` first, fall back
    /// to `value`.
    #[serde(default)]
    pub amount: Option<f64>,
    #[serde(default)]
    pub value: Option<NestedValue>,
    #[serde(default)]
    pub unit: Option<String>,
}

impl Amount {
    /// Numeric reading regardless of which field actually carried it.
    pub fn as_f64(&self) -> Option<f64> {
        self.amount
            .or_else(|| self.value.as_ref().and_then(|v| v.amount))
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct NestedValue {
    #[serde(default)]
    pub amount: Option<f64>,
}

#[derive(Debug, Default, Deserialize)]
pub struct MoneyBucket {
    #[serde(default)]
    pub value: Option<NestedValue>,
}

#[derive(Debug, Default, Deserialize)]
pub struct Vas {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default, rename = "expiryDate")]
    pub expiry_date: Option<String>,
}
