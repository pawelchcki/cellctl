//! AT+ECAINFO — Fibocom carrier-aggregation info.
//!
//! `+ECAINFO: <ca_active>,<pcell_bw>,<scell_bw1>,<scell_bw2>,<scell_bw3>,<scell_bw4>`

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{first_line_with_prefix, parse_csv_ints, trim_ascii};

pub struct EcainfoQuery;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct EcainfoData {
    pub ca_active: i32,
    pub pcell_bw: i32,
    pub scell_bw: [i32; 4],
}

impl AtCommand for EcainfoQuery {
    const META: CommandMeta = CommandMeta::new(
        "+ECAINFO",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = EcainfoData;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+ECAINFO?";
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
        let line = first_line_with_prefix(input, b"+ECAINFO:").ok_or(DecodeErr::WrongPrefix)?;
        let rest = trim_ascii(&line[b"+ECAINFO:".len()..]);
        let v = parse_csv_ints::<6>(rest)?;
        Ok(EcainfoData {
            ca_active: v[0],
            pcell_bw: v[1],
            scell_bw: [v[2], v[3], v[4], v[5]],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ca_off() {
        let r = EcainfoQuery::decode(b"+ECAINFO: 0,100,0,0,0,0\r\nOK\r\n").unwrap();
        assert_eq!(r.ca_active, 0);
        assert_eq!(r.pcell_bw, 100);
        assert_eq!(r.scell_bw, [0, 0, 0, 0]);
    }

    #[test]
    fn ca_two_carriers() {
        let r = EcainfoQuery::decode(b"+ECAINFO: 1,100,50,0,0,0\r\n").unwrap();
        assert_eq!(r.scell_bw[0], 50);
    }
}
