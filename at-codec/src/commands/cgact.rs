//! AT+CGACT — PDP context activation state.
//!
//! `+CGACT: <cid>,<state>` — one line per context.

use core::time::Duration;

use alloc::vec::Vec;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{trim_ascii, CsvFields};

pub struct CgactQuery;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct CgactRow {
    pub cid: u8,
    pub state: u8,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Serialize)]
pub struct CgactInfo {
    pub rows: Vec<CgactRow>,
}

impl CgactInfo {
    pub fn state_for(&self, cid: u8) -> Option<u8> {
        self.rows.iter().find(|r| r.cid == cid).map(|r| r.state)
    }
}

impl AtCommand for CgactQuery {
    const META: CommandMeta = CommandMeta::new(
        "+CGACT",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = CgactInfo;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+CGACT?";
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
        let mut rows: Vec<CgactRow> = Vec::new();
        let mut saw_unknown_line = false;
        for raw in input.split(|&b| b == b'\n') {
            let line = trim_ascii(raw);
            if line.is_empty() || line == b"OK" {
                continue;
            }
            let body = match line.strip_prefix(b"+CGACT:") {
                Some(b) => trim_ascii(b),
                None => {
                    // Unrelated URC lines (`+CESQ:`, `+CGEV:`, vendor
                    // notifications) interleave on the FM350. Treat any
                    // other `+`-prefixed line as a URC and skip without
                    // poisoning the "no rows" decision; flag only truly
                    // out-of-band lines so a malformed response still
                    // surfaces.
                    if !line.starts_with(b"+") {
                        saw_unknown_line = true;
                    }
                    continue;
                }
            };
            let mut f = CsvFields::new(body);
            let cid = f.next_u8()?;
            let state = f.next_u8()?;
            // Take the first occurrence of each CID; some firmwares emit
            // duplicate rows during transient state changes and `state_for`
            // would silently pick whichever came first regardless.
            if !rows.iter().any(|r| r.cid == cid) {
                rows.push(CgactRow { cid, state });
            }
        }
        // A bare `OK` (no `+CGACT:` rows, no other content) is a real modem
        // state — "no PDP contexts are currently active" — and the FM350
        // emits exactly this on a fresh boot. But if we see *other* content
        // and no `+CGACT:` line, the response shape is wrong and the caller
        // should treat the whole tick as a real failure rather than as
        // "PDP list empty".
        if rows.is_empty() && saw_unknown_line {
            return Err(DecodeErr::WrongPrefix);
        }
        Ok(CgactInfo { rows })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multi_row() {
        let r = CgactQuery::decode(b"+CGACT: 1,1\r\n+CGACT: 2,0\r\nOK\r\n").unwrap();
        assert_eq!(r.state_for(1), Some(1));
        assert_eq!(r.state_for(2), Some(0));
        assert_eq!(r.state_for(3), None);
    }

    #[test]
    fn no_rows_is_empty_ok() {
        // FM350 emits a bare `OK` when no PDPs are active; treat as
        // empty rather than a parse failure so callers don't have to
        // special-case `Err(WrongPrefix)` as "no contexts".
        let r = CgactQuery::decode(b"OK\r\n").unwrap();
        assert!(r.rows.is_empty());
        assert_eq!(r.state_for(1), None);
    }

    #[test]
    fn unknown_content_without_cgact_is_wrong_prefix() {
        // Truly out-of-band content (no `+`-prefix) is still a hard
        // error — the caller can't infer "no contexts active" from it.
        assert!(matches!(
            CgactQuery::decode(b"GARBAGE_LINE\r\nOK\r\n"),
            Err(DecodeErr::WrongPrefix)
        ));
    }

    #[test]
    fn unrelated_urc_alongside_ok_is_empty_rows() {
        // FM350 emits +CESQ URCs spontaneously — a CGACT? response that
        // contains only an unrelated URC and OK still means "no PDP
        // contexts active", not "malformed". Don't poison the decode.
        let r = CgactQuery::decode(b"+CESQ: 99,99,255,255,255,69\r\nOK\r\n").unwrap();
        assert!(r.rows.is_empty());
    }

    #[test]
    fn duplicate_cids_take_first() {
        let r = CgactQuery::decode(b"+CGACT: 1,1\r\n+CGACT: 1,0\r\nOK\r\n").unwrap();
        // First occurrence wins; a transient duplicate row from the modem
        // can't silently flip the reported state.
        assert_eq!(r.state_for(1), Some(1));
        assert_eq!(r.rows.len(), 1);
    }
}
