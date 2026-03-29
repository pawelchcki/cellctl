//! AT+EREGCHK — registration check (Mediatek). `+EREGCHK: <a>,<b>`.

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, CsvFields};

pub struct EregchkQuery;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct EregchkInfo {
    pub a: i32,
    pub b: i32,
}

impl AtCommand for EregchkQuery {
    const META: CommandMeta = CommandMeta::new(
        "+EREGCHK",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = EregchkInfo;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+EREGCHK?";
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
        let mut f = CsvFields::new(body_after(input, b"+EREGCHK:")?);
        let a = f.next_i32()?;
        let b = f.next_i32()?;
        f.expect_done()?;
        Ok(EregchkInfo { a, b })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle() {
        let r = EregchkQuery::decode(b"+EREGCHK: 0,0\r\nOK\r\n").unwrap();
        assert_eq!(r.a, 0);
        assert_eq!(r.b, 0);
    }
}
