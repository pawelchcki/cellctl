//! AT+C5GREG — 5G/NR registration status (3GPP TS 27.007 §10.1.55).
//!
//! Spec read-response is `+C5GREG: <n>,<stat>[,"<tac>","<nci>",<act>...]`,
//! but the FM350 deviates: it omits the leading `<n>` and emits
//!   * `+C5GREG: <stat>`                          — verbosity n=0
//!   * `+C5GREG: <stat>,"<tac>","<nci>",<act>`    — after `AT+C5GREG=2`
//!
//! Both 4-field probe captures used in the unit tests below are unambiguous:
//! `<stat>` is always an unquoted int, while position 2 (`<tac>`) is a
//! quoted hex string, so reading the first int as `<stat>` would never
//! mis-decode an `<n>,<stat>` shape as `<stat>,<tac>`.

use alloc::string::{String, ToString};
use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, parse_quoted, CsvFields};

pub struct C5gregQuery;

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct C5gregExtra {
    pub tac: String,
    pub nci: String,
    pub act: i32,
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct C5gregInfo {
    pub stat: i32,
    pub extra: Option<C5gregExtra>,
}

impl AtCommand for C5gregQuery {
    const META: CommandMeta = CommandMeta::new(
        "+C5GREG",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = C5gregInfo;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+C5GREG?";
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
        let mut f = CsvFields::new(body_after(input, b"+C5GREG:")?);
        let stat = f.next_i32()?;
        let extra = match f.optional() {
            None => None,
            Some(tac_field) => {
                let tac = core::str::from_utf8(parse_quoted(tac_field))
                    .map(|s| s.to_string())
                    .map_err(|_| DecodeErr::Malformed)?;
                let nci = core::str::from_utf8(parse_quoted(f.required()?))
                    .map(|s| s.to_string())
                    .map_err(|_| DecodeErr::Malformed)?;
                let act = f.next_i32()?;
                f.expect_done()?;
                Some(C5gregExtra { tac, nci, act })
            }
        };
        Ok(C5gregInfo { stat, extra })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_only() {
        let r = C5gregQuery::decode(b"+C5GREG: 0\r\nOK\r\n").unwrap();
        assert_eq!(r.stat, 0);
        assert!(r.extra.is_none());
    }

    #[test]
    fn full_form() {
        let r = C5gregQuery::decode(b"+C5GREG: 1,\"DF18\",\"00000001\",13\r\nOK\r\n").unwrap();
        assert_eq!(r.stat, 1);
        let extra = r.extra.unwrap();
        assert_eq!(extra.tac, "DF18");
        assert_eq!(extra.nci, "00000001");
        assert_eq!(extra.act, 13);
    }
}
