//! AT+GTPCBVERSET — PCB revision string (Fibocom vendor).
//!
//! `+GTPCBVERSET: "<rev>"` (e.g. `"V1.0.6"` on FM350-GL).

use alloc::string::{String, ToString};
use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, parse_quoted, CsvFields};

pub struct GtPcbVerSet;

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct GtPcbVerSetInfo {
    pub rev: String,
}

impl AtCommand for GtPcbVerSet {
    const META: CommandMeta = CommandMeta::new(
        "+GTPCBVERSET",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = GtPcbVerSetInfo;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+GTPCBVERSET?";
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
        // CsvFields + expect_done so a future firmware that turns the
        // single quoted field into a CSV tail (`"V1.0.6",<extra>`)
        // surfaces as `Malformed` instead of leaking the trailing bytes
        // into `rev`.
        let mut f = CsvFields::new(body_after(input, b"+GTPCBVERSET:")?);
        let rev = core::str::from_utf8(parse_quoted(f.required()?))
            .map(|s| s.to_string())
            .map_err(|_| DecodeErr::Malformed)?;
        f.expect_done()?;
        Ok(GtPcbVerSetInfo { rev })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_response() {
        let r = GtPcbVerSet::decode(b"+GTPCBVERSET: \"V1.0.6\"\r\nOK\r\n").unwrap();
        assert_eq!(r.rev, "V1.0.6");
    }

    #[test]
    fn extra_trailing_field_is_malformed() {
        assert!(matches!(
            GtPcbVerSet::decode(b"+GTPCBVERSET: \"V1.0.6\",extra\r\nOK\r\n"),
            Err(DecodeErr::Malformed)
        ));
    }
}
