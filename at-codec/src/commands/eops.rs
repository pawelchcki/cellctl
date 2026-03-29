//! AT+EOPS — extended COPS (registered operator + AcT).
//!
//! FM350 live response: `+EOPS: <mode>,<format>,"<plmn>",<act>`.

use alloc::string::{String, ToString};
use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, parse_quoted, CsvFields};

pub struct EopsQuery;

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct EopsInfo {
    pub mode: i32,
    pub format: i32,
    pub plmn: String,
    pub act: i32,
}

impl AtCommand for EopsQuery {
    const META: CommandMeta = CommandMeta::new(
        "+EOPS",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = EopsInfo;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+EOPS?";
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
        let mut f = CsvFields::new(body_after(input, b"+EOPS:")?);
        let mode = f.next_i32()?;
        let format = f.next_i32()?;
        let plmn = core::str::from_utf8(parse_quoted(f.required()?))
            .map(|s| s.to_string())
            .map_err(|_| DecodeErr::Malformed)?;
        let act = f.next_i32()?;
        f.expect_done()?;
        Ok(EopsInfo {
            mode,
            format,
            plmn,
            act,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_response() {
        let r = EopsQuery::decode(b"+EOPS: 0,2,\"26003\",16384\r\nOK\r\n").unwrap();
        assert_eq!(r.mode, 0);
        assert_eq!(r.format, 2);
        assert_eq!(r.plmn, "26003");
        assert_eq!(r.act, 16384);
    }
}
