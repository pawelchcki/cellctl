//! Prepaid status endpoint mapping.

use alloc::format;
use alloc::string::ToString;
use alloc::vec::Vec;

use crate::error::{short_body, Error};
use crate::http::{HttpClient, HttpRequest, Method};
use crate::types::{AccountStatus, Bytes, Package, PlnGrosze, Seconds};

use super::auth::common_headers;
use super::dto::PrepaidAccountState;
use super::API_HOST;

pub fn account_status<C: HttpClient>(
    client: &mut C,
    msisdn: &str,
    access_token: &str,
) -> Result<AccountStatus, Error> {
    let url = format!("{API_HOST}/wia/api/v1/account/status/{msisdn}");
    let mut headers = common_headers();
    headers.push(("Authorization".into(), format!("Bearer {access_token}")));

    let resp = client.request(HttpRequest {
        method: Method::Get,
        url,
        headers,
        body: Vec::new(),
    })?;

    if resp.status == 401 || resp.status == 403 {
        return Err(Error::auth(
            resp.status,
            "/wia/account/status: token rejected",
        ));
    }
    if !(200..300).contains(&resp.status) {
        return Err(Error::operator(
            resp.status,
            format!("/wia/account/status: {}", short_body(&resp.body)),
        ));
    }

    let state: PrepaidAccountState =
        serde_json::from_slice(&resp.body).map_err(|e| Error::decode("/wia/account/status", &e))?;

    Ok(map_status(msisdn, state))
}

fn map_status(msisdn: &str, state: PrepaidAccountState) -> AccountStatus {
    let data = state
        .fractions
        .data
        .as_ref()
        .and_then(|f| f.sum.as_ref())
        .and_then(|sum| sum.as_f64())
        // Per API_NOTES: DATA is in kilobytes — multiply by 1024 to get
        // bytes. Negative or non-finite numbers (which shouldn't happen but
        // a misbehaving operator could surface) map to None — "unknown" —
        // rather than claiming 0 bytes left, matching the VOICE/SMS decode.
        .filter(|raw| raw.is_finite() && *raw >= 0.0)
        .map(|raw| Bytes((raw * 1024.0) as u64));

    let voice = state
        .fractions
        .voice
        .as_ref()
        .and_then(|f| f.sum.as_ref())
        .and_then(|sum| sum.as_f64())
        .filter(|v| v.is_finite() && *v >= 0.0)
        .map(|v| Seconds(v as u64));

    let sms = state
        .fractions
        .sms
        .as_ref()
        .and_then(|f| f.sum.as_ref())
        .and_then(|sum| sum.as_f64())
        .filter(|v| v.is_finite() && *v >= 0.0)
        .map(|v| v as u32);

    let balance = state
        .gc
        .as_ref()
        .and_then(|gc| gc.value.as_ref())
        .and_then(|v| v.amount)
        .filter(|v| v.is_finite())
        .map(|v| PlnGrosze(v as i64));

    let packages: Vec<Package> = state
        .vases
        .into_iter()
        .filter_map(|v| {
            let name = v.name?;
            Some(Package {
                name,
                description: v.description,
                expiry: v.expiry_date,
            })
        })
        .collect();

    AccountStatus {
        msisdn: Some(msisdn.to_string()),
        plan_name: state.tariff,
        balance,
        data,
        voice,
        sms,
        expiry: state.account_expiry_date,
        packages,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_kilobytes_to_bytes() {
        let json = br#"{
            "tariff": "Test",
            "fractions": { "DATA": { "sum": { "amount": 1024, "unit": "KB" } } }
        }"#;
        let state: PrepaidAccountState = serde_json::from_slice(json).unwrap();
        let s = map_status("48000000000", state);
        assert_eq!(s.data, Some(Bytes(1024 * 1024)));
    }

    #[test]
    fn negative_data_is_unknown_not_zero() {
        // A glitched negative allowance must read as "unknown", not
        // "0 bytes left" — symmetric with the VOICE/SMS decode.
        let json = br#"{
            "fractions": { "DATA": { "sum": { "amount": -5, "unit": "KB" } } }
        }"#;
        let state: PrepaidAccountState = serde_json::from_slice(json).unwrap();
        let s = map_status("48000000000", state);
        assert_eq!(s.data, None);
    }

    #[test]
    fn nested_value_amount_is_accepted() {
        let json = br#"{
            "fractions": { "VOICE": { "sum": { "value": { "amount": 600 } } } }
        }"#;
        let state: PrepaidAccountState = serde_json::from_slice(json).unwrap();
        let s = map_status("48000000000", state);
        assert_eq!(s.voice, Some(Seconds(600)));
    }
}
