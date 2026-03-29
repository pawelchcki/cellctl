//! AT+EPBSEH — phonebook serving-engine hex blobs (Mediatek vendor).
//!
//! Live response: 4 quoted hex strings.
//!   `+EPBSEH: "<seq_a>","<seq_b>","<blob_a>","<blob_b>"`
//! We surface them verbatim since their decoding is vendor-internal.

use alloc::string::{String, ToString};
use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, parse_quoted, CsvFields};

pub struct EpbsehQuery;

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct EpbsehInfo {
    pub seq_a: String,
    pub seq_b: String,
    pub blob_a: String,
    pub blob_b: String,
}

fn quoted_string(field: &[u8]) -> Result<String, DecodeErr> {
    core::str::from_utf8(parse_quoted(field))
        .map(|s| s.to_string())
        .map_err(|_| DecodeErr::Malformed)
}

impl AtCommand for EpbsehQuery {
    const META: CommandMeta = CommandMeta::new(
        "+EPBSEH",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = EpbsehInfo;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+EPBSEH?";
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
        let mut f = CsvFields::new(body_after(input, b"+EPBSEH:")?);
        let seq_a = quoted_string(f.required()?)?;
        let seq_b = quoted_string(f.required()?)?;
        let blob_a = quoted_string(f.required()?)?;
        let blob_b = quoted_string(f.required()?)?;
        f.expect_done()?;
        Ok(EpbsehInfo {
            seq_a,
            seq_b,
            blob_a,
            blob_b,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_response() {
        let r = EpbsehQuery::decode(
            b"+EPBSEH: \"0000009a\",\"0000009b\",\"BB0F38DF0000A7E20000004200000000\",\"290800D7000081A00000704200000000\"\r\nOK\r\n",
        ).unwrap();
        assert_eq!(r.seq_a, "0000009a");
        assert_eq!(r.seq_b, "0000009b");
        assert_eq!(r.blob_a, "BB0F38DF0000A7E20000004200000000");
        assert_eq!(r.blob_b, "290800D7000081A00000704200000000");
    }
}
