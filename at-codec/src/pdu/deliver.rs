//! TS 23.040 §9.2.2.1 SMS-DELIVER PDU decode.
//!
//! Wire layout (after the leading SMSC address):
//!  - first octet: TP-MTI (bits 0..1 = 00 deliver), TP-MMS, TP-RP, TP-UDHI, ...
//!  - originator address (variable)
//!  - TP-PID (1 octet)
//!  - TP-DCS  (1 octet)
//!  - TP-SCTS (7 octets)
//!  - TP-UDL  (1 octet)
//!  - TP-UD   (TP-UDL bytes, optionally prefixed with UDH)

use alloc::string::String;

use super::address::Address;
use super::dcs::{Alphabet, Dcs};
use super::udh::{ConcatRef, Udh};
use super::{gsm7, ucs2, PduErr};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SmsDeliver {
    pub smsc: Option<Address>,
    pub originator: Address,
    pub pid: u8,
    pub dcs: Dcs,
    /// Service Center Time Stamp (raw 7 octets, semi-octet swapped).
    pub scts: [u8; 7],
    pub body: String,
    pub concat: Option<ConcatRef>,
}

impl SmsDeliver {
    pub fn decode_with_smsc(buf: &[u8]) -> Result<SmsDeliver, PduErr> {
        // Leading SMSC: <len-of-following-bytes> <toa> <semi-octets>.
        if buf.is_empty() {
            return Err(PduErr::Truncated);
        }
        let smsc_len = buf[0] as usize;
        let after_smsc = 1 + smsc_len;
        if buf.len() < after_smsc {
            return Err(PduErr::Truncated);
        }
        let smsc = if smsc_len == 0 {
            None
        } else {
            // SMSC body is `<toa><semi-octets...>` of total length `smsc_len`.
            let toa = buf[1];
            let digit_octets = smsc_len - 1;
            // Reconstruct an Address-form `<digit_len><toa><...>`.
            let mut tmp = alloc::vec::Vec::with_capacity(2 + digit_octets);
            tmp.push((digit_octets * 2) as u8); // upper bound — semi-octets give two digits per byte
            tmp.push(toa);
            tmp.extend_from_slice(&buf[2..1 + smsc_len]);
            // Trim trailing 0xF nibble:
            let mut digit_count = digit_octets * 2;
            if let Some(last) = buf[1 + smsc_len - 1..1 + smsc_len].first() {
                if last >> 4 == 0x0F {
                    digit_count -= 1;
                }
            }
            tmp[0] = digit_count as u8;
            let (a, _) = Address::decode(&tmp)?;
            Some(a)
        };
        Self::decode_tpdu(&buf[after_smsc..], smsc)
    }

    /// Decode a SMS-DELIVER TPDU (no SMSC prefix). Used for `+CMT:` URC
    /// payloads on firmware that strips the SMSC.
    pub fn decode_tpdu(buf: &[u8], smsc: Option<Address>) -> Result<SmsDeliver, PduErr> {
        if buf.is_empty() {
            return Err(PduErr::Truncated);
        }
        let first = buf[0];
        let udhi = (first & 0b0100_0000) != 0;
        let mut i = 1;
        let (origin, n) = Address::decode(&buf[i..])?;
        i += n;
        if buf.len() < i + 3 + 7 + 1 {
            return Err(PduErr::Truncated);
        }
        let pid = buf[i];
        let dcs = Dcs::decode(buf[i + 1])?;
        let mut scts = [0u8; 7];
        scts.copy_from_slice(&buf[i + 2..i + 9]);
        let udl = buf[i + 9];
        i += 10;
        if buf.len() < i {
            return Err(PduErr::Truncated);
        }
        let ud = &buf[i..];

        let (concat, body) = decode_user_data(ud, udl, udhi, dcs.alphabet)?;
        Ok(SmsDeliver {
            smsc,
            originator: origin,
            pid,
            dcs,
            scts,
            body,
            concat,
        })
    }
}

