//! AT+EREG — extended (CS-domain) network registration status.
//!
//! Mediatek extension; same shape as `+CEREG?` but reports the CS domain on
//! firmwares that decouple it from PS. FM350 live forms observed:
//!   `+EREG: <n>,<stat>,"<tac>","<ci>",<act>,<x>,<y>`           (7 fields)
//!   `+EREG: <n>,<stat>,"<tac>","<ci>",<act>,<a>,<b>,<c>,<d>`   (9 fields)
//!
//! The number of trailing fields after `<act>` varies between firmware
//! versions, so we surface them as a `Vec<i32>` rather than a fixed array.
//! `MAX_TRAILING` caps the bag — anything wider is firmware drift we want
//! to fail loud on rather than swallow positionally.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, parse_quoted, CsvFields};

pub struct EregQuery;

/// Cap on the trailing-int bag.  Firmwares observed so far emit 2 or 4
/// trailing zeros after `<act>`; anything beyond this is rejected as
/// `Malformed` so a future shape change surfaces during decode rather
/// than as a `trailing[7]` access in some downstream caller.
pub const MAX_TRAILING: usize = 8;

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct EregInfo {
    pub n: i32,
    pub stat: i32,
    /// TAC as the modem reported it (raw quoted string, hex-encoded).
    pub tac: String,
    /// Cell ID as the modem reported it (raw quoted string).
    pub ci: String,
    pub act: i32,
    pub trailing: Vec<i32>,
}

fn quoted_string(field: &[u8]) -> Result<String, DecodeErr> {
    core::str::from_utf8(parse_quoted(field))
        .map(|s| s.to_string())
        .map_err(|_| DecodeErr::Malformed)
}

impl AtCommand for EregQuery {
    const META: CommandMeta = CommandMeta::new(
        "+EREG",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = EregInfo;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+EREG?";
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
        let mut f = CsvFields::new(body_after(input, b"+EREG:")?);
        let n = f.next_i32()?;
        let stat = f.next_i32()?;
        let tac = quoted_string(f.required()?)?;
        let ci = quoted_string(f.required()?)?;
        let act = f.next_i32()?;
        let mut trailing = Vec::new();
        while let Some(field) = f.optional() {
            if trailing.len() == MAX_TRAILING {
                return Err(DecodeErr::Malformed);
            }
            trailing.push(crate::parser::parse_i32(field)?);
        }
        Ok(EregInfo {
            n,
            stat,
            tac,
            ci,
            act,
            trailing,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_response_seven_fields() {
        let r =
            EregQuery::decode(b"+EREG: 2,6,\"DF16\",\"004237134\",16384,0,0\r\nOK\r\n").unwrap();
        assert_eq!(r.n, 2);
        assert_eq!(r.stat, 6);
        assert_eq!(r.tac, "DF16");
        assert_eq!(r.ci, "004237134");
        assert_eq!(r.act, 16384);
        assert_eq!(r.trailing.as_slice(), &[0, 0]);
    }

    #[test]
    fn live_response_nine_fields() {
        // FM350 .22.35 fresh-boot capture: 4 trailing zeros instead of 2.
        let r =
            EregQuery::decode(b"+EREG: 3,6,\"DF16\",\"004237134\",4096,0,0,0,0\r\nOK\r\n").unwrap();
        assert_eq!(r.n, 3);
        assert_eq!(r.act, 4096);
        assert_eq!(r.trailing.as_slice(), &[0, 0, 0, 0]);
    }

    #[test]
    fn excessive_trailing_fields_fail() {
        // Synthetic shape: <act>=0 followed by 9 trailing zeros (one over
        // MAX_TRAILING). A real modem emitting this would be a wire-format
        // change worth surfacing, not silently absorbing.
        let r =
            EregQuery::decode(b"+EREG: 2,6,\"DF16\",\"004237134\",0,0,0,0,0,0,0,0,0,0\r\nOK\r\n");
        assert!(matches!(r, Err(DecodeErr::Malformed)));
    }
}
