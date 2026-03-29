//! AT+EDMFAPP=6,1 — capability pair (Mediatek Fibocom carrier-info shim).
//!
//! Live response: `+EDMFAPP: 6,1,<a>,<b>` (FM350 reports `8,4`).

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, CsvFields};

pub struct Edmfapp61;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct Edmfapp61Data {
    pub a: i32,
    pub b: i32,
}

impl AtCommand for Edmfapp61 {
    const META: CommandMeta = CommandMeta::new(
        "+EDMFAPP=6,1",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = Edmfapp61Data;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+EDMFAPP=6,1";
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
        if (prefix_a, prefix_b) != (6, 1) {
            return Err(DecodeErr::Malformed);
        }
        let a = f.next_i32()?;
        let b = f.next_i32()?;
        f.expect_done()?;
        Ok(Edmfapp61Data { a, b })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_response() {
        let r = Edmfapp61::decode(b"+EDMFAPP: 6,1,8,4\r\nOK\r\n").unwrap();
        assert_eq!(r.a, 8);
        assert_eq!(r.b, 4);
    }

    #[test]
    fn rejects_other_subop() {
        assert!(matches!(
            Edmfapp61::decode(b"+EDMFAPP: 6,4,8,4\r\nOK\r\n"),
            Err(DecodeErr::Malformed)
        ));
    }
}
