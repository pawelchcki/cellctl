//! AT+CEER — extended error report.
//!
//! `+CEER: <text>` or `+CEER: <code>,<text>` depending on firmware. We surface
//! `code` as a number and `text` as the operator-supplied string. If the body
//! has no comma it is treated as text-only with `code = 0`. If a comma is
//! present, the leading token must parse as an integer — a garbled head is
//! returned as `Malformed` rather than silently falling through to the
//! text-only branch (which would emit `code = 0`, indistinguishable from
//! "no error" on the dashboard).

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{first_line_with_prefix, parse_i32, parse_quoted, trim_ascii};

pub struct CeerQuery;

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct CeerInfo {
    pub code: i32,
    pub text: alloc::string::String,
}

impl AtCommand for CeerQuery {
    const META: CommandMeta = CommandMeta::new(
        "+CEER",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = CeerInfo;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+CEER";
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
        use alloc::string::ToString;

        let line = first_line_with_prefix(input, b"+CEER:").ok_or(DecodeErr::WrongPrefix)?;
        let rest = trim_ascii(&line[b"+CEER:".len()..]);
        // `<code>,<text>` if a comma is present. Once we commit to that
        // shape, a parse failure on the leading token is a hard error —
        // falling back to text-only here would silently emit `code = 0`
        // (= "no error") for garbage in a real-error response.
        if let Some(comma) = rest.iter().position(|&b| b == b',') {
            let head = trim_ascii(&rest[..comma]);
            let code = parse_i32(head)?;
            let tail = parse_quoted(trim_ascii(&rest[comma + 1..]));
            let text = core::str::from_utf8(tail)
                .map_err(|_| DecodeErr::Malformed)?
                .to_string();
            return Ok(CeerInfo { code, text });
        }
        let text_bytes = parse_quoted(rest);
        let text = core::str::from_utf8(text_bytes)
            .map_err(|_| DecodeErr::Malformed)?
            .to_string();
        Ok(CeerInfo { code: 0, text })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_only() {
        let r = CeerQuery::decode(b"+CEER: \"No error\"\r\nOK\r\n").unwrap();
        assert_eq!(r.code, 0);
        assert_eq!(r.text, "No error");
    }

    #[test]
    fn code_and_text() {
        let r = CeerQuery::decode(b"+CEER: 17,\"USIM removed\"\r\nOK\r\n").unwrap();
        assert_eq!(r.code, 17);
        assert_eq!(r.text, "USIM removed");
    }

    #[test]
    fn garbled_head_with_comma_is_bad_number() {
        // Once a comma commits us to `<code>,<text>`, a non-numeric head must
        // surface as a decode error rather than silently degrading to
        // `code = 0` — that would look like "no error" on the dashboard.
        assert!(matches!(
            CeerQuery::decode(b"+CEER: 17abc,\"USIM removed\"\r\nOK\r\n"),
            Err(DecodeErr::BadNumber)
        ));
    }
}
