//! AT+GTCXPSTATE — coexistence-state scalar (Fibocom vendor).
//!
//! `+GTCXPSTATE: <state>`.

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, CsvFields};

pub struct GtCxpState;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct GtCxpStateInfo {
    pub state: i32,
}

impl AtCommand for GtCxpState {
    const META: CommandMeta = CommandMeta::new(
        "+GTCXPSTATE",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = GtCxpStateInfo;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+GTCXPSTATE?";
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
        let mut f = CsvFields::new(body_after(input, b"+GTCXPSTATE:")?);
        let state = f.next_i32()?;
        f.expect_done()?;
        Ok(GtCxpStateInfo { state })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle() {
        let r = GtCxpState::decode(b"+GTCXPSTATE: 0\r\nOK\r\n").unwrap();
        assert_eq!(r.state, 0);
    }
}
