//! AT+ECMPCID — proximity-cell-id list mode flag.
//!
//! `+ECMPCID: <mode>` — 0 disables the proximity-cell URC channel, 1 enables
//! it. The setter is out of scope here; this type just decodes the readback.

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, CsvFields};

pub struct EcmpcidQuery;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct EcmpcidInfo {
    pub mode: u8,
}

impl AtCommand for EcmpcidQuery {
    const META: CommandMeta = CommandMeta::new(
        "+ECMPCID",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = EcmpcidInfo;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+ECMPCID?";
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
        let mut f = CsvFields::new(body_after(input, b"+ECMPCID:")?);
        let mode = f.next_u8()?;
        f.expect_done()?;
        Ok(EcmpcidInfo { mode })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_response() {
        // Live capture has a double-space after the colon — `body_after`
        // already trims, so the parse is whitespace-insensitive.
        let r = EcmpcidQuery::decode(b"+ECMPCID:  1\r\nOK\r\n").unwrap();
        assert_eq!(r.mode, 1);
    }
}
