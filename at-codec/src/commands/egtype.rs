//! AT+EGTYPE — generation/RAT family flag (Mediatek extension).
//!
//! `+EGTYPE: <gen>` where `gen ∈ 0..4`. 1 = LTE on the FM350.

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, CsvFields};

pub struct EgtypeQuery;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct EgtypeInfo {
    pub gen: u8,
}

impl AtCommand for EgtypeQuery {
    const META: CommandMeta = CommandMeta::new(
        "+EGTYPE",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = EgtypeInfo;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+EGTYPE?";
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
        let mut f = CsvFields::new(body_after(input, b"+EGTYPE:")?);
        let gen = f.next_u8()?;
        f.expect_done()?;
        Ok(EgtypeInfo { gen })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lte() {
        let r = EgtypeQuery::decode(b"+EGTYPE: 1\r\nOK\r\n").unwrap();
        assert_eq!(r.gen, 1);
    }
}
