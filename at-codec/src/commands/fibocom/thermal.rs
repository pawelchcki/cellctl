//! AT+GTTHERMAL — thermal-management enabled flag (Fibocom vendor).
//!
//! `+GTTHERMAL: <flag>` — *not* the temperature value (that's `+ETHERMAL?`).

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, CsvFields};

pub struct GtThermal;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct GtThermalInfo {
    pub flag: u8,
}

impl AtCommand for GtThermal {
    const META: CommandMeta = CommandMeta::new(
        "+GTTHERMAL",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = GtThermalInfo;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+GTTHERMAL?";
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
        let mut f = CsvFields::new(body_after(input, b"+GTTHERMAL:")?);
        let flag = f.next_u8()?;
        f.expect_done()?;
        Ok(GtThermalInfo { flag })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enabled() {
        let r = GtThermal::decode(b"+GTTHERMAL: 1\r\nOK\r\n").unwrap();
        assert_eq!(r.flag, 1);
    }
}
