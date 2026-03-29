//! AT+CMGL — list messages by status. PDU mode.
//!
//! Wire response (TS 27.005 §3.4.2):
//! ```text
//! +CMGL: <index>,<stat>,<alpha>,<length>\r\n
//! <PDU-hex>\r\n
//! +CMGL: ...\r\n
//! <PDU-hex>\r\n
//! OK\r\n
//! ```
//! `alpha` (the originator alpha-tag) is always empty in PDU mode and is
//! tolerated empty here. We return `(index, stat, raw PDU bytes)` and let
//! the caller hand off to `crate::pdu`.

use alloc::vec::Vec;
use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{trim_ascii, CsvFields};
use crate::pdu::hex_decode;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CmglEntry {
    pub index: u16,
    pub stat: u8,
    pub pdu: Vec<u8>,
}

pub struct CmglSet {
    /// 0 REC UNREAD, 1 REC READ, 2 STO UNSENT, 3 STO SENT, 4 ALL.
    pub status: u8,
}

impl AtCommand for CmglSet {
    const META: CommandMeta = CommandMeta::new(
        "+CMGL",
        Exclusivity::Sequential,
        Duration::from_secs(5),
        None,
        PreconditionMask::NONE,
    );
    type Response = Vec<CmglEntry>;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        // "AT+CMGL=" + 1 digit (status is 0..=4).
        const PREFIX: &[u8] = b"AT+CMGL=";
        if self.status > 4 {
            return Err(EncodeErr::BadArgument);
        }
        let need = PREFIX.len() + 1;
        if out.len() < need {
            return Err(EncodeErr::BufferTooSmall {
                need,
                have: out.len(),
            });
        }
        out[..PREFIX.len()].copy_from_slice(PREFIX);
        out[PREFIX.len()] = b'0' + self.status;
        Ok(need)
    }

    fn decode(input: &[u8]) -> Result<Self::Response, DecodeErr> {
        let mut out = Vec::new();
        let mut lines = input.split(|&b| b == b'\n').peekable();
        while let Some(raw) = lines.next() {
            let line = trim_ascii(raw);
            if !line.starts_with(b"+CMGL:") {
                continue;
            }
            let body = trim_ascii(&line[b"+CMGL:".len()..]);
            let mut f = CsvFields::new(body);
            let idx_raw = f.required()?;
            let idx = parse_u16(idx_raw)?;
            let stat = f.next_u8()?;
            let _alpha = f.optional(); // ignored in PDU mode
            let _length = f.optional();
            // Next non-empty line is the PDU hex.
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
            let bytes = hex_decode(pdu_line).map_err(|_| DecodeErr::Malformed)?;
            out.push(CmglEntry {
                index: idx,
                stat,
                pdu: bytes,
            });
        }
        Ok(out)
    }
}

fn parse_u16(s: &[u8]) -> Result<u16, DecodeErr> {
    crate::parser::parse_u16(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_inbox_decodes_to_empty_vec() {
        assert!(CmglSet::decode(b"\r\nOK\r\n").unwrap().is_empty());
    }

    #[test]
    fn decode_one_entry() {
        // Synthetic: index 3, stat 0 (UNREAD), alpha empty, length 12,
        // PDU "0011AA" — non-real but exercises the parser.
        let buf = b"\r\n+CMGL: 3,0,,12\r\n0011AA\r\nOK\r\n";
        let v = CmglSet::decode(buf).unwrap();
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].index, 3);
        assert_eq!(v[0].stat, 0);
        assert_eq!(v[0].pdu, [0x00, 0x11, 0xAA]);
    }

    #[test]
    fn encode_status_byte() {
        let mut buf = [0u8; 16];
        let n = CmglSet { status: 4 }.encode(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"AT+CMGL=4");
    }

    #[test]
    fn encode_rejects_out_of_range_status() {
        let mut buf = [0u8; 16];
        assert!(matches!(
            CmglSet { status: 5 }.encode(&mut buf),
            Err(EncodeErr::BadArgument)
        ));
    }
}
