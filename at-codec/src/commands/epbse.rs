//! AT+EPBSE=? — phonebook serving-engine integer dump (Mediatek vendor).
//!
//! The `=?` form is normally a syntax probe but on FM350 it returns the
//! current 10-integer state vector (seq_a, seq_b, cell_id, …, padding).
//! Field 3 (cell_id) routinely exceeds `i32::MAX` (`3138336991` observed),
//! so the values are decoded as `u64`.

use alloc::vec::Vec;
use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, trim_ascii};

pub struct EpbseTestQuery;

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct EpbseInfo {
    pub values: Vec<u64>,
}

fn parse_u64(s: &[u8]) -> Result<u64, DecodeErr> {
    let s = trim_ascii(s);
    if s.is_empty() {
        return Err(DecodeErr::BadNumber);
    }
    let mut n: u64 = 0;
    for &b in s {
        if !b.is_ascii_digit() {
            return Err(DecodeErr::BadNumber);
        }
        n = n
            .checked_mul(10)
            .and_then(|v| v.checked_add((b - b'0') as u64))
            .ok_or(DecodeErr::BadNumber)?;
    }
    Ok(n)
}

impl AtCommand for EpbseTestQuery {
    const META: CommandMeta = CommandMeta::new(
        "+EPBSE",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = EpbseInfo;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+EPBSE=?";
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
        let body = body_after(input, b"+EPBSE:")?;
        let mut values = Vec::new();
        for raw in body.split(|&b| b == b',') {
            values.push(parse_u64(raw)?);
        }
        // Reject unexpected arity so a firmware shape change surfaces as a
        // decoder failure rather than silently rotating field semantics.
        if values.len() != 10 {
            return Err(DecodeErr::Malformed);
        }
        Ok(EpbseInfo { values })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_response() {
        let r = EpbseTestQuery::decode(b"+EPBSE: 154,155,3138336991,42978,66,0,0,0,0,0\r\nOK\r\n")
            .unwrap();
        assert_eq!(r.values.len(), 10);
        assert_eq!(r.values[2], 3_138_336_991);
        assert_eq!(r.values[3], 42_978);
        assert_eq!(r.values[9], 0);
    }

    #[test]
    fn rejects_wrong_arity() {
        // Nine fields instead of ten — must fail closed.
        assert!(matches!(
            EpbseTestQuery::decode(b"+EPBSE: 1,2,3,4,5,6,7,8,9\r\nOK\r\n"),
            Err(DecodeErr::Malformed)
        ));
        // Eleven fields — also rejected.
        assert!(matches!(
            EpbseTestQuery::decode(b"+EPBSE: 1,2,3,4,5,6,7,8,9,10,11\r\nOK\r\n"),
            Err(DecodeErr::Malformed)
        ));
    }
}
