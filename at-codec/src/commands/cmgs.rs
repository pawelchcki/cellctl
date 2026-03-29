//! AT+CMGS — submit a SMS message in PDU mode.
//!
//! Two-phase: send `AT+CMGS=<tpdu_len>` ; modem replies `>` ; host writes
//! the PDU hex (the full PDU bytes, ASCII-hex encoded) followed by `^Z`
//! (0x1A) ; modem replies `+CMGS: <mr>\r\nOK\r\n`.

use alloc::vec::Vec;
use core::time::Duration;

use crate::command::{
    AtCommandTwoPhase, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask,
};
use crate::parser::{body_after, parse_u8};
use crate::pdu::hex_encode;

pub struct CmgsSubmit {
    pub pdu: Vec<u8>,
    pub tpdu_len: usize,
}

#[derive(Debug, Eq, PartialEq)]
pub struct Cmgs {
    pub mr: u8,
}

impl AtCommandTwoPhase for CmgsSubmit {
    const META: CommandMeta = CommandMeta::new(
        "+CMGS",
        Exclusivity::Sequential,
        Duration::from_secs(120),
        None,
        // No precondition gate: the modem itself returns `+CME ERROR`
        // (310 SIM not inserted, 514 SMS service not available, …) when
        // SIM/registration aren't ready. The gate would just mask that
        // with a less specific NotReady before the modem ever sees the
        // request.
        PreconditionMask::NONE,
    );
    type Response = Cmgs;

    fn encode_header(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const PREFIX: &[u8] = b"AT+CMGS=";
        let s = usize_to_decimal(self.tpdu_len);
        let need = PREFIX.len() + s.len();
        if out.len() < need {
            return Err(EncodeErr::BufferTooSmall {
                need,
                have: out.len(),
            });
        }
        out[..PREFIX.len()].copy_from_slice(PREFIX);
        out[PREFIX.len()..need].copy_from_slice(s.as_bytes());
        Ok(need)
    }

    fn body_with_terminator(&self) -> Vec<u8> {
        let hex = hex_encode(&self.pdu);
        let mut out = Vec::with_capacity(hex.len() + 1);
        out.extend_from_slice(hex.as_bytes());
        out.push(0x1A); // ^Z
        out
    }

    fn decode_final(input: &[u8]) -> Result<Cmgs, DecodeErr> {
        let body = body_after(input, b"+CMGS:")?;
        let mr = parse_u8(body)?;
        Ok(Cmgs { mr })
    }
}

fn usize_to_decimal(mut n: usize) -> alloc::string::String {
    use alloc::string::String;
    if n == 0 {
        return String::from("0");
    }
    let mut buf = [0u8; 20];
    let mut i = 20;
    while n > 0 {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
    }
    String::from_utf8(buf[i..].to_vec()).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn encode_header_with_length() {
        let mut buf = [0u8; 32];
        let n = CmgsSubmit {
            pdu: vec![0u8; 23],
            tpdu_len: 23,
        }
        .encode_header(&mut buf)
        .unwrap();
        assert_eq!(&buf[..n], b"AT+CMGS=23");
    }

    #[test]
    fn body_terminates_with_ctrl_z() {
        let s = CmgsSubmit {
            pdu: vec![0x07, 0x91],
            tpdu_len: 2,
        }
        .body_with_terminator();
        assert_eq!(&s[s.len() - 1..], &[0x1A]);
        assert_eq!(&s[..s.len() - 1], b"0791");
    }

    #[test]
    fn decode_mr() {
        let r = CmgsSubmit::decode_final(b"\r\n+CMGS: 17\r\nOK\r\n").unwrap();
        assert_eq!(r.mr, 17);
    }
}
