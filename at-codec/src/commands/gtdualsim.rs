//! AT+GTDUALSIM — FM350-specific dual-SIM slot select.
//!
//! `AT+GTDUALSIM=<slot>` picks which physical slot is active:
//!   - 0 = SUB1 (physical SIM tray)
//!   - 1 = SUB2 (typically the eUICC)
//!
//! The bringup recipe falls back to slot 0 when `+CPIN?` returns
//! `EMPTY_EUICC` — this is the recovery path the shell script encodes.

use core::time::Duration;

use crate::command::{
    AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask, ScheduleHint,
};
use crate::parser::{first_line_with_prefix, parse_u8, trim_ascii};

/// Active SIM slot on a dual-SIM modem. The two valid values are encoded as
/// integers on the wire (0 = SUB1, 1 = SUB2); use this enum at the API
/// surface so unrepresentable slot numbers can't reach `encode`.
///
/// Naming follows Fibocom's datasheet: SUB1 is the physical SIM tray,
/// SUB2 is typically the eUICC.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum SimSlot {
    Sub1,
    Sub2,
}

impl SimSlot {
    pub const fn as_u8(self) -> u8 {
        match self {
            SimSlot::Sub1 => 0,
            SimSlot::Sub2 => 1,
        }
    }

    pub const fn from_u8(n: u8) -> Option<SimSlot> {
        match n {
            0 => Some(SimSlot::Sub1),
            1 => Some(SimSlot::Sub2),
            _ => None,
        }
    }
}

/// Setter form. Disruptive: switching the active slot causes the modem to
/// re-initialise the SIM stack, which can take seconds and stalls AT.
pub struct GtdualsimSet {
    pub slot: SimSlot,
}

impl AtCommand for GtdualsimSet {
    const META: CommandMeta = CommandMeta::new(
        "+GTDUALSIM",
        Exclusivity::Disruptive,
        Duration::from_secs(2),
        None,
        PreconditionMask::NONE,
    );
    type Response = ();

    fn schedule(&self) -> ScheduleHint {
        ScheduleHint::Inherit
    }

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        let prefix = b"AT+GTDUALSIM=";
        let need = prefix.len() + 1;
        if out.len() < need {
            return Err(EncodeErr::BufferTooSmall {
                need,
                have: out.len(),
            });
        }
        out[..prefix.len()].copy_from_slice(prefix);
        out[prefix.len()] = b'0' + self.slot.as_u8();
        Ok(need)
    }

    fn decode(_: &[u8]) -> Result<(), DecodeErr> {
        Ok(())
    }
}

/// Query form. `+GTDUALSIM: <slot>`.
pub struct GtdualsimQuery;

impl AtCommand for GtdualsimQuery {
    const META: CommandMeta = CommandMeta::new(
        "+GTDUALSIM",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = SimSlot;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+GTDUALSIM?";
        if out.len() < Q.len() {
            return Err(EncodeErr::BufferTooSmall {
                need: Q.len(),
                have: out.len(),
            });
        }
        out[..Q.len()].copy_from_slice(Q);
        Ok(Q.len())
    }

    fn decode(input: &[u8]) -> Result<SimSlot, DecodeErr> {
        let line = first_line_with_prefix(input, b"+GTDUALSIM:").ok_or(DecodeErr::WrongPrefix)?;
        let body = trim_ascii(&line[b"+GTDUALSIM:".len()..]);
        // Some firmwares pad with a trailing `,<status>`; take the first
        // numeric field only.
        let head = match body.iter().position(|&b| b == b',') {
            Some(c) => &body[..c],
            None => body,
        };
        let n = parse_u8(trim_ascii(head))?;
        SimSlot::from_u8(n).ok_or(DecodeErr::Malformed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_set() {
        let mut buf = [0u8; 16];
        let n = GtdualsimSet {
            slot: SimSlot::Sub1,
        }
        .encode(&mut buf)
        .unwrap();
        assert_eq!(&buf[..n], b"AT+GTDUALSIM=0");
        let n = GtdualsimSet {
            slot: SimSlot::Sub2,
        }
        .encode(&mut buf)
        .unwrap();
        assert_eq!(&buf[..n], b"AT+GTDUALSIM=1");
    }

    #[test]
    fn set_is_disruptive() {
        // Slot switch reinitialises the SIM stack — must trigger reprobe.
        assert!(matches!(
            <GtdualsimSet as AtCommand>::META.exclusivity(),
            Exclusivity::Disruptive
        ));
    }

    #[test]
    fn encode_query() {
        let mut buf = [0u8; 16];
        let n = GtdualsimQuery.encode(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"AT+GTDUALSIM?");
    }

    #[test]
    fn decode_query() {
        assert_eq!(
            GtdualsimQuery::decode(b"+GTDUALSIM: 0\r\nOK\r\n").unwrap(),
            SimSlot::Sub1,
        );
        assert_eq!(
            GtdualsimQuery::decode(b"+GTDUALSIM: 1,1\r\nOK\r\n").unwrap(),
            SimSlot::Sub2,
        );
    }

    #[test]
    fn decode_unknown_slot_is_malformed() {
        assert!(matches!(
            GtdualsimQuery::decode(b"+GTDUALSIM: 7\r\nOK\r\n"),
            Err(DecodeErr::Malformed)
        ));
    }

    #[test]
    fn decode_missing_prefix() {
        assert!(matches!(
            GtdualsimQuery::decode(b"OK\r\n"),
            Err(DecodeErr::WrongPrefix)
        ));
    }
}
