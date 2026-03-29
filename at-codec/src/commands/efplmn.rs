//! AT+EFPLMN — forbidden-PLMN list (Mediatek vendor).
//!
//! Live response: `+EFPLMN:` (empty body) when the list is empty, otherwise
//! a comma-separated list of quoted PLMN strings. We surface the parsed
//! list verbatim.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, parse_quoted, trim_ascii};

pub struct EfplmnQuery;

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct EfplmnInfo {
    pub plmns: Vec<String>,
}

impl AtCommand for EfplmnQuery {
    const META: CommandMeta = CommandMeta::new(
        "+EFPLMN",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = EfplmnInfo;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+EFPLMN?";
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
        let body = body_after(input, b"+EFPLMN:")?;
        if body.is_empty() {
            return Ok(EfplmnInfo { plmns: Vec::new() });
        }
        let mut plmns = Vec::new();
        for raw in body.split(|&b| b == b',') {
            let inner = parse_quoted(trim_ascii(raw));
            let s = core::str::from_utf8(inner)
                .map(|s| s.to_string())
                .map_err(|_| DecodeErr::Malformed)?;
            plmns.push(s);
        }
        Ok(EfplmnInfo { plmns })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_list() {
        let r = EfplmnQuery::decode(b"+EFPLMN:\r\nOK\r\n").unwrap();
        assert!(r.plmns.is_empty());
    }

    #[test]
    fn populated_list() {
        let r = EfplmnQuery::decode(b"+EFPLMN: \"26002\",\"26003\"\r\nOK\r\n").unwrap();
        assert_eq!(r.plmns.len(), 2);
        assert_eq!(r.plmns[0], "26002");
        assert_eq!(r.plmns[1], "26003");
    }
}
