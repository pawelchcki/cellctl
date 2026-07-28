//! `ms-balances/v3/balances/{userId}/main` request + AccountStatus mapping.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::error::{short_body, Error};
use crate::http::{HttpClient, HttpRequest, Method};
use crate::types::{AccountStatus, Bytes, Package, PlnGrosze, Seconds};

use super::auth::Credentials;
use super::dto::{BalanceDto, BalanceKind, BalanceUnit, BalanceValue, MainBalances};
use super::API_HOST;

pub fn main_balances<C: HttpClient>(
    client: &mut C,
    creds: &Credentials,
) -> Result<AccountStatus, Error> {
    let url = format!(
        "{API_HOST}/cloud/play24/gateway/ms-balances/v3/balances/{user_id}/main",
        user_id = creds.user_id,
    );

    let body = b"{\"serviceKind\":\"VOICE\",\"serviceType\":\"PREPAID\"}".to_vec();

    let headers: Vec<(String, String)> = vec![
        ("Content-Type".into(), "application/json".into()),
        ("Accept".into(), "application/json".into()),
        ("Cookie".into(), creds.cookies.header_value()),
        // The app's Authenticator silently retries on 401 with a FIDO2
        // refresh; we don't have FIDO2 plumbing here, so a 401 surfaces.
        // Setting X-XSRF-TOKEN explicitly mirrors the OkHttp interceptor's
        // behaviour on POST and avoids 403s on hosts that enforce CSRF.
        ("X-XSRF-TOKEN".into(), creds.cookies.xsrf_token.clone()),
    ];

    let resp = client.request(HttpRequest {
        method: Method::Post,
        url,
        headers,
        body,
    })?;

    if resp.status == 401 || resp.status == 403 {
        return Err(Error::auth(
            resp.status,
            "ms-balances: session cookies likely expired",
        ));
    }
    if !(200..300).contains(&resp.status) {
        return Err(Error::operator(
            resp.status,
            format!("ms-balances: {}", short_body(&resp.body)),
        ));
    }

    let main: MainBalances =
        serde_json::from_slice(&resp.body).map_err(|e| Error::decode("ms-balances", &e))?;

    Ok(map_main(creds.msisdn.clone(), main))
}

fn map_main(msisdn: Option<String>, main: MainBalances) -> AccountStatus {
    let mut data: Option<Bytes> = None;
    let mut voice: Option<Seconds> = None;
    let mut sms: Option<u32> = None;
    let mut packages: Vec<Package> = Vec::new();
    let mut plan_name: Option<String> = None;

    let balance = main.main.as_ref().and_then(money_grosze);

    for bal in &main.balances {
        match bal.kind.unwrap_or(BalanceKind::Unknown) {
            BalanceKind::Minutes => {
                if voice.is_none() {
                    voice = bal.value.as_ref().and_then(value_to_seconds);
                }
                if plan_name.is_none() {
                    plan_name = bal.name.clone();
                }
            }
            BalanceKind::SmsMms if sms.is_none() => {
                sms = bal
                    .value
                    .as_ref()
                    .and_then(|v| v.current)
                    .filter(|c| c.is_finite() && *c >= 0.0)
                    .map(|c| c as u32);
            }
            BalanceKind::InternetPl if data.is_none() => {
                data = bal.value.as_ref().and_then(value_to_bytes);
            }
            // EU / WORLD allowances are surfaced via the package list only —
            // the top-level `data` field is the Polish allowance per spec.
            BalanceKind::InternetEu | BalanceKind::InternetWorld => {}
            _ => {}
        }
        packages.push(bal_to_package(bal));
    }

    AccountStatus {
        msisdn,
        plan_name,
        balance,
        data,
        voice,
        sms,
        // Account validity is the wallet balance's expiry — the date the
        // number itself stops working, which is what `AccountStatus.expiry`
        // means for Orange too. Packages expire earlier and independently
        // (the fixture: wallet 2026-08-12, every package 2026-05-12), so
        // reporting a package date here understates the account.
        //
        // Only when the response carries no `main` do we fall back to the
        // longest package expiry. Best-effort: a strict comparison would need
        // an RFC 3339 parser to normalize timezone offsets (DST, +01 vs +02).
        // For our common case all balances share the same +02:00 offset and
        // lexicographic order matches chronological — when that breaks
        // (cross-DST balances) the value will be off by an hour, never
        // catastrophically wrong, so a parser isn't worth the no_std lift.
        expiry: main
            .main
            .as_ref()
            .and_then(|b| b.expires_at.clone())
            .or_else(|| {
                main.balances
                    .iter()
                    .filter_map(|b| b.expires_at.clone())
                    .max()
            }),
        packages,
    }
}

