//! TS 23.040 §9.2.2.3 SMS-STATUS-REPORT decode.
//!
//! Used to correlate `+CDS:` URCs with outbound submits via TP-MR.

use super::address::Address;
use super::PduErr;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SmsStatus {
    pub mr: u8,
    pub recipient: Address,
    pub st: u8,
}

impl SmsStatus {
    pub fn decode_with_smsc(buf: &[u8]) -> Result<SmsStatus, PduErr> {
        if buf.is_empty() {
            return Err(PduErr::Truncated);
        }
        let smsc_len = buf[0] as usize;
        let after = 1 + smsc_len;
        if buf.len() < after + 2 {
            return Err(PduErr::Truncated);
        }
        let _first = buf[after];
        let mr = buf[after + 1];
        let (recipient, n) = Address::decode(&buf[after + 2..])?;
        // After recipient: SCTS (7) + DT (7) + ST (1)
        let needed = after + 2 + n + 7 + 7 + 1;
        if buf.len() < needed {
            return Err(PduErr::Truncated);
        }
        let st = buf[needed - 1];
        Ok(SmsStatus { mr, recipient, st })
    }
}

#[cfg(test)]
mod tests {
    use super::super::address::{Address, Ton};
    use super::*;
    use alloc::string::String;
    use alloc::vec::Vec;

    #[test]
    fn decode_simple_status() {
        let mut buf: Vec<u8> = Vec::new();
        buf.push(0x00); // no SMSC
        buf.push(0x06); // first octet (MTI=10 status report etc.)
        buf.push(0x37); // TP-MR
        let r = Address {
            ton: Ton::International,
            npi: 1,
            digits: String::from("48555000111"),
        };
        r.encode(&mut buf).unwrap();
        buf.extend_from_slice(&[0; 7]); // SCTS
        buf.extend_from_slice(&[0; 7]); // Discharge Time
        buf.push(0x00); // ST = "delivered"
        let s = SmsStatus::decode_with_smsc(&buf).unwrap();
        assert_eq!(s.mr, 0x37);
        assert_eq!(s.st, 0x00);
        assert_eq!(s.recipient.to_msisdn(), "+48555000111");
    }
}
