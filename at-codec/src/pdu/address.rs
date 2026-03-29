//! TS 23.040 §9.1.2.5 phone-number addresses (semi-octet packed).
//!
//! An address is `<len> <type-of-address> <semi-octet digits...>`. `<len>`
//! is the count of *digits* (not bytes); odd-digit lengths are padded with
//! the nibble `0xF`. Type-of-address bit 7 must be set; bits 6..4 are
//! TON (Type Of Number), bits 3..0 are NPI (Numbering Plan Identifier).

use alloc::string::String;
use alloc::vec::Vec;

use super::PduErr;

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Ton {
    Unknown = 0,
    International = 1,
    National = 2,
    NetworkSpecific = 3,
    Subscriber = 4,
    Alphanumeric = 5,
    Abbreviated = 6,
    Reserved = 7,
}

impl Ton {
    pub fn from_bits(b: u8) -> Self {
        match b & 0b111 {
            0 => Ton::Unknown,
            1 => Ton::International,
            2 => Ton::National,
            3 => Ton::NetworkSpecific,
            4 => Ton::Subscriber,
            5 => Ton::Alphanumeric,
            6 => Ton::Abbreviated,
            _ => Ton::Reserved,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Address {
    pub ton: Ton,
    pub npi: u8,
    /// Decoded digits (or alphanumeric — for Alphanumeric TON the bytes are
    /// GSM-7 unpacked into ASCII at decode time).
    pub digits: String,
}

impl Address {
    /// Render to E.164 (`+xxxxxxxx`) when TON is International, otherwise
    /// the bare digit string. Alphanumeric TON returns the alpha as-is.
    pub fn to_msisdn(&self) -> String {
        match self.ton {
            Ton::International => {
                let mut s = String::with_capacity(self.digits.len() + 1);
                s.push('+');
                s.push_str(&self.digits);
                s
            }
            _ => self.digits.clone(),
        }
    }

    /// Decode an Address starting at `buf[0]`: `<len><toa><digits...>`.
    /// Returns the Address and the number of bytes consumed.
    pub fn decode(buf: &[u8]) -> Result<(Self, usize), PduErr> {
        if buf.len() < 2 {
            return Err(PduErr::Truncated);
        }
        let digit_len = buf[0] as usize;
        let toa = buf[1];
        let octet_len = digit_len.div_ceil(2);
        let total = 2 + octet_len;
        if buf.len() < total {
            return Err(PduErr::Truncated);
        }
        let ton = Ton::from_bits(toa >> 4);
        let npi = toa & 0x0F;
        let digits = if ton == Ton::Alphanumeric {
            // Alphanumeric: <digit_len> here is the *septet* count's
            // nibble representation — the bytes are GSM-7 packed.
            // Compute the septet count: (octet_len * 8) / 7. Some
            // implementations use a length in semi-octets; we accept
            // either by trying both and picking the one that yields a
            // valid GSM-7 string.
            let raw = &buf[2..2 + octet_len];
            let septet_count = (octet_len * 8) / 7;
            let alt_count = digit_len; // some senders set length = septets
            let try_n = if alt_count > 0 && alt_count <= septet_count {
                alt_count
            } else {
                septet_count
            };
            super::gsm7::unpack(raw, try_n, 0)?
        } else {
            decode_semi_octets(&buf[2..2 + octet_len], digit_len)?
        };
        Ok((Address { ton, npi, digits }, total))
    }

    /// Encode this address in TPDU form (without the SMSC outer length).
    pub fn encode(&self, out: &mut Vec<u8>) -> Result<(), PduErr> {
        let toa = 0x80 | ((self.ton as u8) << 4) | (self.npi & 0x0F);
        if self.ton == Ton::Alphanumeric {
            return Err(PduErr::OutOfRange);
        }
        let bytes = self.digits.as_bytes();
        if bytes.iter().any(|c| !c.is_ascii_digit()) {
            return Err(PduErr::BadAddress);
        }
        out.push(bytes.len() as u8);
        out.push(toa);
        encode_semi_octets(bytes, out);
        Ok(())
    }
}

fn decode_semi_octets(data: &[u8], digit_len: usize) -> Result<String, PduErr> {
    let mut out = String::with_capacity(digit_len);
    let mut digits = 0usize;
    for &b in data {
        let lo = b & 0x0F;
        let hi = b >> 4;
        if digits < digit_len {
            out.push(nibble_to_char(lo)?);
            digits += 1;
        }
        if digits < digit_len {
            out.push(nibble_to_char(hi)?);
            digits += 1;
        } else if hi != 0x0F {
            return Err(PduErr::BadAddress);
        }
    }
    if digits != digit_len {
        return Err(PduErr::BadAddress);
    }
    Ok(out)
}

fn nibble_to_char(n: u8) -> Result<char, PduErr> {
    Ok(match n {
        0..=9 => (b'0' + n) as char,
        // GSM extension chars: '*'(0xA), '#'(0xB), 'a'(0xC), 'b'(0xD), 'c'(0xE)
        0xA => '*',
        0xB => '#',
        0xC => 'a',
        0xD => 'b',
        0xE => 'c',
        _ => return Err(PduErr::BadAddress),
    })
}

fn encode_semi_octets(digits: &[u8], out: &mut Vec<u8>) {
    let mut i = 0;
    while i + 1 < digits.len() {
        let lo = digits[i] - b'0';
        let hi = digits[i + 1] - b'0';
        out.push((hi << 4) | lo);
        i += 2;
    }
    if i < digits.len() {
        let lo = digits[i] - b'0';
        out.push(0xF0 | lo);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;

    #[test]
    fn international_round_trip() {
        let a = Address {
            ton: Ton::International,
            npi: 1,
            digits: "48555000111".to_string(),
        };
        let mut buf = Vec::new();
        a.encode(&mut buf).unwrap();
        // 11-digit international, leading length, TOA, then semi-octets
        assert_eq!(buf[0], 11);
        assert_eq!(buf[1], 0x91);
        let (decoded, n) = Address::decode(&buf).unwrap();
        assert_eq!(n, buf.len());
        assert_eq!(decoded, a);
        assert_eq!(decoded.to_msisdn(), "+48555000111");
    }

    #[test]
    fn odd_length_pads_nibble_f() {
        let a = Address {
            ton: Ton::International,
            npi: 1,
            digits: "12345".to_string(),
        };
        let mut buf = Vec::new();
        a.encode(&mut buf).unwrap();
        assert_eq!(buf[0], 5);
        // last semi-octet pair: digit '5' in low nibble, 0xF padding in high
        assert_eq!(buf.last().unwrap() & 0xF0, 0xF0);
        let (got, _) = Address::decode(&buf).unwrap();
        assert_eq!(got, a);
    }

    #[test]
    fn truncated_rejected() {
        assert!(matches!(Address::decode(b"\x05"), Err(PduErr::Truncated)));
    }
}
