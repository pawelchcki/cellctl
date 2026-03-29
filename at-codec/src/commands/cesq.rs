//! AT+CESQ — extended signal quality.
//!
//! 3GPP TS 27.007 §8.69 base form:
//!   `+CESQ: <rxlev>,<ber>,<rscp>,<ecno>,<rsrq>,<rsrp>`
//!
//! Newer firmwares (FM350 included) extend the response with NR-side fields
//! after the LTE tail. We accept both 6- and 9-field forms; any further
//! trailing fields are rejected as `Malformed` rather than silently ignored,
//! so a future spec extension surfaces as a decoder failure instead of
//! quietly dropping data.
//!
//! Sentinel values per §8.69: rxlev/ber use 99 for "not known or not
//! detectable"; rscp/ecno/rsrq/rsrp use 255. The conversion helpers below
//! return `None` for any out-of-range raw value (covering both sentinels).

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, CsvFields};

pub struct Cesq;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct ExtendedSignalQuality {
    /// 0..63 (99 = unknown). dBm = -111 + rxlev (when 0..62).
    pub rxlev: u8,
    /// 0..7 (99 = unknown).
    pub ber: u8,
    /// 0..96 (255 = unknown). dBm = -120 + rscp.
    pub rscp: u8,
    /// 0..49 (255 = unknown). dB = -24 + ecno/2.
    pub ecno: u8,
    /// 0..34 (255 = unknown). dB = -20 + rsrq/2 (LTE).
    pub rsrq: u8,
    /// 0..97 (255 = unknown). dBm = -141 + rsrp (LTE).
    pub rsrp: u8,
    /// NR-RSRQ raw, when present.
    pub nr_rsrq: Option<u8>,
    /// NR-RSRP raw, when present.
    pub nr_rsrp: Option<u8>,
    /// NR-SINR raw, when present.
    pub nr_sinr: Option<u8>,
}

impl AtCommand for Cesq {
    const META: CommandMeta = CommandMeta::new(
        "+CESQ",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = ExtendedSignalQuality;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+CESQ";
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
        let mut f = CsvFields::new(body_after(input, b"+CESQ:")?);
        let rxlev = f.next_u8()?;
        let ber = f.next_u8()?;
        let rscp = f.next_u8()?;
        let ecno = f.next_u8()?;
        let rsrq = f.next_u8()?;
        let rsrp = f.next_u8()?;
        let nr_rsrq = f.opt_u8()?;
        let nr_rsrp = f.opt_u8()?;
        let nr_sinr = f.opt_u8()?;
        f.expect_done()?;
        Ok(ExtendedSignalQuality {
            rxlev,
            ber,
            rscp,
            ecno,
            rsrq,
            rsrp,
            nr_rsrq,
            nr_rsrp,
            nr_sinr,
        })
    }
}

/// Convert raw rxlev (0..62) to dBm. 99 / out-of-range → `None`.
pub fn rxlev_dbm(raw: u8) -> Option<i16> {
    if raw <= 62 {
        Some(-111 + raw as i16)
    } else {
        None
    }
}

/// Convert raw RSRP (0..97) to dBm. 255 / out-of-range → `None`.
pub fn rsrp_dbm(raw: u8) -> Option<i16> {
    if raw <= 97 {
        Some(-141 + raw as i16)
    } else {
        None
    }
}

/// Convert raw RSRQ (0..34) to half-dB units (dB * 2). 255 → `None`.
pub fn rsrq_db_x2(raw: u8) -> Option<i16> {
    if raw <= 34 {
        Some(-40 + raw as i16) // = (-20 + raw/2) * 2
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_six_field() {
        let r = Cesq::decode(b"+CESQ: 99,99,255,255,15,80\r\nOK\r\n").unwrap();
        assert_eq!(r.rxlev, 99);
        assert_eq!(r.ber, 99);
        assert_eq!(r.rsrq, 15);
        assert_eq!(r.rsrp, 80);
        assert!(r.nr_rsrq.is_none());
    }

    #[test]
    fn decode_nine_field() {
        let r = Cesq::decode(b"+CESQ: 99,99,255,255,15,80,255,255,255\r\n").unwrap();
        assert_eq!(r.rsrq, 15);
        assert_eq!(r.rsrp, 80);
        assert_eq!(r.nr_rsrq, Some(255));
        assert_eq!(r.nr_rsrp, Some(255));
        assert_eq!(r.nr_sinr, Some(255));
    }

    #[test]
    fn rejects_excess_fields() {
        assert!(matches!(
            Cesq::decode(b"+CESQ: 1,2,3,4,5,6,7,8,9,10\r\n"),
            Err(DecodeErr::Malformed)
        ));
    }

    #[test]
    fn rsrp_conversion() {
        assert_eq!(rsrp_dbm(0), Some(-141));
        assert_eq!(rsrp_dbm(80), Some(-61));
        assert_eq!(rsrp_dbm(97), Some(-44));
        assert_eq!(rsrp_dbm(255), None);
    }
}
