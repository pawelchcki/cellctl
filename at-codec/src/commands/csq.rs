//! AT+CSQ — basic signal quality (rssi, ber).

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{first_line_with_prefix, parse_u8, trim_ascii};

pub struct Csq;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct SignalQuality {
    pub rssi: u8,
    pub ber: u8,
}

impl AtCommand for Csq {
    const META: CommandMeta = CommandMeta::new(
        "+CSQ",
        Exclusivity::Concurrent,
        Duration::from_millis(500),
        None,
        PreconditionMask::NONE,
    );
    type Response = SignalQuality;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+CSQ";
        if out.len() < Q.len() {
            return Err(EncodeErr::BufferTooSmall {
                need: Q.len(),
                have: out.len(),
            });
        }
        out[..Q.len()].copy_from_slice(Q);
        Ok(Q.len())
    }

    fn decode(input: &[u8]) -> Result<SignalQuality, DecodeErr> {
        let line = first_line_with_prefix(input, b"+CSQ:").ok_or(DecodeErr::WrongPrefix)?;
        let rest = trim_ascii(&line[b"+CSQ:".len()..]);
        let mut parts = rest.split(|&b| b == b',');
        let rssi = parts.next().ok_or(DecodeErr::Malformed)?;
        let ber = parts.next().ok_or(DecodeErr::Malformed)?;
        if parts.next().is_some() {
            return Err(DecodeErr::Malformed);
        }
        Ok(SignalQuality {
            rssi: parse_u8(rssi)?,
            ber: parse_u8(ber)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_csq() {
        let mut buf = [0u8; 16];
        let n = Csq.encode(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"AT+CSQ");
    }

    #[test]
    fn decode_csq() {
        let r = Csq::decode(b"+CSQ: 23,99\r\nOK\r\n").unwrap();
        assert_eq!(r, SignalQuality { rssi: 23, ber: 99 });
    }

    #[test]
    fn decode_csq_with_leading_crlf() {
        let r = Csq::decode(b"\r\n+CSQ: 5,7\r\n").unwrap();
        assert_eq!(r, SignalQuality { rssi: 5, ber: 7 });
    }

    #[test]
    fn decode_csq_boundary_values() {
        // 99,99 is the 3GPP "unknown / not detectable" sentinel.
        assert_eq!(
            Csq::decode(b"+CSQ: 99,99\r\n").unwrap(),
            SignalQuality { rssi: 99, ber: 99 }
        );
        assert_eq!(
            Csq::decode(b"+CSQ: 0,0\r\n").unwrap(),
            SignalQuality { rssi: 0, ber: 0 }
        );
        assert_eq!(
            Csq::decode(b"+CSQ: 31,7\r\n").unwrap(),
            SignalQuality { rssi: 31, ber: 7 }
        );
    }

    #[test]
    fn decode_csq_rejects_malformed() {
        assert!(matches!(
            Csq::decode(b"+CSQ: 23\r\n"),
            Err(DecodeErr::Malformed)
        ));
        assert!(matches!(
            Csq::decode(b"+CSQ: 1,2,3\r\n"),
            Err(DecodeErr::Malformed)
        ));
        assert!(matches!(
            Csq::decode(b"+CSQ: 23,xx\r\n"),
            Err(DecodeErr::BadNumber)
        ));
        assert!(matches!(
            Csq::decode(b"OK\r\n"),
            Err(DecodeErr::WrongPrefix)
        ));
    }
}
