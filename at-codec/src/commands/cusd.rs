//! AT+CUSD — USSD round-trip.
//!
//! v1 sends only PDU-style GSM-7 packed octets (DCS=15) regardless of
//! input character set; the response is delivered as `+CUSD: <m>,<resp>,<dcs>`
//! either inline or via a URC. Decoding the response is the URC handler's
//! job; this module only encodes the request.

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::trim_ascii;
use crate::pdu::{gsm7, hex_encode};

pub struct CusdSet<'a> {
    /// `0` disable result presentation, `1` enable, `2` cancel session.
    pub n: u8,
    pub code: &'a str,
    /// 15 = unspecified per-language CB DCS, the safe default.
    pub dcs: u8,
}

impl<'a> AtCommand for CusdSet<'a> {
    const META: CommandMeta = CommandMeta::new(
        "+CUSD",
        Exclusivity::Sequential,
        Duration::from_secs(60),
        None,
        PreconditionMask::NONE,
    );
    type Response = ();

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        if self.n > 2 {
            return Err(EncodeErr::BadArgument);
        }
        let (packed, _septets) = gsm7::encode(self.code, 0).map_err(|_| EncodeErr::BadArgument)?;
        let hex = hex_encode(&packed);
        // `AT+CUSD=N,"HEX",DCS`
        let dcs_str = u8_to_decimal(self.dcs);
        const PREFIX: &[u8] = b"AT+CUSD=";
        let need = PREFIX.len() + 1 + 1 + 1 + hex.len() + 1 + 1 + dcs_str.len();
        if out.len() < need {
            return Err(EncodeErr::BufferTooSmall {
                need,
                have: out.len(),
            });
        }
        let mut i = 0;
        out[i..i + PREFIX.len()].copy_from_slice(PREFIX);
        i += PREFIX.len();
        out[i] = b'0' + self.n;
        i += 1;
        out[i] = b',';
        i += 1;
        out[i] = b'"';
        i += 1;
        out[i..i + hex.len()].copy_from_slice(hex.as_bytes());
        i += hex.len();
        out[i] = b'"';
        i += 1;
        out[i] = b',';
        i += 1;
        out[i..i + dcs_str.len()].copy_from_slice(dcs_str.as_bytes());
        i += dcs_str.len();
        Ok(i)
    }

    fn decode(input: &[u8]) -> Result<(), DecodeErr> {
        // The actual response payload arrives via the +CUSD URC handler;
        // here we just tolerate URC interleaving on the OK path.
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

fn u8_to_decimal(n: u8) -> alloc::string::String {
    use alloc::string::String;
    if n == 0 {
        return String::from("0");
    }
    let mut buf = [0u8; 3];
    let mut i = 3;
    let mut v = n;
    while v > 0 {
        i -= 1;
        buf[i] = b'0' + v % 10;
        v /= 10;
    }
    String::from_utf8(buf[i..].to_vec()).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_simple_request() {
        let mut buf = [0u8; 64];
        let n = CusdSet {
            n: 1,
            code: "*100#",
            dcs: 15,
        }
        .encode(&mut buf)
        .unwrap();
        // *100# encodes to 5 septets packed into 5 bytes (5*7=35 bits → 5 bytes)
        let s = core::str::from_utf8(&buf[..n]).unwrap();
        assert!(s.starts_with("AT+CUSD=1,\""));
        assert!(s.ends_with("\",15"));
    }

    #[test]
    fn rejects_bad_n() {
        let mut buf = [0u8; 64];
        assert!(matches!(
            CusdSet {
                n: 3,
                code: "*1#",
                dcs: 15
            }
            .encode(&mut buf),
            Err(EncodeErr::BadArgument)
        ));
    }
}
