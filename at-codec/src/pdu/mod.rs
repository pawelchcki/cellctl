//! 3GPP TS 23.040 PDU-mode codec.
//!
//! Pure parsing and encoding — no I/O. The submodules implement the
//! self-contained primitives (semi-octet addresses, GSM-7 / UCS-2 alphabet
//! conversion, DCS / VP encoding, UDH parsing) and the SMS-DELIVER /
//! SMS-SUBMIT / SMS-STATUS-REPORT TPDUs assembled from them.

use thiserror::Error;

pub mod address;
pub mod dcs;
pub mod deliver;
pub mod gsm7;
pub mod status;
pub mod submit;
pub mod ucs2;
pub mod udh;
pub mod vp;

#[derive(Copy, Clone, Debug, Eq, PartialEq, Error)]
pub enum PduErr {
    #[error("PDU truncated")]
    Truncated,
    #[error("PDU hex contains non-hex digit or odd length")]
    BadHex,
    #[error("address field malformed")]
    BadAddress,
    #[error("data coding scheme reserved or unsupported")]
    BadDcs,
    #[error("user data header malformed")]
    BadUdh,
    #[error("GSM-7 septet sequence is invalid")]
    BadGsm7,
    #[error("UCS-2 contains a lone surrogate or odd byte length")]
    BadUcs2,
    #[error("validity period field malformed")]
    BadVp,
    #[error("output buffer too small")]
    BufferTooSmall,
    #[error("input value out of range for field")]
    OutOfRange,
}

/// Decode a hex (ASCII) byte slice into raw bytes. Accepts upper- and
/// lower-case digits; rejects odd lengths and non-hex chars.
pub fn hex_decode(input: &[u8]) -> Result<alloc::vec::Vec<u8>, PduErr> {
    if !input.len().is_multiple_of(2) {
        return Err(PduErr::BadHex);
    }
    let mut out = alloc::vec::Vec::with_capacity(input.len() / 2);
    let mut i = 0;
    while i < input.len() {
        let hi = nibble(input[i])?;
        let lo = nibble(input[i + 1])?;
        out.push((hi << 4) | lo);
        i += 2;
    }
    Ok(out)
}

/// Encode raw bytes as upper-case ASCII hex.
pub fn hex_encode(input: &[u8]) -> alloc::string::String {
    const TBL: &[u8; 16] = b"0123456789ABCDEF";
    let mut s = alloc::string::String::with_capacity(input.len() * 2);
    for &b in input {
        s.push(TBL[(b >> 4) as usize] as char);
        s.push(TBL[(b & 0x0F) as usize] as char);
    }
    s
}

fn nibble(c: u8) -> Result<u8, PduErr> {
    Ok(match c {
        b'0'..=b'9' => c - b'0',
        b'a'..=b'f' => c - b'a' + 10,
        b'A'..=b'F' => c - b'A' + 10,
        _ => return Err(PduErr::BadHex),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn hex_round_trip() {
        let raw = vec![0x07, 0x91, 0xAB, 0xCD, 0x00];
        let s = hex_encode(&raw);
        assert_eq!(s, "0791ABCD00");
        assert_eq!(hex_decode(s.as_bytes()).unwrap(), raw);
    }

    #[test]
    fn hex_decode_lower_case() {
        assert_eq!(
            hex_decode(b"deadbeef").unwrap(),
            vec![0xde, 0xad, 0xbe, 0xef]
        );
    }

    #[test]
    fn hex_decode_rejects_odd() {
        assert!(matches!(hex_decode(b"abc"), Err(PduErr::BadHex)));
        assert!(matches!(hex_decode(b"zz"), Err(PduErr::BadHex)));
    }
}
