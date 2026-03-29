//! 3GPP TS 23.003 §2.2 Public Land Mobile Network identifier.
//!
//! On the wire a PLMN is 5 or 6 ASCII digits — three for the MCC followed
//! by two or three for the MNC. Storing it as a single `u32` would lose
//! leading zeros (the 3GPP test network is `MCC=001 / MNC=01`, encoded as
//! the literal string `"00101"` — `parse::<u32>()` returns `101`, and the
//! same `101` would also represent `MCC=001 / MNC=001` if MNC were
//! three-digit there). Carrying MCC and MNC separately, plus the explicit
//! "MNC was three-digit on the wire" bit, keeps Display ⇄ parse round-trip
//! lossless.

use core::fmt;

use crate::command::DecodeErr;

#[derive(Copy, Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct Plmn {
    pub mcc: u16,
    pub mnc: u16,
    /// True when the MNC was 3 digits on the wire (e.g. North-American
    /// operators). Same numeric `mnc` value can appear in either form, so
    /// the bit is the only thing that lets Display reproduce the original.
    pub mnc_three_digit: bool,
}

impl Plmn {
    /// Parse the inner digits of a numeric PLMN field (i.e. without the
    /// surrounding quotes — call after `parse_quoted`). Accepts 5 or 6
    /// ASCII digits and rejects anything else as `Malformed`.
    pub fn from_numeric(bytes: &[u8]) -> Result<Self, DecodeErr> {
        if !(bytes.len() == 5 || bytes.len() == 6) {
            return Err(DecodeErr::Malformed);
        }
        if !bytes.iter().all(|b| b.is_ascii_digit()) {
            return Err(DecodeErr::Malformed);
        }
        let mcc = decimal3(&bytes[..3])?;
        let mnc = decimal_n(&bytes[3..])?;
        Ok(Self {
            mcc,
            mnc,
            mnc_three_digit: bytes.len() == 6,
        })
    }
}

fn decimal3(bytes: &[u8]) -> Result<u16, DecodeErr> {
    decimal_n(bytes)
}

fn decimal_n(bytes: &[u8]) -> Result<u16, DecodeErr> {
    let mut n: u16 = 0;
    for &b in bytes {
        n = n
            .checked_mul(10)
            .and_then(|n| n.checked_add((b - b'0') as u16))
            .ok_or(DecodeErr::BadNumber)?;
    }
    Ok(n)
}

impl fmt::Display for Plmn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.mnc_three_digit {
            write!(f, "{:03}{:03}", self.mcc, self.mnc)
        } else {
            write!(f, "{:03}{:02}", self.mcc, self.mnc)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;

    #[test]
    fn parses_two_digit_mnc() {
        let p = Plmn::from_numeric(b"26002").unwrap();
        assert_eq!(p.mcc, 260);
        assert_eq!(p.mnc, 2);
        assert!(!p.mnc_three_digit);
        assert_eq!(p.to_string(), "26002");
    }

    #[test]
    fn parses_three_digit_mnc() {
        let p = Plmn::from_numeric(b"310410").unwrap();
        assert_eq!(p.mcc, 310);
        assert_eq!(p.mnc, 410);
        assert!(p.mnc_three_digit);
        assert_eq!(p.to_string(), "310410");
    }

    #[test]
    fn preserves_leading_zeros_on_test_plmn() {
        // MCC 001 / MNC 01 — the 3GPP test PLMN. Storing as a flat u32
        // would round-trip as `101`; the newtype keeps the original digits.
        let p = Plmn::from_numeric(b"00101").unwrap();
        assert_eq!(p.mcc, 1);
        assert_eq!(p.mnc, 1);
        assert!(!p.mnc_three_digit);
        assert_eq!(p.to_string(), "00101");
    }

    #[test]
    fn rejects_non_digits() {
        assert!(matches!(
            Plmn::from_numeric(b"2600A"),
            Err(DecodeErr::Malformed)
        ));
    }

    #[test]
    fn rejects_wrong_length() {
        assert!(matches!(
            Plmn::from_numeric(b"260"),
            Err(DecodeErr::Malformed)
        ));
        assert!(matches!(
            Plmn::from_numeric(b"2600234"),
            Err(DecodeErr::Malformed)
        ));
    }
}
