//! AT+EDRAT — default RAT preference (Mediatek).
//!
//! `+EDRAT: <rat>`. FM350 reports 1 (LTE preferred) at out-of-the-box config.

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, CsvFields};

pub struct EdratQuery;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct EdratInfo {
    pub rat: i32,
}

impl AtCommand for EdratQuery {
    const META: CommandMeta = CommandMeta::new(
        "+EDRAT",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = EdratInfo;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+EDRAT?";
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
        let mut f = CsvFields::new(body_after(input, b"+EDRAT:")?);
        let rat = f.next_i32()?;
        f.expect_done()?;
        Ok(EdratInfo { rat })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lte_preferred() {
        let r = EdratQuery::decode(b"+EDRAT: 1\r\nOK\r\n").unwrap();
        assert_eq!(r.rat, 1);
    }
}
