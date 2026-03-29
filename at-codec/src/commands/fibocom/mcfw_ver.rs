//! AT+GTMCFWVER — modem control firmware version string (Fibocom vendor).
//!
//! `+GTMCFWVER: "<version>"` (e.g. `"81600.0000.00.29.22.35"` on FM350 .22.35).

use alloc::string::{String, ToString};
use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, parse_quoted, CsvFields};

pub struct GtMcfwVer;

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct GtMcfwVerInfo {
    pub version: String,
}

impl AtCommand for GtMcfwVer {
    const META: CommandMeta = CommandMeta::new(
        "+GTMCFWVER",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = GtMcfwVerInfo;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+GTMCFWVER?";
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
        // CsvFields + expect_done so a future firmware that appends
        // extra comma-separated fields fails closed instead of silently
        // landing the trailing bytes inside `version`.
        let mut f = CsvFields::new(body_after(input, b"+GTMCFWVER:")?);
        let version = core::str::from_utf8(parse_quoted(f.required()?))
            .map(|s| s.to_string())
            .map_err(|_| DecodeErr::Malformed)?;
        f.expect_done()?;
        Ok(GtMcfwVerInfo { version })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_response() {
        let r = GtMcfwVer::decode(b"+GTMCFWVER: \"81600.0000.00.29.22.35\"\r\nOK\r\n").unwrap();
        assert_eq!(r.version, "81600.0000.00.29.22.35");
    }

    #[test]
    fn extra_trailing_field_is_malformed() {
        // A future firmware emitting a CSV tail must surface as a
        // decoder error, not a value with embedded quotes/commas.
        assert!(matches!(
            GtMcfwVer::decode(b"+GTMCFWVER: \"81600.0000.00.29.22.35\",extra\r\nOK\r\n"),
            Err(DecodeErr::Malformed)
        ));
    }
}
