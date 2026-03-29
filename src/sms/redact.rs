//! Field redaction helpers exposed to `cellctl dump redact`.
//!
//! `sms-body` and `msisdn` decode the inbound PDU just enough to find
//! the user-text region and the originator/destination address, then
//! re-emit a sanitised PDU with those bytes replaced by deterministic
//! placeholders. Used to scrub captures before committing as fixtures.

use alloc::string::String;
use alloc::vec::Vec;

use at_codec::pdu::address::Address;
use at_codec::pdu::deliver::SmsDeliver;
use at_codec::pdu::{hex_decode, hex_encode};

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SmsRedactField {
    Body,
    Msisdn,
}

/// Produce a redacted version of `pdu_hex` (uppercase hex, including the
/// leading SMSC length octet). Returns the redacted hex on success and
/// the original on irrelevance (e.g. the PDU isn't a DELIVER, such as a
/// `+CDS:` status report). Returns `None` only when the bytes are
/// genuinely malformed and the caller should flag the dump.
pub fn redact_pdu_hex(pdu_hex: &[u8], field: SmsRedactField) -> Option<String> {
    let raw = hex_decode(pdu_hex).ok()?;
    // Non-DELIVER PDUs (e.g., status reports with TP-MTI=10) carry a
    // different field layout — nothing to redact in this module's contract.
    // Pass them through unchanged so `cellctl dump redact` can still
    // process captures that interleave `+CDS:` and other URC payloads.
    if !is_deliver_tpdu(&raw) {
        return Some(String::from_utf8_lossy(pdu_hex).into_owned());
    }
    let d = SmsDeliver::decode_with_smsc(&raw).ok()?;
    let scrubbed = match field {
        SmsRedactField::Body => scrub_body(&d, &raw)?,
        SmsRedactField::Msisdn => scrub_msisdn(&d, &raw)?,
    };
    Some(hex_encode(&scrubbed))
}

/// True when `raw` is a SMS-DELIVER PDU (TP-MTI=00). Skips the leading
/// SMSC address. Anything we can't classify falls back to "not deliver"
/// so the redactor passes it through verbatim.
fn is_deliver_tpdu(raw: &[u8]) -> bool {
    if raw.is_empty() {
        return false;
    }
    let smsc_len = raw[0] as usize;
    let after_smsc = 1 + smsc_len;
    let Some(&first) = raw.get(after_smsc) else {
        return false;
    };
    (first & 0b0000_0011) == 0b00
}

fn scrub_body(d: &SmsDeliver, raw: &[u8]) -> Option<Vec<u8>> {
    // The body sits past the UDL byte. Replace payload bytes with 0xAA so
    // the surrounding header offsets stay valid. When UDHI is set, leave
    // the UDH region (UDHL + IE bytes) intact so concat metadata remains
    // visible in redacted fixtures — we only scrub user text/data.
    let body_offset = locate_body_offset(d, raw)?;
    let payload_offset = body_offset + udh_len_in_body(d, raw, body_offset);
    let mut out = raw.to_vec();
    for b in out.iter_mut().skip(payload_offset) {
        *b = 0xAA;
    }
    Some(out)
}

/// If TP-UDHI is set on the first TPDU octet, return `1 + UDHL` (the UDH
/// region length). Otherwise return 0 — the entire body is user data.
fn udh_len_in_body(_d: &SmsDeliver, raw: &[u8], body_offset: usize) -> usize {
    if raw.is_empty() {
        return 0;
    }
    let smsc_len = raw[0] as usize;
    let after_smsc = 1 + smsc_len;
    let Some(&first) = raw.get(after_smsc) else {
        return 0;
    };
    if first & 0b0100_0000 == 0 {
        return 0;
    }
    let Some(&udhl) = raw.get(body_offset) else {
        return 0;
    };
    let span = 1 + udhl as usize;
    // Defensive bound — never hand back a span that walks past the buffer.
    if body_offset + span > raw.len() {
        return raw.len() - body_offset;
    }
    span
}

fn scrub_msisdn(d: &SmsDeliver, raw: &[u8]) -> Option<Vec<u8>> {
    // Replace the originator's digit semi-octets with 0x55 (digits "55").
    let origin_start = msisdn_offset(raw)?;
    let _ = d; // suppress unused
    let mut out = raw.to_vec();
    let len = out[origin_start] as usize;
    let octets = len.div_ceil(2);
    for b in out.iter_mut().skip(origin_start + 2).take(octets) {
        *b = 0x55;
    }
    Some(out)
}

fn locate_body_offset(_d: &SmsDeliver, raw: &[u8]) -> Option<usize> {
    if raw.is_empty() {
        return None;
    }
    let smsc_len = raw[0] as usize;
    let after_smsc = 1 + smsc_len;
    // Skip first octet, originator, PID(1)+DCS(1)+SCTS(7)+UDL(1)
    let origin_off = after_smsc + 1;
    let (_addr, n) = Address::decode(&raw[origin_off..]).ok()?;
    let after_origin = origin_off + n;
    Some(after_origin + 1 + 1 + 7 + 1)
}

fn msisdn_offset(raw: &[u8]) -> Option<usize> {
    if raw.is_empty() {
        return None;
    }
    let smsc_len = raw[0] as usize;
    Some(1 + smsc_len + 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use at_codec::pdu::address::{Address, Ton};
    use at_codec::pdu::gsm7;

    fn deliver_pdu() -> Vec<u8> {
        let mut buf = Vec::new();
        buf.push(0x00);
        buf.push(0x04);
        let origin = Address {
            ton: Ton::International,
            npi: 1,
            digits: "48555000111".into(),
        };
        origin.encode(&mut buf).unwrap();
        buf.push(0x00);
        buf.push(0x00);
        buf.extend_from_slice(&[0; 7]);
        let (packed, _) = gsm7::encode("hi", 0).unwrap();
        buf.push(2);
        buf.extend_from_slice(&packed);
        buf
    }

    #[test]
    fn body_redaction_replaces_payload() {
        let pdu = deliver_pdu();
        let hex = hex_encode(&pdu);
        let redacted = redact_pdu_hex(hex.as_bytes(), SmsRedactField::Body).unwrap();
        assert_ne!(redacted, hex);
        assert!(redacted.ends_with("AA"));
    }

    #[test]
    fn msisdn_redaction_replaces_digits() {
        let pdu = deliver_pdu();
        let hex = hex_encode(&pdu);
        let redacted = redact_pdu_hex(hex.as_bytes(), SmsRedactField::Msisdn).unwrap();
        assert_ne!(redacted, hex);
    }
}
