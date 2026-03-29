//! AT+CMGR=<index> — read one stored message in PDU mode.
//!
//! Wire response:
//! ```text
//! +CMGR: <stat>,<alpha>,<length>\r\n
//! <PDU-hex>\r\n
//! OK\r\n
//! ```

use alloc::vec::Vec;
use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{trim_ascii, CsvFields};
use crate::pdu::hex_decode;

pub struct CmgrRead {
    pub index: u16,
}

pub struct CmgrResponse {
    pub stat: u8,
    pub pdu: Vec<u8>,
}

impl AtCommand for CmgrRead {
    const META: CommandMeta = CommandMeta::new(
        "+CMGR",
        Exclusivity::Sequential,
        Duration::from_secs(2),
        None,
        PreconditionMask::NONE,
    );
    type Response = CmgrResponse;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const PREFIX: &[u8] = b"AT+CMGR=";
        let s = u16_to_decimal(self.index);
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

    fn decode(input: &[u8]) -> Result<Self::Response, DecodeErr> {
        let mut lines = input.split(|&b| b == b'\n');
        loop {
            let raw = lines.next().ok_or(DecodeErr::WrongPrefix)?;
            let line = trim_ascii(raw);
            if !line.starts_with(b"+CMGR:") {
                continue;
            }
            let body = trim_ascii(&line[b"+CMGR:".len()..]);
            let mut f = CsvFields::new(body);
            let stat = f.next_u8()?;
            let _alpha = f.optional();
            let _length = f.optional();
            let pdu_line = loop {
                match lines.next() {
                    Some(l) => {
                        let l = trim_ascii(l);
                        if !l.is_empty() {
                            break l;
                        }
                    }
                    None => return Err(DecodeErr::Malformed),
                }
            };
            let pdu = hex_decode(pdu_line).map_err(|_| DecodeErr::Malformed)?;
            return Ok(CmgrResponse { stat, pdu });
        }
    }
}

fn u16_to_decimal(n: u16) -> alloc::string::String {
    use alloc::string::String;
    if n == 0 {
        return String::from("0");
    }
    let mut buf = [0u8; 5];
    let mut i = 5;
    let mut v = n;
    while v > 0 {
        i -= 1;
        buf[i] = b'0' + (v % 10) as u8;
        v /= 10;
    }
    String::from_utf8(buf[i..].to_vec()).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_index() {
        let mut buf = [0u8; 16];
        let n = CmgrRead { index: 42 }.encode(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"AT+CMGR=42");
    }

    #[test]
    fn decode_stat_and_pdu() {
        let buf = b"\r\n+CMGR: 1,,12\r\n0011AA\r\nOK\r\n";
        let r = CmgrRead::decode(buf).unwrap();
        assert_eq!(r.stat, 1);
        assert_eq!(r.pdu, [0x00, 0x11, 0xAA]);
    }
}
