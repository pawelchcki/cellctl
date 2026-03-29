//! AT+EREJINFO — last network reject cause.
//!
//! `+EREJINFO: <code>` — 0 means "no reject pending".

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{first_line_with_prefix, parse_i32, trim_ascii};

pub struct ErejinfoQuery;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct ErejinfoData {
    pub code: i32,
}

impl AtCommand for ErejinfoQuery {
    const META: CommandMeta = CommandMeta::new(
        "+EREJINFO",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = ErejinfoData;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+EREJINFO?";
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
        let line = first_line_with_prefix(input, b"+EREJINFO:").ok_or(DecodeErr::WrongPrefix)?;
        let rest = trim_ascii(&line[b"+EREJINFO:".len()..]);
        // Some firmwares return additional comma-separated context fields;
        // we only care about the leading numeric code.
        let head = match rest.iter().position(|&b| b == b',') {
            Some(p) => &rest[..p],
            None => rest,
        };
        Ok(ErejinfoData {
            code: parse_i32(trim_ascii(head))?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scalar() {
        let r = ErejinfoQuery::decode(b"+EREJINFO: 0\r\nOK\r\n").unwrap();
        assert_eq!(r.code, 0);
    }

    #[test]
    fn extended() {
        let r = ErejinfoQuery::decode(b"+EREJINFO: 17,1,2\r\n").unwrap();
        assert_eq!(r.code, 17);
    }
}
