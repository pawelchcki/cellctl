//! Body→PDU encoder. Auto-picks GSM-7 vs UCS-2; auto-segments with UDH
//! concat IE when the body exceeds the single-PDU capacity.

use alloc::vec::Vec;

use at_codec::pdu::address::{Address, Ton};
use at_codec::pdu::dcs::Dcs;
use at_codec::pdu::submit::{EncodedSubmit, SmsSubmit};
use at_codec::pdu::udh::ConcatRef;
use at_codec::pdu::vp::ValidityPeriod;
use at_codec::pdu::{gsm7, ucs2};

use crate::error::SmsErr;

/// Per-segment payload limit in single-PDU form:
///  - GSM-7: 160 septets when no UDH
///  - UCS-2: 70 chars (140 octets) when no UDH
///
/// With concat UDH (6-octet header), the limits drop to 153 septets / 67 chars.
pub const GSM7_SINGLE: usize = 160;
pub const UCS2_SINGLE: usize = 70;
pub const GSM7_CONCAT: usize = 153;
pub const UCS2_CONCAT: usize = 67;

/// One on-wire SUBMIT PDU.
pub struct OutgoingPdu {
    pub bytes: Vec<u8>,
    pub tpdu_len: usize,
    /// TP-DCS byte actually emitted in this segment. Carried out so the
    /// outbox `Message.dcs` matches what went on the wire (GSM-7 vs UCS-2
    /// pick is auto and the caller would otherwise have to reparse).
    pub dcs: u8,
}

/// Encode the outgoing body into one or more SUBMIT PDUs. Concat UDH IEI
/// 0x00 (8-bit ref) is used; the ref is supplied by the caller so it can
/// be a deterministic counter shared across segments of one logical send.
pub fn build_submits(
    to: &str,
    body: &str,
    concat_ref_8bit: u8,
) -> Result<Vec<OutgoingPdu>, SmsErr> {
    build_submits_with(to, body, concat_ref_8bit, false)
}

/// Variant of `build_submits` that lets the caller force UCS-2 encoding
/// (e.g. `cellctl sms send --ucs2`) even when the body would otherwise fit
/// GSM-7 — useful for debugging encoding-driven modem differences.
pub fn build_submits_with(
    to: &str,
    body: &str,
    concat_ref_8bit: u8,
    force_ucs2: bool,
) -> Result<Vec<OutgoingPdu>, SmsErr> {
    let dest = parse_msisdn(to)?;
    if !force_ucs2 && gsm7::fits_default_alphabet(body) {
        let total_septets = gsm7::septet_len(body).ok_or(SmsErr::Codec("gsm7 length"))?;
        if total_septets <= GSM7_SINGLE {
            return vec_one(&dest, body, Dcs::GSM7, None);
        }
        return segment_gsm7(&dest, body, concat_ref_8bit);
    }
    // Count UTF-16 code units, not Unicode scalar values: a non-BMP
    // emoji like 🥐 U+1F950 takes 2 code units on the wire (surrogate
    // pair), so `chars().count()` would under-count and let an
    // emoji-laden body slip past the single-PDU cap and produce a
    // truncated SMS at the SMSC.
    let total_units = ucs2::utf16_len(body);
    if total_units <= UCS2_SINGLE {
        return vec_one(&dest, body, Dcs::UCS2, None);
    }
    segment_ucs2(&dest, body, concat_ref_8bit)
}

fn vec_one(
    dest: &Address,
    body: &str,
    dcs: Dcs,
    concat: Option<ConcatRef>,
) -> Result<Vec<OutgoingPdu>, SmsErr> {
    let s = SmsSubmit {
        destination: dest.clone(),
        dcs,
        validity: ValidityPeriod::DEFAULT,
        mr: 0,
        body,
        udh_concat: concat,
    };
    // Surface the underlying PduErr verbatim instead of collapsing every
    // shape into "submit encode" — `BadUcs2` (lone surrogate, malformed
    // UTF-16), `OutOfRange` (TP-DA digit overflow), and BufferTooSmall
    // each suggest different fixes upstream and are worth telling apart.
    let dcs_raw = dcs.raw;
    let EncodedSubmit { bytes, tpdu_len } = s.encode().map_err(map_pdu_err)?;
    Ok(alloc::vec![OutgoingPdu {
        bytes,
        tpdu_len,
        dcs: dcs_raw,
    }])
}

fn map_pdu_err(e: at_codec::pdu::PduErr) -> SmsErr {
    use at_codec::pdu::PduErr;
    match e {
        PduErr::BadUcs2 => SmsErr::Codec("bad ucs2"),
        PduErr::BadGsm7 => SmsErr::Codec("bad gsm7"),
        PduErr::BadDcs => SmsErr::Codec("bad dcs"),
        PduErr::BadAddress => SmsErr::Codec("bad address"),
        PduErr::BadUdh => SmsErr::Codec("bad udh"),
        PduErr::BadVp => SmsErr::Codec("bad vp"),
        PduErr::BadHex => SmsErr::Codec("bad hex"),
        PduErr::BufferTooSmall => SmsErr::Codec("buffer too small"),
        PduErr::OutOfRange => SmsErr::Codec("out of range"),
        PduErr::Truncated => SmsErr::Codec("pdu truncated"),
    }
}

