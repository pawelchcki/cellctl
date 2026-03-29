//! AT+EMEMS — SMS storage availability tuple (Mediatek). 4 ints.

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, parse_csv_ints, trim_ascii};

pub struct EmemsQuery;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct EmemsInfo {
    pub values: [i32; 4],
}

impl AtCommand for EmemsQuery {
    const META: CommandMeta = CommandMeta::new(
        "+EMEMS",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = EmemsInfo;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+EMEMS?";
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
        let body = trim_ascii(body_after(input, b"+EMEMS:")?);
        let values = parse_csv_ints::<4>(body)?;
        Ok(EmemsInfo { values })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_response() {
        let r = EmemsQuery::decode(b"+EMEMS: 0, 0, 1, 0\r\nOK\r\n").unwrap();
        assert_eq!(r.values, [0, 0, 1, 0]);
    }
}
