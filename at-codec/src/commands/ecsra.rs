//! AT+ECSRA — cell-search RA tuple (Mediatek vendor). 6 ints.

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, parse_csv_ints, trim_ascii};

pub struct EcsraQuery;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct EcsraInfo {
    pub values: [i32; 6],
}

impl AtCommand for EcsraQuery {
    const META: CommandMeta = CommandMeta::new(
        "+ECSRA",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = EcsraInfo;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+ECSRA?";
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
        let body = trim_ascii(body_after(input, b"+ECSRA:")?);
        let values = parse_csv_ints::<6>(body)?;
        Ok(EcsraInfo { values })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_response() {
        let r = EcsraQuery::decode(b"+ECSRA: 0,0,0,0,0,0\r\nOK\r\n").unwrap();
        assert_eq!(r.values, [0, 0, 0, 0, 0, 0]);
    }
}
