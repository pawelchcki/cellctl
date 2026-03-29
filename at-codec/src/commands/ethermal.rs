//! AT+ETHERMAL — Fibocom thermal sensors.
//!
//! Variable-length CSV. Field 1 is the sensor index (always `0` for the
//! SoC temperature in observed FM350 captures); field 2 is the SoC °C
//! reading and may be negative (`-3` is normal at boot in cold
//! environments) so the parser must accept signed ints. The remaining
//! fields are unused.
//!
//! We assert `sensor_idx == 0` rather than discard it — if a future
//! firmware reorders sensors so field 2 is some other reading, this
//! surfaces as `Malformed` instead of a silently mis-attributed metric.

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, CsvFields};

pub struct EthermalQuery;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct EthermalInfo {
    pub soc_c: i16,
}

impl AtCommand for EthermalQuery {
    const META: CommandMeta = CommandMeta::new(
        "+ETHERMAL",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = EthermalInfo;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+ETHERMAL?";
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
        let mut f = CsvFields::new(body_after(input, b"+ETHERMAL:")?);
        let sensor_idx = f.next_i32()?;
        if sensor_idx != 0 {
            return Err(DecodeErr::Malformed);
        }
        let v = f.next_i32()?;
        Ok(EthermalInfo {
            soc_c: i16::try_from(v).map_err(|_| DecodeErr::BadNumber)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positive_temp() {
        let r = EthermalQuery::decode(b"+ETHERMAL: 0,42,1,2,3\r\nOK\r\n").unwrap();
        assert_eq!(r.soc_c, 42);
    }

    #[test]
    fn negative_temp() {
        let r = EthermalQuery::decode(b"+ETHERMAL: 0,-3\r\nOK\r\n").unwrap();
        assert_eq!(r.soc_c, -3);
    }

    #[test]
    fn unknown_sensor_index_is_malformed() {
        // Reordered firmware where sensor_idx=1 is the SoC instead of
        // sensor_idx=0 must surface as a decoder error rather than
        // silently report the wrong sensor's temperature.
        assert!(matches!(
            EthermalQuery::decode(b"+ETHERMAL: 1,42\r\nOK\r\n"),
            Err(DecodeErr::Malformed)
        ));
    }
}
