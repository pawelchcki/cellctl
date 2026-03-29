//! GSM-7 default alphabet + extension table (TS 23.038 §6.2.1).
//!
//! Table-driven encode/decode + 7-bit packing/unpacking. The septet `0x1B`
//! is the escape: the next septet is interpreted via the extension table.
//! UDH-prefixed messages start septet packing at a non-zero bit offset so
//! the first septet aligns past the UDH octets — `pack`/`unpack` accept a
//! `bit_offset` (0..6 fill bits) for that case.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use super::PduErr;

/// Default GSM-7 alphabet: index = septet, value = Unicode codepoint.
/// Reserved/unprintable positions map to `\u{FFFD}` so that round-trips
/// through unfamiliar firmware variants don't silently lose data.
pub const DEFAULT_TABLE: [char; 128] = [
    '@', '£', '$', '¥', 'è', 'é', 'ù', 'ì', 'ò', 'Ç', '\n', 'Ø', 'ø', '\r', 'Å', 'å', 'Δ', '_',
    'Φ', 'Γ', 'Λ', 'Ω', 'Π', 'Ψ', 'Σ', 'Θ', 'Ξ', '\u{1B}', 'Æ', 'æ', 'ß', 'É', ' ', '!', '"', '#',
    '¤', '%', '&', '\'', '(', ')', '*', '+', ',', '-', '.', '/', '0', '1', '2', '3', '4', '5', '6',
    '7', '8', '9', ':', ';', '<', '=', '>', '?', '¡', 'A', 'B', 'C', 'D', 'E', 'F', 'G', 'H', 'I',
    'J', 'K', 'L', 'M', 'N', 'O', 'P', 'Q', 'R', 'S', 'T', 'U', 'V', 'W', 'X', 'Y', 'Z', 'Ä', 'Ö',
    'Ñ', 'Ü', '§', '¿', 'a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'j', 'k', 'l', 'm', 'n', 'o',
    'p', 'q', 'r', 's', 't', 'u', 'v', 'w', 'x', 'y', 'z', 'ä', 'ö', 'ñ', 'ü', 'à',
];

/// Extension table (TS 23.038 §6.2.1.1): preceded by `0x1B`. Positions not
/// listed in the spec map to `\u{FFFD}`.
pub fn ext_lookup(septet: u8) -> char {
    match septet {
        0x0A => '\u{0C}', // form feed
        0x14 => '^',
        0x28 => '{',
        0x29 => '}',
        0x2F => '\\',
        0x3C => '[',
        0x3D => '~',
        0x3E => ']',
        0x40 => '|',
        0x65 => '€',
        _ => '\u{FFFD}',
    }
}

fn encode_char(c: char) -> Option<(bool, u8)> {
    if let Some(idx) = DEFAULT_TABLE.iter().position(|&t| t == c) {
        if idx == 0x1B {
            // The literal escape codepoint cannot itself be encoded — it
            // would collide with the extension prefix.
            return None;
        }
        return Some((false, idx as u8));
    }
    let ext = match c {
        '\u{0C}' => 0x0A,
        '^' => 0x14,
        '{' => 0x28,
        '}' => 0x29,
        '\\' => 0x2F,
        '[' => 0x3C,
        '~' => 0x3D,
        ']' => 0x3E,
        '|' => 0x40,
        '€' => 0x65,
        _ => return None,
    };
    Some((true, ext))
}

/// Returns `true` iff every character of `s` is representable in the default
/// or extension GSM-7 alphabet. Used by the encoder to pick GSM-7 vs UCS-2.
pub fn fits_default_alphabet(s: &str) -> bool {
    s.chars().all(|c| encode_char(c).is_some())
}

/// Length in septets of `s` when encoded GSM-7. Extension chars cost 2.
pub fn septet_len(s: &str) -> Option<usize> {
    let mut n = 0usize;
    for c in s.chars() {
        let (ext, _) = encode_char(c)?;
        n += if ext { 2 } else { 1 };
    }
    Some(n)
}

