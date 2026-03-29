//! AT+EDMFAPP=6,5 — vendor-internal scalar (semantics TBD).
//!
//! Live response: `+EDMFAPP: 6,5,<scalar>` (FM350 reports 0).

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, CsvFields};

pub struct Edmfapp65;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct Edmfapp65Data {
    pub scalar: i32,
}

impl AtCommand for Edmfapp65 {
    const META: CommandMeta = CommandMeta::new(
        "+EDMFAPP=6,5",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = Edmfapp65Data;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+EDMFAPP=6,5";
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
        let mut f = CsvFields::new(body_after(input, b"+EDMFAPP:")?);
        let prefix_a = f.next_i32()?;
        let prefix_b = f.next_i32()?;
        if (prefix_a, prefix_b) != (6, 5) {
            return Err(DecodeErr::Malformed);
        }
        let scalar = f.next_i32()?;
        f.expect_done()?;
        Ok(Edmfapp65Data { scalar })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_response() {
        let r = Edmfapp65::decode(b"+EDMFAPP: 6,5,0\r\nOK\r\n").unwrap();
        assert_eq!(r.scalar, 0);
    }
}
