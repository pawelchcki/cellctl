//! AT+ERFIDX — RF index sentinels (Mediatek vendor).
//!
//! Live response: `+ERFIDX: <a>,<b>,<c>,<d>` — typically a leading int and
//! three sentinels (`255`).

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, CsvFields};

pub struct ErfidxQuery;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct ErfidxInfo {
    pub values: [i32; 4],
}

impl AtCommand for ErfidxQuery {
    const META: CommandMeta = CommandMeta::new(
        "+ERFIDX",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = ErfidxInfo;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+ERFIDX?";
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
        let mut f = CsvFields::new(body_after(input, b"+ERFIDX:")?);
        let mut values = [0i32; 4];
        for slot in values.iter_mut() {
            *slot = f.next_i32()?;
        }
        f.expect_done()?;
        Ok(ErfidxInfo { values })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_response() {
        let r = ErfidxQuery::decode(b"+ERFIDX: 0, 255, 255, 255\r\nOK\r\n").unwrap();
        assert_eq!(r.values, [0, 255, 255, 255]);
    }
}
