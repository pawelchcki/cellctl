//! AT+EDMFAPP=6,2 — capability vector (Mediatek Fibocom carrier-info shim).
//!
//! Live response shape (FM350): `+EDMFAPP: 6,2,<rat>,<n_lte>,<n_nr>,<v...>`.
//! The leading `<rat>,<n_lte>,<n_nr>` is fixed; the trailing `<v...>` vector
//! is variable-length and vendor-internal — observed lengths range from 0
//! (e.g. `+EDMFAPP: 6,2,255,0,0` when no carriers are reported) to 9
//! (the `+EDMFAPP: 6,2,13,1,1,7,1,1,7,0,1,11,1,2` capture in the test
//! below). We surface the trailing values verbatim as `Vec<i32>` so we
//! don't lose data when more fields appear in newer firmwares.

use alloc::vec::Vec;
use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, CsvFields};

pub struct Edmfapp62;

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct Edmfapp62Data {
    pub rat: i32,
    pub n_lte: i32,
    pub n_nr: i32,
    pub trailing: Vec<i32>,
}

impl AtCommand for Edmfapp62 {
    const META: CommandMeta = CommandMeta::new(
        "+EDMFAPP=6,2",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = Edmfapp62Data;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+EDMFAPP=6,2";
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
        if (prefix_a, prefix_b) != (6, 2) {
            return Err(DecodeErr::Malformed);
        }
        let rat = f.next_i32()?;
        let n_lte = f.next_i32()?;
        let n_nr = f.next_i32()?;
        let mut trailing = Vec::new();
        while let Some(field) = f.optional() {
            trailing.push(crate::parser::parse_i32(field)?);
        }
        Ok(Edmfapp62Data {
            rat,
            n_lte,
            n_nr,
            trailing,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_response() {
        let r = Edmfapp62::decode(b"+EDMFAPP: 6,2,13,1,1,7,1,1,7,0,1,11,1,2\r\nOK\r\n").unwrap();
        assert_eq!(r.rat, 13);
        assert_eq!(r.n_lte, 1);
        assert_eq!(r.n_nr, 1);
        assert_eq!(r.trailing.as_slice(), &[7, 1, 1, 7, 0, 1, 11, 1, 2]);
    }
}
