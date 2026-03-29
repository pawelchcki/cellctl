//! AT+EHSM — high-speed mode (Mediatek). `+EHSM: <mode>`.

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, CsvFields};

pub struct EhsmQuery;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct EhsmInfo {
    pub mode: i32,
}

impl AtCommand for EhsmQuery {
    const META: CommandMeta = CommandMeta::new(
        "+EHSM",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = EhsmInfo;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+EHSM?";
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
        let mut f = CsvFields::new(body_after(input, b"+EHSM:")?);
        let mode = f.next_i32()?;
        f.expect_done()?;
        Ok(EhsmInfo { mode })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_three() {
        let r = EhsmQuery::decode(b"+EHSM: 3\r\nOK\r\n").unwrap();
        assert_eq!(r.mode, 3);
    }
}
