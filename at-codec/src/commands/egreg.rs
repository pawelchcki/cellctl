//! AT+EGREG — extended (PS-domain / generic) network registration status.
//!
//! Number of trailing fields after `<act>` varies between firmwares:
//!   `+EGREG: <n>,<stat>,"<tac>","<ci>",<act>,<a>,<b>,<c>,<d>,<e>,<f>` (11)
//!   `+EGREG: <n>,<stat>,"<tac>","<ci>",<act>,<a>,<b>,<c>,<d>,<e>`     (10)
//! We surface the trailing list as `Vec<i32>` rather than a fixed array,
//! capped by `MAX_TRAILING` so unbounded firmware drift fails loud.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, parse_quoted, CsvFields};

pub struct EgregQuery;

/// Cap on the trailing-int bag.  Firmwares observed so far emit 5 or 6
/// trailing fields; anything beyond this is rejected as `Malformed` so
/// future shape drift surfaces during decode rather than as silently
/// expanded positional ints.
pub const MAX_TRAILING: usize = 8;

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct EgregInfo {
    pub n: i32,
    pub stat: i32,
    pub tac: String,
    pub ci: String,
    pub act: i32,
    /// Trailing fields after `<act>` (semantics undocumented by Mediatek;
    /// preserved verbatim so dashboard work can pivot on them once decoded).
    /// Length varies (5 or 6 observed in the wild).
    pub trailing: Vec<i32>,
}

impl AtCommand for EgregQuery {
    const META: CommandMeta = CommandMeta::new(
        "+EGREG",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = EgregInfo;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+EGREG?";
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
        let mut f = CsvFields::new(body_after(input, b"+EGREG:")?);
        let n = f.next_i32()?;
        let stat = f.next_i32()?;
        let tac = core::str::from_utf8(parse_quoted(f.required()?))
            .map(|s| s.to_string())
            .map_err(|_| DecodeErr::Malformed)?;
        let ci = core::str::from_utf8(parse_quoted(f.required()?))
            .map(|s| s.to_string())
            .map_err(|_| DecodeErr::Malformed)?;
        let act = f.next_i32()?;
        let mut trailing = Vec::new();
        while let Some(field) = f.optional() {
            if trailing.len() == MAX_TRAILING {
                return Err(DecodeErr::Malformed);
            }
            trailing.push(crate::parser::parse_i32(field)?);
        }
        Ok(EgregInfo {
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
    fn live_response_eleven_fields() {
        let r =
            EgregQuery::decode(b"+EGREG: 2,1,\"DF18\",\"004237134\",16384,0,0,0,0,2,1\r\nOK\r\n")
                .unwrap();
        assert_eq!(r.n, 2);
        assert_eq!(r.stat, 1);
        assert_eq!(r.tac, "DF18");
        assert_eq!(r.act, 16384);
        assert_eq!(r.trailing.as_slice(), &[0, 0, 0, 0, 2, 1]);
    }

    #[test]
    fn live_response_ten_fields() {
        // FM350 .22.35 fresh-boot capture: 5 trailing zeros, not 6.
        let r = EgregQuery::decode(b"+EGREG: 3,1,\"DF18\",\"004237134\",4096,0,0,0,0,0\r\nOK\r\n")
            .unwrap();
        assert_eq!(r.n, 3);
        assert_eq!(r.act, 4096);
        assert_eq!(r.trailing.as_slice(), &[0, 0, 0, 0, 0]);
    }

    #[test]
    fn excessive_trailing_fields_fail() {
        // 9 trailing zeros — one over MAX_TRAILING — must surface as
        // Malformed instead of silently expanding the bag.
        let r =
            EgregQuery::decode(b"+EGREG: 2,1,\"DF18\",\"004237134\",0,0,0,0,0,0,0,0,0,0\r\nOK\r\n");
        assert!(matches!(r, Err(DecodeErr::Malformed)));
    }
}
