//! UTF-16BE text encoding for SMS DCS=8.
//!
//! TS 23.038 §6.2.3 names the alphabet "UCS-2", which strictly is
//! BMP-only. In practice every commercial SMSC and modem accepts UTF-16
//! surrogate pairs in this slot — that's how every emoji-bearing SMS
//! between modern handsets is encoded. We follow that practice: emit
//! UTF-16BE (surrogate pairs for non-BMP) on encode, accept matched
//! surrogate pairs on decode, and only reject genuinely malformed input
//! (lone surrogates, odd byte length).

use alloc::string::String;
use alloc::vec::Vec;

use super::PduErr;

/// UTF-16 code-unit count for `c`: 1 for BMP, 2 for supplementary planes.
/// Used by the segmenter to compute the SMS user-data length without a
/// throwaway encode round-trip.
pub fn utf16_units(c: char) -> usize {
    if (c as u32) > 0xFFFF {
        2
    } else {
        1
    }
}

/// Total UTF-16 code units in `s`.
pub fn utf16_len(s: &str) -> usize {
    s.chars().map(utf16_units).sum()
}

/// Encode a `&str` as UTF-16 big-endian bytes (TS 23.038 §6.2.3,
/// permissive — emits surrogate pairs for non-BMP code points).
pub fn encode(s: &str) -> Result<Vec<u8>, PduErr> {
    let mut out = Vec::with_capacity(s.len() * 2);
    let mut buf = [0u16; 2];
    for c in s.chars() {
        for unit in c.encode_utf16(&mut buf).iter() {
            out.push((unit >> 8) as u8);
            out.push((unit & 0xFF) as u8);
        }
    }
    Ok(out)
}

/// Decode UTF-16BE bytes into a String. Matched surrogate pairs become
/// the corresponding supplementary-plane scalar; lone surrogates and odd
/// byte lengths surface as `BadUcs2` so a corrupt PDU is not silently
/// re-rendered with U+FFFD.
pub fn decode(buf: &[u8]) -> Result<String, PduErr> {
    if !buf.len().is_multiple_of(2) {
        return Err(PduErr::BadUcs2);
    }
    let mut units = Vec::with_capacity(buf.len() / 2);
    let mut i = 0;
    while i < buf.len() {
        let unit = ((buf[i] as u16) << 8) | (buf[i + 1] as u16);
        units.push(unit);
        i += 2;
    }
    char::decode_utf16(units)
        .collect::<Result<String, _>>()
        .map_err(|_| PduErr::BadUcs2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn polish_round_trip() {
        let bytes = encode("łódź").unwrap();
        let s = decode(&bytes).unwrap();
        assert_eq!(s, "łódź");
    }

    #[test]
    fn supplementary_plane_round_trip() {
        // U+1F600 (😀, GRINNING FACE) requires a surrogate pair: high
        // 0xD83D, low 0xDE00. The encoder must emit four bytes for it
        // and the decoder must reassemble the scalar.
        let bytes = encode("a\u{1F600}b").unwrap();
        assert_eq!(bytes, [0x00, 0x61, 0xD8, 0x3D, 0xDE, 0x00, 0x00, 0x62]);
        assert_eq!(decode(&bytes).unwrap(), "a\u{1F600}b");
    }

    #[test]
    fn rejects_lone_surrogate_input() {
        // 0xD800 with a non-low-surrogate following — invalid UTF-16.
        assert!(matches!(
            decode(&[0xD8, 0x00, 0x00, 0x41]),
            Err(PduErr::BadUcs2)
        ));
    }

    #[test]
    fn rejects_odd_byte_length() {
        assert!(matches!(decode(&[0x00, 0x41, 0x00]), Err(PduErr::BadUcs2)));
    }

    #[test]
    fn utf16_len_counts_supplementary_as_two() {
        // 'a' (1) + croissant 🥐 U+1F950 (2) + 'b' (1) = 4 UTF-16 units.
        assert_eq!(utf16_len("a\u{1F950}b"), 4);
    }
}