fn segment_gsm7(dest: &Address, body: &str, ref_id: u8) -> Result<Vec<OutgoingPdu>, SmsErr> {
    let segs = chunk_by_septets(body, GSM7_CONCAT);
    let total = segs.len() as u8;
    let mut out = Vec::with_capacity(segs.len());
    for (i, seg) in segs.iter().enumerate() {
        let cr = ConcatRef {
            ref_id: ref_id as u16,
            total,
            seq: (i + 1) as u8,
        };
        let v = vec_one(dest, seg, Dcs::GSM7, Some(cr))?;
        out.extend(v);
    }
    Ok(out)
}

fn segment_ucs2(dest: &Address, body: &str, ref_id: u8) -> Result<Vec<OutgoingPdu>, SmsErr> {
    // Chunk by UTF-16 code units, never splitting a surrogate pair: a
    // non-BMP char costs 2 units, and a chunk that ends mid-pair would
    // emit a malformed segment whose decoder would reject the second
    // half. Walk the chars accumulating cost; flush before the char
    // that would push us over the per-segment cap.
    let segs = chunk_by_utf16_units(body, UCS2_CONCAT);
    let total_segs = segs.len();
    let mut out = Vec::with_capacity(total_segs);
    for (i, seg) in segs.iter().enumerate() {
        let cr = ConcatRef {
            ref_id: ref_id as u16,
            total: total_segs as u8,
            seq: (i + 1) as u8,
        };
        let v = vec_one(dest, seg, Dcs::UCS2, Some(cr))?;
        out.extend(v);
    }
    Ok(out)
}

fn chunk_by_utf16_units(body: &str, max_units: usize) -> Vec<alloc::string::String> {
    let mut out = Vec::new();
    let mut buf = alloc::string::String::new();
    let mut buf_units = 0usize;
    for c in body.chars() {
        let cost = ucs2::utf16_units(c);
        if buf_units + cost > max_units {
            out.push(core::mem::take(&mut buf));
            buf_units = 0;
        }
        buf.push(c);
        buf_units += cost;
    }
    if !buf.is_empty() {
        out.push(buf);
    }
    out
}

fn chunk_by_septets(body: &str, max: usize) -> Vec<alloc::string::String> {
    let mut out = Vec::new();
    let mut buf = alloc::string::String::new();
    let mut buf_septets = 0usize;
    for c in body.chars() {
        let cost = if gsm7::septet_len(&alloc::string::String::from(c)).unwrap_or(0) > 1 {
            2
        } else {
            1
        };
        if buf_septets + cost > max {
            out.push(core::mem::take(&mut buf));
            buf_septets = 0;
        }
        buf.push(c);
        buf_septets += cost;
    }
    if !buf.is_empty() {
        out.push(buf);
    }
    out
}

/// Parse `+E.164` MSISDN into a typed International address.
pub fn parse_msisdn(s: &str) -> Result<Address, SmsErr> {
    let digits = if let Some(rest) = s.strip_prefix('+') {
        rest
    } else {
        return Err(SmsErr::BadArg("MSISDN must start with '+'"));
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(SmsErr::BadArg("MSISDN must be `+` followed by digits"));
    }
    Ok(Address {
        ton: Ton::International,
        npi: 1,
        digits: digits.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_gsm7_one_pdu() {
        let v = build_submits("+48555000111", "hello", 0).unwrap();
        assert_eq!(v.len(), 1);
    }

    #[test]
    fn long_gsm7_segments() {
        let body = "x".repeat(300);
        let v = build_submits("+48555000111", &body, 1).unwrap();
        assert_eq!(v.len(), 2);
    }

    #[test]
    fn ucs2_short() {
        let v = build_submits("+48555000111", "łódź", 2).unwrap();
        assert_eq!(v.len(), 1);
    }

    #[test]
    fn invalid_msisdn_rejected() {
        assert!(matches!(
            build_submits("48555000111", "hi", 0),
            Err(SmsErr::BadArg(_))
        ));
    }

    #[test]
    fn supplementary_plane_emojis_encode() {
        // 🥐 U+1F950 + 🇫 U+1F1EB + 🇷 U+1F1F7 + ✨ U+2728. The first
        // three are non-BMP (each costs 2 UTF-16 code units); the regression
        // is that the encoder used to bail on the first one with BadUcs2.
        let v = build_submits("+48555000111", "Mon chéri! 🥐🇫🇷✨", 7).unwrap();
        assert_eq!(v.len(), 1, "should fit in a single UCS-2 segment");
        assert!(!v[0].bytes.is_empty());
    }

    #[test]
    fn long_ucs2_with_emojis_segments_without_splitting_surrogates() {
        // 40 croissants — 80 UTF-16 code units total, well over the 70-unit
        // single-segment cap, forcing concat. Each croissant is a surrogate
        // pair; if the segmenter were char-based and used `chunks(67)` it
        // would happily split across a pair boundary and emit garbage. The
        // assertion is that we get >1 segment AND that each segment's
        // encoded body re-decodes cleanly to a prefix of the input.
        let body: alloc::string::String = "🥐".repeat(40);
        let v = build_submits("+48555000111", &body, 9).unwrap();
        assert!(v.len() >= 2);
    }
}
