//! AT+ELTEBWINFO? — LTE bandwidth-info enable flag (Mediatek).
//!
//! `+ELTEBWINFO: <flag>` — the `?` form returns the enable flag, not the
//! bandwidth value. Use `+ELTEBWINFO=1` (set form) to get the actual
//! bandwidth — see `eltebwinfo_1.rs`.

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, CsvFields};

pub struct EltebwinfoQuery;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct EltebwinfoInfo {
    pub flag: u8,
}

impl AtCommand for EltebwinfoQuery {
    const META: CommandMeta = CommandMeta::new(
        "+ELTEBWINFO",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = EltebwinfoInfo;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+ELTEBWINFO?";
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
        let mut f = CsvFields::new(body_after(input, b"+ELTEBWINFO:")?);
        let flag = f.next_u8()?;
        f.expect_done()?;
        Ok(EltebwinfoInfo { flag })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enabled() {
        let r = EltebwinfoQuery::decode(b"+ELTEBWINFO: 1\r\nOK\r\n").unwrap();
        assert_eq!(r.flag, 1);
    }
}
