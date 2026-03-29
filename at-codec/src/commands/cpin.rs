//! AT+CPIN — SIM PIN/PUK status.
//!
//! Per 3GPP TS 27.007 §8.3, `+CPIN: <code>` reports SIM lock state. The
//! shell bringup script also relies on the FM350-specific `EMPTY_EUICC`
//! reply, returned when no eSIM profile is active and the modem has been
//! told to use the eUICC slot — that's the trigger for the SUB1 fallback.

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{first_line_with_prefix, trim_ascii};

pub struct CpinQuery;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
#[non_exhaustive]
pub enum CpinStatus {
    /// No PIN required; SIM is usable.
    Ready,
    /// SIM PIN required.
    SimPin,
    /// SIM PUK required.
    SimPuk,
    /// PIN2 / PUK2 lock — not the typical bringup branch but distinct
    /// enough we surface it instead of collapsing into `Other`.
    SimPin2,
    SimPuk2,
    /// FM350-specific: the eUICC slot is selected but holds no active
    /// profile. The bringup recipe responds by toggling `+GTDUALSIM=0` to
    /// fall back to the physical SIM.
    EmptyEuicc,
    /// No SIM detected.
    NotInserted,
    /// PH-SIM / PH-NET / corporate / vendor-specific lock — not actionable
    /// from cellctl, but distinct from `Ready` so the orchestrator can
    /// refuse rather than retry.
    Other,
}

impl AtCommand for CpinQuery {
    const META: CommandMeta = CommandMeta::new(
        "+CPIN",
        Exclusivity::Concurrent,
        Duration::from_secs(2),
        None,
        PreconditionMask::NONE,
    );
    type Response = CpinStatus;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+CPIN?";
        if out.len() < Q.len() {
            return Err(EncodeErr::BufferTooSmall {
                need: Q.len(),
                have: out.len(),
            });
        }
        out[..Q.len()].copy_from_slice(Q);
        Ok(Q.len())
    }

    fn decode(input: &[u8]) -> Result<CpinStatus, DecodeErr> {
        let line = first_line_with_prefix(input, b"+CPIN:").ok_or(DecodeErr::WrongPrefix)?;
        let body = trim_ascii(&line[b"+CPIN:".len()..]);
        Ok(match body {
            b"READY" => CpinStatus::Ready,
            b"SIM PIN" => CpinStatus::SimPin,
            b"SIM PUK" => CpinStatus::SimPuk,
            b"SIM PIN2" => CpinStatus::SimPin2,
            b"SIM PUK2" => CpinStatus::SimPuk2,
            b"EMPTY_EUICC" => CpinStatus::EmptyEuicc,
            b"NOT INSERTED" | b"SIM NOT INSERTED" => CpinStatus::NotInserted,
            _ => CpinStatus::Other,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_query() {
        let mut buf = [0u8; 16];
        let n = CpinQuery.encode(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"AT+CPIN?");
    }

    #[test]
    fn decode_ready() {
        assert_eq!(
            CpinQuery::decode(b"+CPIN: READY\r\nOK\r\n").unwrap(),
            CpinStatus::Ready
        );
    }

    #[test]
    fn decode_empty_euicc() {
        assert_eq!(
            CpinQuery::decode(b"+CPIN: EMPTY_EUICC\r\nOK\r\n").unwrap(),
            CpinStatus::EmptyEuicc
        );
    }

    #[test]
    fn decode_locked_branches() {
        assert_eq!(
            CpinQuery::decode(b"+CPIN: SIM PIN\r\n").unwrap(),
            CpinStatus::SimPin
        );
        assert_eq!(
            CpinQuery::decode(b"+CPIN: SIM PUK\r\n").unwrap(),
            CpinStatus::SimPuk
        );
    }

    #[test]
    fn decode_not_inserted_variants() {
        assert_eq!(
            CpinQuery::decode(b"+CPIN: NOT INSERTED\r\n").unwrap(),
            CpinStatus::NotInserted
        );
        assert_eq!(
            CpinQuery::decode(b"+CPIN: SIM NOT INSERTED\r\n").unwrap(),
            CpinStatus::NotInserted
        );
    }

    #[test]
    fn decode_unknown_falls_back_to_other() {
        assert_eq!(
            CpinQuery::decode(b"+CPIN: PH-NET PIN\r\n").unwrap(),
            CpinStatus::Other
        );
    }

    #[test]
    fn decode_missing_prefix() {
        assert!(matches!(
            CpinQuery::decode(b"OK\r\n"),
            Err(DecodeErr::WrongPrefix)
        ));
    }
}