fn bal_to_package(bal: &BalanceDto) -> Package {
    Package {
        name: bal.name.clone().unwrap_or_default(),
        description: bal.description.clone(),
        expiry: bal.expires_at.clone(),
    }
}

/// Money expressed as "PLN with two decimals" → grosze.
fn money_grosze(bal: &BalanceDto) -> Option<PlnGrosze> {
    let v = bal.value.as_ref()?;
    // Only PLN converts to grosze — a PT (TV points) or data-unit balance
    // must not be misreported as money. Refuse unknown units like the
    // data/voice decoders do.
    match v.unit? {
        BalanceUnit::Pln => {}
        _ => return None,
    }
    let current = v.current?;
    if !current.is_finite() {
        return None;
    }
    // Round-half-away-from-zero so 1.235 PLN doesn't drop to 123 grosze.
    // `f64::round` requires libm in no_std; do it by hand instead.
    let scaled = current * 100.0;
    let bias = if scaled >= 0.0 { 0.5 } else { -0.5 };
    Some(PlnGrosze((scaled + bias) as i64))
}

fn value_to_bytes(v: &BalanceValue) -> Option<Bytes> {
    let current = v.current?;
    if !current.is_finite() || current < 0.0 {
        return None;
    }
    // Unknown unit returns None rather than guessing — silently treating
    // an unknown unit as raw bytes can make a kilobyte allowance look like
    // a byte allowance and vice versa.
    let bytes = match v.unit? {
        BalanceUnit::Gb => (current * 1024.0 * 1024.0 * 1024.0) as u64,
        BalanceUnit::Mb => (current * 1024.0 * 1024.0) as u64,
        BalanceUnit::Kb => (current * 1024.0) as u64,
        // PCS for INTERNET_* is uncommon but the enum allows it; treat as
        // raw bytes so the value isn't silently lost.
        BalanceUnit::Pcs => current as u64,
        BalanceUnit::Min
        | BalanceUnit::Sec
        | BalanceUnit::Pln
        | BalanceUnit::Pt
        | BalanceUnit::Unknown => return None,
    };
    Some(Bytes(bytes))
}

fn value_to_seconds(v: &BalanceValue) -> Option<Seconds> {
    let current = v.current?;
    if !current.is_finite() || current < 0.0 {
        return None;
    }
    let secs = match v.unit? {
        BalanceUnit::Min => (current * 60.0) as u64,
        BalanceUnit::Sec => current as u64,
        BalanceUnit::Gb
        | BalanceUnit::Mb
        | BalanceUnit::Kb
        | BalanceUnit::Pcs
        | BalanceUnit::Pln
        | BalanceUnit::Pt
        | BalanceUnit::Unknown => return None,
    };
    Some(Seconds(secs))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minutes_convert_to_seconds() {
        let v = BalanceValue {
            kind: Some("Limited".into()),
            current: Some(120.0),
            max: Some(300.0),
            unit: Some(BalanceUnit::Min),
        };
        assert_eq!(value_to_seconds(&v), Some(Seconds(7200)));
    }

    #[test]
    fn pln_to_grosze_rounds() {
        let bal = BalanceDto {
            value: Some(BalanceValue {
                current: Some(12.345),
                unit: Some(BalanceUnit::Pln),
                ..Default::default()
            }),
            ..Default::default()
        };
        // 12.345 * 100 = 1234.5 → 1235 grosze (round half away from zero).
        assert_eq!(money_grosze(&bal), Some(PlnGrosze(1235)));
    }

    #[test]
    fn non_pln_unit_is_not_money() {
        // A PT (TV points) balance of 12 must not be reported as 12 PLN /
        // 1200 grosze; a missing unit is equally refused.
        for unit in [Some(BalanceUnit::Pt), Some(BalanceUnit::Unknown), None] {
            let bal = BalanceDto {
                value: Some(BalanceValue {
                    current: Some(12.0),
                    unit,
                    ..Default::default()
                }),
                ..Default::default()
            };
            assert_eq!(money_grosze(&bal), None, "unit {unit:?}");
        }
    }

    #[test]
    fn gb_converts_to_bytes() {
        let v = BalanceValue {
            current: Some(1.0),
            unit: Some(BalanceUnit::Gb),
            ..Default::default()
        };
        assert_eq!(value_to_bytes(&v), Some(Bytes(1024 * 1024 * 1024)));
    }

    #[test]
    fn unknown_unit_returns_none() {
        // Regression: a stringly-typed `unit` defaulted unknown values to
        // "minutes" or "raw bytes" without warning. The enum-shaped path
        // routes Unknown to None so a wire-side surprise is visible.
        let v = BalanceValue {
            current: Some(120.0),
            unit: Some(BalanceUnit::Unknown),
            ..Default::default()
        };
        assert_eq!(value_to_seconds(&v), None);
        assert_eq!(value_to_bytes(&v), None);
    }
}