pub(crate) fn decode_user_data(
    ud: &[u8],
    udl: u8,
    udhi: bool,
    alphabet: Alphabet,
) -> Result<(Option<ConcatRef>, String), PduErr> {
    let (concat, header_bytes, body_bit_offset) = if udhi {
        let (u, n) = Udh::decode(ud)?;
        let off = match alphabet {
            Alphabet::Gsm7 => u.body_bit_offset(),
            _ => 0,
        };
        (u.concat, n, off)
    } else {
        (None, 0, 0)
    };

    let body = match alphabet {
        Alphabet::Gsm7 => {
            // UDL is in septets (including UDH septet positions). Compute
            // payload septet count after subtracting the UDH consumption.
            let bits = if udhi {
                let udh_bits = header_bytes * 8;
                let udh_septets = udh_bits.div_ceil(7);
                (udl as usize).saturating_sub(udh_septets)
            } else {
                udl as usize
            };
            // `body_bit_offset` is the 0..6 fill bit count `gsm7::unpack`
            // expects after we've skipped the UDH octets.
            let off_in_packed = if udhi { header_bytes } else { 0 };
            let packed = &ud[off_in_packed..];
            gsm7::unpack(packed, bits, body_bit_offset)?
        }
        Alphabet::Ucs2 => {
            // UDL is in octets (including UDH).
            let total = udl as usize;
            let body_len = total.saturating_sub(header_bytes);
            let start = header_bytes;
            let end = start + body_len;
            if ud.len() < end {
                return Err(PduErr::Truncated);
            }
            ucs2::decode(&ud[start..end])?
        }
        Alphabet::Data8 => {
            // 8-bit data: hex-encode for the body so it round-trips.
            let total = udl as usize;
            let body_len = total.saturating_sub(header_bytes);
            let start = header_bytes;
            let end = start + body_len;
            if ud.len() < end {
                return Err(PduErr::Truncated);
            }
            super::hex_encode(&ud[start..end])
        }
    };
    Ok((concat, body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_simple_deliver_gsm7() {
        // Hand-rolled minimal deliver: no SMSC, MTI=0, originator +48...,
        // PID=0, DCS=0, SCTS all zeros, UDL=5 septets, body "hello".
        let mut buf = alloc::vec::Vec::new();
        // SMSC = none
        buf.push(0x00);
        // First octet TP-MTI=00 deliver, no UDHI, no MMS, no SRI
        buf.push(0x04); // MMS bit set (no more messages waiting), MTI=0
                        // Originator address: 11 digits international 48555000111
        let origin = Address {
            ton: super::super::address::Ton::International,
            npi: 1,
            digits: alloc::string::String::from("48555000111"),
        };
        origin.encode(&mut buf).unwrap();
        // PID, DCS=0 (GSM7)
        buf.push(0x00);
        buf.push(0x00);
        // SCTS
        buf.extend_from_slice(&[0; 7]);
        // UDL = 5
        buf.push(5);
        // Packed "hello"
        let (packed, _) = gsm7::encode("hello", 0).unwrap();
        buf.extend_from_slice(&packed);

        let d = SmsDeliver::decode_with_smsc(&buf).unwrap();
        assert_eq!(d.body, "hello");
        assert_eq!(d.originator.to_msisdn(), "+48555000111");
        assert!(d.smsc.is_none());
        assert!(d.concat.is_none());
    }

    #[test]
    fn decode_ucs2_deliver() {
        let mut buf = alloc::vec::Vec::new();
        buf.push(0x00); // no SMSC
        buf.push(0x04); // first octet
        let origin = Address {
            ton: super::super::address::Ton::International,
            npi: 1,
            digits: alloc::string::String::from("48555000111"),
        };
        origin.encode(&mut buf).unwrap();
        buf.push(0x00); // PID
        buf.push(0x08); // DCS = UCS2
        buf.extend_from_slice(&[0; 7]); // SCTS
        let body_bytes = ucs2::encode("łódź").unwrap();
        buf.push(body_bytes.len() as u8); // UDL in octets for UCS2
        buf.extend_from_slice(&body_bytes);

        let d = SmsDeliver::decode_with_smsc(&buf).unwrap();
        assert_eq!(d.body, "łódź");
        assert_eq!(d.dcs.alphabet, Alphabet::Ucs2);
    }
}
