//! AT+ESPN — Service Provider Name (Mediatek read of EF_SPN).
//!
//! Live response: `+ESPN: 72616E6765FFFFFFFFFFFFFFFFFFFF00` — the raw EF_SPN
//! hex bytes including the leading display-condition byte. We surface the
//! ASCII hex verbatim; callers that want the operator name can take the
//! tail-trimmed bytes and decode themselves (split is non-trivial because
//! the SIM uses a leading display-condition byte, GSM-7 / UCS-2 encoding,
//! and `0xFF` padding).

use alloc::string::{String, ToString};
use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::body_after;

pub struct EspnQuery;

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct EspnInfo {
    pub raw_hex: String,
}

impl AtCommand for EspnQuery {
    const META: CommandMeta = CommandMeta::new(
        "+ESPN",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = EspnInfo;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+ESPN?";
        if out.len() < Q.len() {
            return Err(EncodeErr::BufferTooSmall {
                need: Q.len(),
                have: out.len(),
            });
        }
        out[..Q.len()].copy_from_slice(Q);
        Ok(Q.len())
    }

    fn decode(input: &[u8]) -> Result<Self::Response, DecodeErr> {
        let body = body_after(input, b"+ESPN:")?;
        let raw_hex = core::str::from_utf8(body)
            .map(|s| s.to_string())
            .map_err(|_| DecodeErr::Malformed)?;
        Ok(EspnInfo { raw_hex })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_response() {
        let r = EspnQuery::decode(b"+ESPN: 72616E6765FFFFFFFFFFFFFFFFFFFF00\r\nOK\r\n").unwrap();
        assert_eq!(r.raw_hex, "72616E6765FFFFFFFFFFFFFFFFFFFF00");
    }
}
