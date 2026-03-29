//! AT+EUEDRX — UE eDRX configuration (Mediatek). `+EUEDRX: <rat>,<value>`.

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, CsvFields};

pub struct EuedrxQuery;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct EuedrxInfo {
    pub rat: i32,
    pub value: i32,
}

impl AtCommand for EuedrxQuery {
    const META: CommandMeta = CommandMeta::new(
        "+EUEDRX",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = EuedrxInfo;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+EUEDRX?";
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
        let mut f = CsvFields::new(body_after(input, b"+EUEDRX:")?);
        let rat = f.next_i32()?;
        let value = f.next_i32()?;
        f.expect_done()?;
        Ok(EuedrxInfo { rat, value })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_response() {
        let r = EuedrxQuery::decode(b"+EUEDRX: 7,0\r\nOK\r\n").unwrap();
        assert_eq!(r.rat, 7);
        assert_eq!(r.value, 0);
    }
}
