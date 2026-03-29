//! AT+ECELL — `+ECELLMEAS` URC verbosity setting (Mediatek).
//!
//! `+ECELL: <verbosity>` (0..4). Read-only here; the `=N` set form is what
//! flips the URC verbosity that other tooling consumes.

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, CsvFields};

pub struct EcellQuery;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct EcellInfo {
    pub verbosity: u8,
}

impl AtCommand for EcellQuery {
    const META: CommandMeta = CommandMeta::new(
        "+ECELL",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = EcellInfo;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+ECELL?";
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
        let mut f = CsvFields::new(body_after(input, b"+ECELL:")?);
        let verbosity = f.next_u8()?;
        f.expect_done()?;
        Ok(EcellInfo { verbosity })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verbosity_four() {
        let r = EcellQuery::decode(b"+ECELL: 4\r\nOK\r\n").unwrap();
        assert_eq!(r.verbosity, 4);
    }
}
