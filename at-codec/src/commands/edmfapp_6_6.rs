//! AT+EDMFAPP=6,6 — per-antenna RX dBm (Fibocom vendor extension).
//!
//! Real FM350 response shape:
//!   `+EDMFAPP: 6,6,<rat>,<lte0>,<lte1>,<lte2>,<lte3>[,<nr0>,<nr1>,<nr2>,<nr3>]`
//! That is: the request echo `6,6`, a RAT code, four LTE per-antenna RX
//! dBm values, and optionally four NR per-antenna RX dBm values. The NR
//! group is omitted when no 5G carriers are reported, so the shortest
//! response has 7 fields and the longest 11. Anything else is a parse
//! failure.

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{first_line_with_prefix, parse_i32, trim_ascii};

pub struct Edmfapp66;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct Edmfapp66Data {
    pub lte_rx_dbm: [i32; 4],
    /// `None` when the modem reports no NR carriers. Distinguishes the
    /// "absent" case from a hypothetical "all zero" reading.
    pub nr_rx_dbm: Option<[i32; 4]>,
}

impl AtCommand for Edmfapp66 {
    const META: CommandMeta = CommandMeta::new(
        "+EDMFAPP=6,6",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = Edmfapp66Data;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+EDMFAPP=6,6";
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
        let mut fields: heapless::Vec<&[u8], 16> = heapless::Vec::new();
        for part in rest.split(|&b| b == b',') {
            if fields.push(trim_ascii(part)).is_err() {
                return Err(DecodeErr::Malformed);
            }
        }
        // Layout: 6,6,rat at positions 0..3, LTE at 3..7, optional NR at 7..11.
        // Validate the request echo (`6,6`) explicitly so unrelated
        // `+EDMFAPP:` variants with 7/11 fields aren't mis-decoded as RX
        // dBm readings — they fail closed with `Malformed` instead.
        if fields.len() < 3 || fields[0] != b"6" || fields[1] != b"6" {
            return Err(DecodeErr::Malformed);
        }
        let n = |idx: usize| -> Result<i32, DecodeErr> { parse_i32(fields[idx]) };
        let lte_rx_dbm = match fields.len() {
            7 | 11 => [n(3)?, n(4)?, n(5)?, n(6)?],
            _ => return Err(DecodeErr::Malformed),
        };
        let nr_rx_dbm = if fields.len() == 11 {
            Some([n(7)?, n(8)?, n(9)?, n(10)?])
        } else {
            None
        };
        Ok(Edmfapp66Data {
            lte_rx_dbm,
            nr_rx_dbm,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lte_only_seven_fields() {
        // FM350 in pure LTE mode (real capture).
        let r = Edmfapp66::decode(b"+EDMFAPP: 6,6,7,-97,-95,-93,-100\r\nOK\r\n").unwrap();
        assert_eq!(r.lte_rx_dbm, [-97, -95, -93, -100]);
        assert!(r.nr_rx_dbm.is_none());
    }

    #[test]
    fn lte_plus_nr_eleven_fields() {
        // Synthetic 5G-NSA shape: same prefix plus four NR dBm values.
        let r =
            Edmfapp66::decode(b"+EDMFAPP: 6,6,11,-97,-95,-93,-100,-110,-115,-120,-130\r\nOK\r\n")
                .unwrap();
        assert_eq!(r.lte_rx_dbm, [-97, -95, -93, -100]);
        assert_eq!(r.nr_rx_dbm, Some([-110, -115, -120, -130]));
    }

    #[test]
    fn rejects_short_input() {
        assert!(matches!(
            Edmfapp66::decode(b"+EDMFAPP: 6,6,7\r\nOK\r\n"),
            Err(DecodeErr::Malformed)
        ));
    }

    #[test]
    fn rejects_unrelated_edmfapp_variant_with_matching_arity() {
        // A different +EDMFAPP variant happens to produce 7 fields. Without
        // the `6,6` header check, indices 3.. would be mis-decoded as RX
        // dBm readings.
        assert!(matches!(
            Edmfapp66::decode(b"+EDMFAPP: 1,2,7,-97,-95,-93,-100\r\nOK\r\n"),
            Err(DecodeErr::Malformed)
        ));
    }
}
