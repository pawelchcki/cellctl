//! AT+EFMCC — MCC-from-EF flag (Mediatek). `+EFMCC: <flag>`.

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, CsvFields};

pub struct EfmccQuery;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct EfmccInfo {
    pub flag: i32,
}

impl AtCommand for EfmccQuery {
    const META: CommandMeta = CommandMeta::new(
        "+EFMCC",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = EfmccInfo;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+EFMCC?";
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
        let mut f = CsvFields::new(body_after(input, b"+EFMCC:")?);
        let flag = f.next_i32()?;
        f.expect_done()?;
        Ok(EfmccInfo { flag })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero() {
        let r = EfmccQuery::decode(b"+EFMCC: 0\r\nOK\r\n").unwrap();
        assert_eq!(r.flag, 0);
    }
}
