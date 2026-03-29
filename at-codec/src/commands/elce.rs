//! AT+ELCE — link capacity estimation enable flag (Mediatek). `+ELCE: <flag>`.

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, CsvFields};

pub struct ElceQuery;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct ElceInfo {
    pub flag: i32,
}

impl AtCommand for ElceQuery {
    const META: CommandMeta = CommandMeta::new(
        "+ELCE",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = ElceInfo;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+ELCE?";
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
        let mut f = CsvFields::new(body_after(input, b"+ELCE:")?);
        let flag = f.next_i32()?;
        f.expect_done()?;
        Ok(ElceInfo { flag })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled() {
        let r = ElceQuery::decode(b"+ELCE: 0\r\nOK\r\n").unwrap();
        assert_eq!(r.flag, 0);
    }
}
