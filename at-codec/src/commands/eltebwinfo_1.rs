//! AT+ELTEBWINFO=1 — current LTE bandwidth (Mediatek extension).
//!
//! The `?` form returns just the enable flag; the `=1` set form is what
//! returns the actual bandwidth value (in tenths of MHz). Live response on
//! FM350: `+ELTEBWINFO: 150` (= 15.0 MHz).

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, CsvFields};

pub struct Eltebwinfo1;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct Eltebwinfo1Data {
    /// Bandwidth in tenths of MHz (e.g. 150 = 15.0 MHz).
    pub bw_x10: i32,
}

impl AtCommand for Eltebwinfo1 {
    const META: CommandMeta = CommandMeta::new(
        "+ELTEBWINFO=1",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = Eltebwinfo1Data;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+ELTEBWINFO=1";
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
        let bw_x10 = f.next_i32()?;
        f.expect_done()?;
        Ok(Eltebwinfo1Data { bw_x10 })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fifteen_mhz() {
        let r = Eltebwinfo1::decode(b"+ELTEBWINFO: 150\r\nOK\r\n").unwrap();
        assert_eq!(r.bw_x10, 150);
    }
}