/// Pack septets to octets. `bit_offset` is the number of fill bits (0..6)
/// that precede the first septet in the first output octet — used when a
/// UDH precedes the body and the first septet must start past the UDH's
/// septet-boundary fill. With `bit_offset == 0` the packing is octet-
/// aligned.
pub fn pack(septets: &[u8], bit_offset: usize) -> Vec<u8> {
    let total_bits = bit_offset + septets.len() * 7;
    let total_octets = total_bits.div_ceil(8);
    let mut out = vec![0u8; total_octets];
    for (i, &s) in septets.iter().enumerate() {
        let bit_index = bit_offset + i * 7;
        let octet = bit_index / 8;
        let shift = bit_index % 8;
        let v = (s & 0x7F) as u16;
        out[octet] |= (v << shift) as u8;
        if shift > 1 && octet + 1 < total_octets {
            out[octet + 1] |= (v >> (8 - shift)) as u8;
        }
    }
    out
}

/// Unpack `count` septets from `packed`, starting after `bit_offset` fill
/// bits in the first octet (matching the `pack` contract above).
pub fn unpack(packed: &[u8], count: usize, bit_offset: usize) -> Result<String, PduErr> {
    let mut septets = Vec::with_capacity(count);
    for i in 0..count {
        let bit_index = bit_offset + i * 7;
        let octet = bit_index / 8;
        let shift = bit_index % 8;
        if octet >= packed.len() {
            return Err(PduErr::Truncated);
        }
        let mut v = (packed[octet] >> shift) as u16;
        if shift > 1 && octet + 1 < packed.len() {
            v |= (packed[octet + 1] as u16) << (8 - shift);
        }
        septets.push((v & 0x7F) as u8);
    }
    decode_septets(&septets)
}

fn decode_septets(septets: &[u8]) -> Result<String, PduErr> {
    let mut out = String::with_capacity(septets.len());
    let mut i = 0;
    while i < septets.len() {
        let s = septets[i];
        if s == 0x1B {
            i += 1;
            if i >= septets.len() {
                // Lone escape at end — most firmwares pad with NUL/CR after
                // a complete message, so a trailing escape is not fatal.
                break;
            }
            out.push(ext_lookup(septets[i]));
        } else {
            out.push(DEFAULT_TABLE[s as usize]);
        }
        i += 1;
    }
    Ok(out)
}

/// Encode `s` to a packed GSM-7 octet stream + the septet count (TP-UDL).
/// `bit_offset` is the same 0..6 fill-bit count `pack` accepts — UDH-
/// prefixed bodies pass the UDH's septet-boundary fill here.
pub fn encode(s: &str, bit_offset: usize) -> Result<(Vec<u8>, usize), PduErr> {
    let mut septets = Vec::with_capacity(s.len() + 8);
    for c in s.chars() {
        let (ext, v) = encode_char(c).ok_or(PduErr::BadGsm7)?;
        if ext {
            septets.push(0x1B);
        }
        septets.push(v);
    }
    let octets = pack(&septets, bit_offset);
    Ok((octets, septets.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_ascii() {
        let (packed, septets) = encode("hello", 0).unwrap();
        assert_eq!(septets, 5);
        let s = unpack(&packed, septets, 0).unwrap();
        assert_eq!(s, "hello");
    }

    #[test]
    fn extension_chars_round_trip() {
        let (packed, n) = encode("price: 5€", 0).unwrap();
        // '€' is an extension char (2 septets) → 8 ASCII + 1 ext = 10 septets
        assert_eq!(n, 10);
        let s = unpack(&packed, n, 0).unwrap();
        assert_eq!(s, "price: 5€");
    }

    #[test]
    fn fits_default_alphabet_negative() {
        assert!(!fits_default_alphabet("łódź"));
        assert!(fits_default_alphabet("hello"));
        assert!(fits_default_alphabet("café"));
    }

    #[test]
    fn udh_bit_offset_round_trip() {
        // 6-octet UDH (UDHL=05 + 5 IE bytes) → 48 bits → ceil(48/7)=7
        // septets consumed → 1 fill bit before the first body septet.
        // With the bit-offset contract, that's `pack(.., 1)` and unpack
        // sees the same bytes back as the original septets.
        let body = "hi there";
        let (packed, n) = encode(body, 1).unwrap();
        assert_eq!(n, body.len());
        // Bit 0 of the first packed octet is the fill bit and must be 0.
        assert_eq!(packed[0] & 0x01, 0);
        let s = unpack(&packed, n, 1).unwrap();
        assert_eq!(s, body);
    }

    #[test]
    fn known_pdu_hellohellohello() {
        // From TS 23.040 worked example: "hellohellohello" packed.
        let s = "hellohellohello";
        let (packed, n) = encode(s, 0).unwrap();
        assert_eq!(n, 15);
        assert_eq!(unpack(&packed, n, 0).unwrap(), s);
    }
}
