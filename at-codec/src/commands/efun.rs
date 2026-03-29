//! AT+EFUN — Mediatek mirror of `+CFUN?` functional state.

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, CsvFields};

pub struct EfunQuery;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct EfunInfo {
    pub state: u8,
}

impl AtCommand for EfunQuery {
    const META: CommandMeta = CommandMeta::new(
        "+EFUN",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = EfunInfo;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+EFUN?";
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
        let mut f = CsvFields::new(body_after(input, b"+EFUN:")?);
        let state = f.next_u8()?;
        f.expect_done()?;
        Ok(EfunInfo { state })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_function() {
        let r = EfunQuery::decode(b"+EFUN: 1\r\nOK\r\n").unwrap();
        assert_eq!(r.state, 1);
    }
}
