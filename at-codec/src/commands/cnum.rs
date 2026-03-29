//! AT+CNUM — subscriber's own number (MSISDN).
//!
//! Per 3GPP TS 27.007 §7.1, the modem replies with zero or more
//! `+CNUM: <alpha>,<number>,<type>` lines followed by `OK`. Many SIMs
//! ship without MSISDN provisioning at all and return either an empty
//! `+CNUM:` line or no `+CNUM` at all (just `OK`). Both decode as
//! `None` so the caller's path is uniform — we never propagate
//! `ERROR`-style failures here either, since MSISDN is best-effort
//! display metadata and not a precondition for any AT round-trip.
//!
//! Some carriers / SIMs report `<number>` without a leading `+` even
//! though `<type>=145` (international); we leave that to the caller —
//! this codec returns whatever was in the response field.
//!
//! v1 grammar covered:
//! ```text
//! +CNUM: "","+48600123456",145
//! +CNUM:
//! OK
//! ```

use alloc::string::String;
use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{bytes_to_string, parse_quoted, split_quoted_csv, trim_ascii};

pub struct CnumQuery;

impl AtCommand for CnumQuery {
    const META: CommandMeta = CommandMeta::new(
        "+CNUM",
        Exclusivity::Concurrent,
        Duration::from_secs(2),
        None,
        PreconditionMask::SIM_READY,
    );
    type Response = Option<String>;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+CNUM";
        if out.len() < Q.len() {
            return Err(EncodeErr::BufferTooSmall {
                need: Q.len(),
                have: out.len(),
            });
        }
        out[..Q.len()].copy_from_slice(Q);
        Ok(Q.len())
    }

    fn decode(input: &[u8]) -> Result<Self::Response, DecodeErr> {
        // A SIM may carry several MSISDNs (voice / fax / data), one
        // `+CNUM:` line each, and some lead with an empty `+CNUM:` line.
        // Best-effort: return the first line that actually carries a
        // number, skipping empty ones rather than stopping at the first
        // `+CNUM:` match.
        for raw in input.split(|&b| b == b'\n') {
            let line = trim_ascii(raw);
            if !line.starts_with(b"+CNUM:") {
                continue;
            }
            let rest = trim_ascii(&line[b"+CNUM:".len()..]);
            if rest.is_empty() {
                continue;
            }
            // Quote-aware split — `<alpha>` may contain commas inside the
            // quoted region. We only need the second field (the number).
            // 27.007 §7.1 allows up to six fields
            // (`<alpha>,<number>,<type>,<speed>,<service>,<itc>`) plus the
            // odd proprietary tail, so size for the full grammar — a short
            // capacity would reject a valid long reply as `Malformed`. If a
            // line still overflows (or is otherwise unsplittable), skip it —
            // best-effort means a garbage line must not discard valid
            // `+CNUM:` lines that follow.
            let Ok(fields) = split_quoted_csv::<8>(rest) else {
                continue;
            };
            if fields.len() < 2 {
                continue;
            }
            // `parse_quoted` trims before stripping quotes, so a single
            // outer trim covers both the leading whitespace and any inside
            // an unquoted field.
            let num = trim_ascii(parse_quoted(fields[1]));
            if num.is_empty() {
                continue;
            }
            // Same best-effort rule for a non-UTF-8 number field: skip the
            // line and keep scanning instead of failing the whole decode.
            let Ok(num) = bytes_to_string(num) else {
                continue;
            };
            return Ok(Some(num));
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_query() {
        let mut buf = [0u8; 16];
        let n = CnumQuery.encode(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"AT+CNUM");
    }

    #[test]
    fn decode_happy() {
        let r = CnumQuery::decode(b"+CNUM: \"\",\"+48600123456\",145\r\nOK\r\n").unwrap();
        assert_eq!(r.as_deref(), Some("+48600123456"));
    }

    #[test]
    fn decode_with_alpha_label() {
        let r = CnumQuery::decode(b"+CNUM: \"Voice\",\"+14155551212\",145\r\nOK\r\n").unwrap();
        assert_eq!(r.as_deref(), Some("+14155551212"));
    }

    #[test]
    fn decode_empty_cnum_line_yields_none() {
        let r = CnumQuery::decode(b"+CNUM:\r\nOK\r\n").unwrap();
        assert_eq!(r, None);
    }

    #[test]
    fn decode_no_cnum_line_yields_none() {
        let r = CnumQuery::decode(b"OK\r\n").unwrap();
        assert_eq!(r, None);
    }

    #[test]
    fn decode_empty_quoted_number_yields_none() {
        let r = CnumQuery::decode(b"+CNUM: \"\",\"\",129\r\nOK\r\n").unwrap();
        assert_eq!(r, None);
    }

    #[test]
    fn decode_unquoted_number() {
        // Some SIMs omit quotes around the number field.
        let r = CnumQuery::decode(b"+CNUM: ,48600123456,129\r\nOK\r\n").unwrap();
        assert_eq!(r.as_deref(), Some("48600123456"));
    }

    #[test]
    fn decode_empty_first_line_falls_through_to_populated() {
        // Multi-MSISDN SIM leading with an empty `+CNUM:` line: keep
        // scanning rather than returning None at the first match.
        let r = CnumQuery::decode(b"+CNUM:\r\n+CNUM: \"\",\"+48600123456\",145\r\nOK\r\n").unwrap();
        assert_eq!(r.as_deref(), Some("+48600123456"));
    }

    #[test]
    fn decode_full_grammar_with_speed_service_tail() {
        // 27.007 §7.1 six-field form — must decode the number, not
        // overflow the field buffer into `Malformed`.
        let r =
            CnumQuery::decode(b"+CNUM: \"Voice\",\"+48600123456\",145,0,4,0\r\nOK\r\n").unwrap();
        assert_eq!(r.as_deref(), Some("+48600123456"));
    }

    #[test]
    fn decode_overflowing_line_skipped_valid_line_wins() {
        // A garbage `+CNUM:` line with more fields than the split buffer
        // holds must be skipped, not abort the decode — the valid line
        // that follows still yields the number.
        let r = CnumQuery::decode(
            b"+CNUM: a,b,c,d,e,f,g,h,i\r\n+CNUM: \"\",\"+48600123456\",145\r\nOK\r\n",
        )
        .unwrap();
        assert_eq!(r.as_deref(), Some("+48600123456"));
    }

    #[test]
    fn decode_non_utf8_number_skipped_valid_line_wins() {
        // Non-UTF-8 bytes in the number field: skip that line and keep
        // scanning rather than failing the whole decode.
        let r = CnumQuery::decode(
            b"+CNUM: \"\",\"\xff\xfe\",145\r\n+CNUM: \"\",\"+48600123456\",145\r\nOK\r\n",
        )
        .unwrap();
        assert_eq!(r.as_deref(), Some("+48600123456"));
    }

    #[test]
    fn decode_only_malformed_lines_yields_none() {
        let r = CnumQuery::decode(b"+CNUM: a,b,c,d,e,f,g,h,i\r\nOK\r\n").unwrap();
        assert_eq!(r, None);
    }
}
