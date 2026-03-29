//! AT+CMGD — delete one or many stored messages.

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::trim_ascii;

pub struct CmgdSet {
    pub index: u16,
    /// `None` deletes only `index`. `Some(0)` deletes only `index` (modem
    /// default). `Some(1)` deletes all read messages, `Some(2)` adds
    /// already-sent stored messages, `Some(3)` adds unsent, `Some(4)`
    /// deletes everything.
    pub flag: Option<u8>,
}

impl AtCommand for CmgdSet {
    const META: CommandMeta = CommandMeta::new(
        "+CMGD",
        Exclusivity::Sequential,
        Duration::from_secs(5),
        None,
        PreconditionMask::NONE,
    );
    type Response = ();

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const PREFIX: &[u8] = b"AT+CMGD=";
        let idx = u16_to_decimal(self.index);
        let mut need = PREFIX.len() + idx.len();
        if let Some(f) = self.flag {
            if f > 4 {
                return Err(EncodeErr::BadArgument);
            }
            need += 2; // ',' + 1 digit
        }
        if out.len() < need {
            return Err(EncodeErr::BufferTooSmall {
                need,
                have: out.len(),
            });
        }
        let mut i = 0;
        out[i..i + PREFIX.len()].copy_from_slice(PREFIX);
        i += PREFIX.len();
        out[i..i + idx.len()].copy_from_slice(idx.as_bytes());
        i += idx.len();
        if let Some(f) = self.flag {
            out[i] = b',';
            out[i + 1] = b'0' + f;
            i += 2;
        }
        Ok(i)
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
    fn encode_index_only() {
        let mut buf = [0u8; 16];
        let n = CmgdSet {
            index: 5,
            flag: None,
        }
        .encode(&mut buf)
        .unwrap();
        assert_eq!(&buf[..n], b"AT+CMGD=5");
    }

    #[test]
    fn encode_with_flag() {
        let mut buf = [0u8; 16];
        let n = CmgdSet {
            index: 0,
            flag: Some(4),
        }
        .encode(&mut buf)
        .unwrap();
        assert_eq!(&buf[..n], b"AT+CMGD=0,4");
    }

    #[test]
    fn flag_out_of_range_rejected() {
        let mut buf = [0u8; 16];
        assert!(matches!(
            CmgdSet {
                index: 1,
                flag: Some(5)
            }
            .encode(&mut buf),
            Err(EncodeErr::BadArgument)
        ));
    }
}
