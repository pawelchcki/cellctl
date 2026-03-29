//! AT+CMGF — message format select.
//!
//! `0` = PDU mode (the only mode cellctl uses), `1` = text mode (rejected
//! at the higher layer because we want UCS-2 + UDH concat to round-trip
//! losslessly across firmware variants).

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{first_line_with_prefix, trim_ascii};

pub struct CmgfSet {
    pub pdu: bool,
}

impl AtCommand for CmgfSet {
    const META: CommandMeta = CommandMeta::new(
        "+CMGF",
        Exclusivity::Sequential,
        Duration::from_millis(500),
        None,
        PreconditionMask::NONE,
    );
    type Response = ();

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        let s: &[u8] = if self.pdu { b"AT+CMGF=0" } else { b"AT+CMGF=1" };
        if out.len() < s.len() {
            return Err(EncodeErr::BufferTooSmall {
                need: s.len(),
                have: out.len(),
            });
        }
        out[..s.len()].copy_from_slice(s);
        Ok(s.len())
    }

    fn decode(input: &[u8]) -> Result<(), DecodeErr> {
        for line in input.split(|&b| b == b'\n') {
            let line = trim_ascii(line);
            if line.is_empty() || line.starts_with(b"+") {
                continue;
            }
            return Err(DecodeErr::Malformed);
        }
        Ok(())
    }
}

/// `AT+CMGF?` — read current message format. Lets the reconcile path
/// avoid a redundant SET when the modem is already in PDU mode.
pub struct CmgfQuery;

impl AtCommand for CmgfQuery {
    const META: CommandMeta = CommandMeta::new(
        "+CMGF",
        Exclusivity::Concurrent,
        Duration::from_millis(500),
        None,
        PreconditionMask::NONE,
    );
    /// `true` = PDU mode, `false` = text mode.
    type Response = bool;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+CMGF?";
        if out.len() < Q.len() {
            return Err(EncodeErr::BufferTooSmall {
                need: Q.len(),
                have: out.len(),
            });
        }
        out[..Q.len()].copy_from_slice(Q);
        Ok(Q.len())
    }

    fn decode(input: &[u8]) -> Result<bool, DecodeErr> {
        let line = first_line_with_prefix(input, b"+CMGF:").ok_or(DecodeErr::WrongPrefix)?;
        let body = trim_ascii(&line[b"+CMGF:".len()..]);
        match body {
            b"0" => Ok(true),
            b"1" => Ok(false),
            _ => Err(DecodeErr::Malformed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_pdu_mode() {
        let mut buf = [0u8; 16];
        let n = CmgfSet { pdu: true }.encode(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"AT+CMGF=0");
    }

    #[test]
    fn encode_text_mode() {
        let mut buf = [0u8; 16];
        let n = CmgfSet { pdu: false }.encode(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"AT+CMGF=1");
    }

    #[test]
    fn query_decodes_pdu() {
        assert!(CmgfQuery::decode(b"+CMGF: 0\r\nOK\r\n").unwrap());
    }

    #[test]
    fn query_decodes_text() {
        assert!(!CmgfQuery::decode(b"+CMGF: 1\r\nOK\r\n").unwrap());
    }

    #[test]
    fn query_rejects_unknown_value() {
        assert!(matches!(
            CmgfQuery::decode(b"+CMGF: 9\r\nOK\r\n"),
            Err(DecodeErr::Malformed)
        ));
    }

    #[test]
    fn query_rejects_missing_prefix() {
        assert!(matches!(
            CmgfQuery::decode(b"OK\r\n"),
            Err(DecodeErr::WrongPrefix)
        ));
    }
}
