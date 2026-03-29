//! AT+ENWBDINFO — network bandwidth info scalar (Mediatek). `+ENWBDINFO: <int>`.

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, CsvFields};

pub struct EnwbdinfoQuery;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct EnwbdinfoInfo {
    pub value: i32,
}

impl AtCommand for EnwbdinfoQuery {
    const META: CommandMeta = CommandMeta::new(
        "+ENWBDINFO",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = EnwbdinfoInfo;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+ENWBDINFO?";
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
        let mut f = CsvFields::new(body_after(input, b"+ENWBDINFO:")?);
        let value = f.next_i32()?;
        f.expect_done()?;
        Ok(EnwbdinfoInfo { value })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero() {
        let r = EnwbdinfoQuery::decode(b"+ENWBDINFO: 0\r\nOK\r\n").unwrap();
        assert_eq!(r.value, 0);
    }
}
