//! AT+EDMFAPP=6,8 — vendor diag blob (Mediatek Fibocom).
//!
//! Live response shape (FM350):
//!   `+EDMFAPP: 6,8,<id>,<type>,<len>,<x>,<len2>,"<hex blob>"`
//! Blob contents are vendor-internal; we surface the hex string verbatim so
//! callers that need to decode it later don't lose information.

use alloc::string::{String, ToString};
use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, parse_quoted, CsvFields};

pub struct Edmfapp68;

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct Edmfapp68Data {
    pub id: i32,
    pub type_: i32,
    pub len: i32,
    pub x: i32,
    pub len2: i32,
    pub blob: String,
}

impl AtCommand for Edmfapp68 {
    const META: CommandMeta = CommandMeta::new(
        "+EDMFAPP=6,8",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = Edmfapp68Data;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+EDMFAPP=6,8";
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
        if (prefix_a, prefix_b) != (6, 8) {
            return Err(DecodeErr::Malformed);
        }
        let id = f.next_i32()?;
        let type_ = f.next_i32()?;
        let len = f.next_i32()?;
        let x = f.next_i32()?;
        let len2 = f.next_i32()?;
        let blob = core::str::from_utf8(parse_quoted(f.required()?))
            .map(|s| s.to_string())
            .map_err(|_| DecodeErr::Malformed)?;
        f.expect_done()?;
        Ok(Edmfapp68Data {
            id,
            type_,
            len,
            x,
            len2,
            blob,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_response() {
        let r = Edmfapp68::decode(
            b"+EDMFAPP: 6,8,0,7,38,0,38,\"3C2154170C00C0000100600E04E00DC04D6B00\"\r\nOK\r\n",
        )
        .unwrap();
        assert_eq!(r.id, 0);
        assert_eq!(r.type_, 7);
        assert_eq!(r.len, 38);
        assert_eq!(r.x, 0);
        assert_eq!(r.len2, 38);
        assert_eq!(r.blob, "3C2154170C00C0000100600E04E00DC04D6B00");
    }
}
