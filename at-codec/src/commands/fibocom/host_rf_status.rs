//! AT+GTHOSTRFSTATUS — host RF path bitmask (Fibocom vendor).
//!
//! `+GTHOSTRFSTATUS: <bitmask>`. FM350 reports `255` (all paths active).

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, CsvFields};

pub struct GtHostRfStatus;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct HostRfStatusInfo {
    pub bitmask: i32,
}

impl AtCommand for GtHostRfStatus {
    const META: CommandMeta = CommandMeta::new(
        "+GTHOSTRFSTATUS",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = HostRfStatusInfo;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+GTHOSTRFSTATUS?";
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
        let mut f = CsvFields::new(body_after(input, b"+GTHOSTRFSTATUS:")?);
        let bitmask = f.next_i32()?;
        f.expect_done()?;
        Ok(HostRfStatusInfo { bitmask })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_response() {
        let r = GtHostRfStatus::decode(b"+GTHOSTRFSTATUS: 255\r\nOK\r\n").unwrap();
        assert_eq!(r.bitmask, 255);
    }
}
