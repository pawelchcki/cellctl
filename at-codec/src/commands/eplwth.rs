//! AT+EPLWTH — power-low threshold tuple (Mediatek). 5 ints.

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, parse_csv_ints, trim_ascii};

pub struct EplwthQuery;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct EplwthInfo {
    pub values: [i32; 5],
}

impl AtCommand for EplwthQuery {
    const META: CommandMeta = CommandMeta::new(
        "+EPLWTH",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = EplwthInfo;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+EPLWTH?";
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
        let body = trim_ascii(body_after(input, b"+EPLWTH:")?);
        let values = parse_csv_ints::<5>(body)?;
        Ok(EplwthInfo { values })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_response() {
        let r = EplwthQuery::decode(b"+EPLWTH: 0,0,0,0,0\r\nOK\r\n").unwrap();
        assert_eq!(r.values, [0, 0, 0, 0, 0]);
    }
}
