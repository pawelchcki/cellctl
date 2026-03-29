//! AT+ESLOTSINFO — multi-slot SIM info (Mediatek vendor).
//!
//! Live response (FM350 with 2 SIM slots):
//!
//! ```text
//! +ESLOTSINFO: <count>, "<cpin>","<present>","<kind>","<atr>","<iccid_or_imsi>","<extra>", ...
//! ```
//!
//! `<count>` is followed by `count * 6` quoted fields, one tuple per slot.
//! Slot fields: `cpin` (e.g. `+CPIN: READY`), `present`, `kind`, `atr`,
//! `iccid_or_imsi`, `extra`.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, parse_quoted, CsvFields};

pub struct EslotsinfoQuery;

/// Cap on `<count>` before any per-slot allocation.  Modems with more
/// than two physical slots are unheard of in this product class; an
/// untrusted value beyond this is rejected as `Malformed` so a
/// corrupted/hostile response cannot trigger a multi-MB allocation.
pub const MAX_SLOTS: i32 = 8;

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct SlotInfo {
    pub cpin: String,
    pub present: String,
    pub kind: String,
    pub atr: String,
    pub iccid_or_imsi: String,
    pub extra: String,
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct EslotsinfoData {
    pub count: i32,
    pub slots: Vec<SlotInfo>,
}

fn quoted_string(field: &[u8]) -> Result<String, DecodeErr> {
    core::str::from_utf8(parse_quoted(field))
        .map(|s| s.to_string())
        .map_err(|_| DecodeErr::Malformed)
}

impl AtCommand for EslotsinfoQuery {
    const META: CommandMeta = CommandMeta::new(
        "+ESLOTSINFO",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = EslotsinfoData;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+ESLOTSINFO?";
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
        let mut f = CsvFields::new(body_after(input, b"+ESLOTSINFO:")?);
        let count = f.next_i32()?;
        if !(0..=MAX_SLOTS).contains(&count) {
            return Err(DecodeErr::Malformed);
        }
        let mut slots = Vec::with_capacity(count as usize);
        for _ in 0..count {
            let cpin = quoted_string(f.required()?)?;
            let present = quoted_string(f.required()?)?;
            let kind = quoted_string(f.required()?)?;
            let atr = quoted_string(f.required()?)?;
            let iccid_or_imsi = quoted_string(f.required()?)?;
            let extra = quoted_string(f.required()?)?;
            slots.push(SlotInfo {
                cpin,
                present,
                kind,
                atr,
                iccid_or_imsi,
                extra,
            });
        }
        f.expect_done()?;
        Ok(EslotsinfoData { count, slots })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_slots_live() {
        let r = EslotsinfoQuery::decode(
            b"+ESLOTSINFO: 2, \"+CPIN: READY\", \"1\", \"0\", \"3B9F96801FC78031E073FE211B644196510082900047\", \"\", \"8948032552762110827f\", \"+CPIN: EMPTY_EUICC\", \"1\", \"1\", \"3B9F97C00A3FC7828031E073FE211F65D002341512810F50\", \"89033023426200000000025176970828\", \"\"\r\nOK\r\n",
        ).unwrap();
        assert_eq!(r.count, 2);
        assert_eq!(r.slots.len(), 2);
        assert_eq!(r.slots[0].cpin, "+CPIN: READY");
        assert_eq!(r.slots[0].kind, "0");
        assert_eq!(
            r.slots[0].atr,
            "3B9F96801FC78031E073FE211B644196510082900047"
        );
        assert_eq!(r.slots[0].iccid_or_imsi, "");
        assert_eq!(r.slots[0].extra, "8948032552762110827f");
        assert_eq!(r.slots[1].cpin, "+CPIN: EMPTY_EUICC");
        assert_eq!(r.slots[1].kind, "1");
    }

    #[test]
    fn count_above_cap_is_malformed() {
        // A corrupted/hostile modem returning a huge `count` must be
        // rejected before any per-slot allocation runs.
        let body = b"+ESLOTSINFO: 1000000\r\nOK\r\n";
        assert!(matches!(
            EslotsinfoQuery::decode(body),
            Err(DecodeErr::Malformed)
        ));
    }

    #[test]
    fn negative_count_is_malformed() {
        let body = b"+ESLOTSINFO: -1\r\nOK\r\n";
        assert!(matches!(
            EslotsinfoQuery::decode(body),
            Err(DecodeErr::Malformed)
        ));
    }
}
