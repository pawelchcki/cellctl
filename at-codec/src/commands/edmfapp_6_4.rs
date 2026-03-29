//! AT+EDMFAPP=6,4 — CA carrier counts.
//!
//! Response: `+EDMFAPP: 6,4,<rat>,<lte_count>,<nr_count>` (the request echo
//! varies; firmware is consistent in carrying the rat + counts trio at the
//! tail of the line).

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{first_line_with_prefix, parse_i32, trim_ascii};

pub struct Edmfapp64;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct Edmfapp64Data {
    pub rat: i32,
    pub lte_count: i32,
    pub nr_count: i32,
}

impl AtCommand for Edmfapp64 {
    const META: CommandMeta = CommandMeta::new(
        "+EDMFAPP=6,4",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = Edmfapp64Data;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+EDMFAPP=6,4";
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
        let line = first_line_with_prefix(input, b"+EDMFAPP:").ok_or(DecodeErr::WrongPrefix)?;
        let rest = trim_ascii(&line[b"+EDMFAPP:".len()..]);
        let mut fields: heapless::Vec<&[u8], 8> = heapless::Vec::new();
        for part in rest.split(|&b| b == b',') {
            fields
                .push(trim_ascii(part))
                .map_err(|_| DecodeErr::Malformed)?;
        }
        if fields.len() < 5 {
            return Err(DecodeErr::Malformed);
        }
        // Last 3 fields are rat, lte_count, nr_count.
        let last = fields.len() - 1;
        let rat = parse_i32(fields[last - 2])?;
        let lte_count = parse_i32(fields[last - 1])?;
        let nr_count = parse_i32(fields[last])?;
        Ok(Edmfapp64Data {
            rat,
            lte_count,
            nr_count,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lte_only() {
        let r = Edmfapp64::decode(b"+EDMFAPP: 6,4,7,2,0\r\nOK\r\n").unwrap();
        assert_eq!(r.rat, 7);
        assert_eq!(r.lte_count, 2);
        assert_eq!(r.nr_count, 0);
    }

    #[test]
    fn endc() {
        let r = Edmfapp64::decode(b"+EDMFAPP: 6,4,11,1,1\r\n").unwrap();
        assert_eq!(r.lte_count, 1);
        assert_eq!(r.nr_count, 1);
    }
}
