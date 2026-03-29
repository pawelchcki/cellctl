//! TS 23.040 §9.2.3.12 Validity Period.
//!
//! Default form is *relative* — one octet whose value maps to a duration
//! per §9.2.3.12.1. Absolute (TP-VPF=11 in PDU first octet) is a 7-octet
//! semi-octet timestamp; we accept it on decode but only emit relative.

use alloc::vec::Vec;

use super::PduErr;

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ValidityPeriod {
    /// Relative — encoded value 0..255 maps to a duration per §9.2.3.12.1.
    Relative(u8),
    /// Absolute timestamp (semi-octet swapped, 7 bytes incl. timezone).
    Absolute([u8; 7]),
    None,
}

impl ValidityPeriod {
    /// 4 days — sane default for outbound activations and the like.
    pub const DEFAULT: ValidityPeriod = ValidityPeriod::Relative(167);

    /// Encode as relative VP (1 byte). Returns 0 on `None` and the caller
    /// must NOT include the byte (TP-VPF=00).
    pub fn encode_relative(&self, out: &mut Vec<u8>) -> Result<(), PduErr> {
        match self {
            ValidityPeriod::Relative(v) => {
                out.push(*v);
                Ok(())
            }
            ValidityPeriod::None => Ok(()),
            ValidityPeriod::Absolute(_) => Err(PduErr::OutOfRange),
        }
    }
}

/// Convert a relative VP byte to a duration in minutes.
/// Defined by TS 23.040 §9.2.3.12.1:
///  0..143  → (val + 1) * 5  (5min steps up to 12h)
///  144..167 → 12h + (val - 143) * 30 (30min steps up to 24h)
///  168..196 → (val - 166) * 24 * 60  (1-day steps up to 30 days)
///  197..255 → (val - 192) * 7 * 24 * 60  (1-week steps)
pub fn relative_to_minutes(v: u8) -> u32 {
    match v {
        0..=143 => (v as u32 + 1) * 5,
        144..=167 => 12 * 60 + (v as u32 - 143) * 30,
        168..=196 => (v as u32 - 166) * 24 * 60,
        _ => (v as u32 - 192) * 7 * 24 * 60,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_table_spot_checks() {
        assert_eq!(relative_to_minutes(0), 5);
        assert_eq!(relative_to_minutes(143), 720); // 12h
        assert_eq!(relative_to_minutes(167), 24 * 60); // 24h
        assert_eq!(relative_to_minutes(168), 24 * 60 * 2); // 2d
        assert_eq!(relative_to_minutes(196), 24 * 60 * 30); // 30d
        assert_eq!(relative_to_minutes(197), 7 * 24 * 60 * 5); // 5w
    }

    #[test]
    fn encode_relative_writes_byte() {
        let mut buf: Vec<u8> = Vec::new();
        ValidityPeriod::DEFAULT.encode_relative(&mut buf).unwrap();
        assert_eq!(buf, [167]);
    }
}
