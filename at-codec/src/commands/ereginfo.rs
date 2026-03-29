//! AT+EREGINFO — reg-info bitfield (Mediatek). `+EREGINFO: <bits>`.

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, CsvFields};

pub struct EreginfoQuery;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct EreginfoInfo {
    pub bitfield: i32,
}

impl AtCommand for EreginfoQuery {
    const META: CommandMeta = CommandMeta::new(
        "+EREGINFO",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = EreginfoInfo;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+EREGINFO?";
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
        let mut f = CsvFields::new(body_after(input, b"+EREGINFO:")?);
        let bitfield = f.next_i32()?;
        f.expect_done()?;
        Ok(EreginfoInfo { bitfield })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero() {
        let r = EreginfoQuery::decode(b"+EREGINFO: 0\r\nOK\r\n").unwrap();
        assert_eq!(r.bitfield, 0);
    }
}
