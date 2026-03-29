//! AT+CSCON — RRC connection state.
//!
//! `+CSCON: <n>,<state>[,<access>,<coreNetwork>,<...>]`
//! Field 2 (`state`) is what the dashboard wants: 1 = RRC_CONNECTED, 0 = idle.

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, CsvFields};

pub struct CsconQuery;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct CsconInfo {
    pub n: u8,
    /// 0 = idle, 1 = RRC_CONNECTED.
    pub state: u8,
}

impl AtCommand for CsconQuery {
    const META: CommandMeta = CommandMeta::new(
        "+CSCON",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = CsconInfo;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+CSCON?";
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
        // Trailing access/coreNetwork fields tolerated; we only need n,state.
        let mut f = CsvFields::new(body_after(input, b"+CSCON:")?);
        Ok(CsconInfo {
            n: f.next_u8()?,
            state: f.next_u8()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_field_form() {
        let r = CsconQuery::decode(b"+CSCON: 1,0\r\nOK\r\n").unwrap();
        assert_eq!(r.n, 1);
        assert_eq!(r.state, 0);
    }

    #[test]
    fn five_field_form() {
        let r = CsconQuery::decode(b"+CSCON: 1,1,7,1,2\r\nOK\r\n").unwrap();
        assert_eq!(r.state, 1);
    }
}
