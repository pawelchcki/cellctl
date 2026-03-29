//! AT+ELATENCY — Fibocom round-trip latency probe.
//!
//! `+ELATENCY: <mode>,<max_buf>,<current_ms>`.

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{first_line_with_prefix, parse_csv_ints, trim_ascii};

pub struct ElatencyQuery;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct ElatencyData {
    pub mode: i32,
    pub max_buf: i32,
    pub current_ms: i32,
}

impl AtCommand for ElatencyQuery {
    const META: CommandMeta = CommandMeta::new(
        "+ELATENCY",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = ElatencyData;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+ELATENCY?";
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
        let line = first_line_with_prefix(input, b"+ELATENCY:").ok_or(DecodeErr::WrongPrefix)?;
        let rest = trim_ascii(&line[b"+ELATENCY:".len()..]);
        let v = parse_csv_ints::<3>(rest)?;
        Ok(ElatencyData {
            mode: v[0],
            max_buf: v[1],
            current_ms: v[2],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typical() {
        let r = ElatencyQuery::decode(b"+ELATENCY: 1,200,42\r\nOK\r\n").unwrap();
        assert_eq!(r.current_ms, 42);
        assert_eq!(r.max_buf, 200);
    }
}
