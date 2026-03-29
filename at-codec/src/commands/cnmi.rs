//! AT+CNMI — new-message URC indication settings.
//!
//! Default `2,2,0,1,0`:
//!   mode=2: buffer URCs while reserved-channel; flush after reserve ends.
//!   mt=2: deliver SMS-DELIVER directly via `+CMT:` URC, route to TE.
//!   bm=0: no cell-broadcast URCs.
//!   ds=1: status reports via `+CDS:` URC.
//!   bfr=0: flush buffered URCs to TE on +CNMI activation.

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, trim_ascii, CsvFields};

/// `+CNMI` 5-tuple. Used both as the SET payload (`AT+CNMI=...`) and as
/// the `+CNMI?` decoded result, so the reconcile path can compare a
/// modem's current routing settings against `Self::default()` and skip
/// the SET when they already match.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct CnmiSet {
    pub mode: u8,
    pub mt: u8,
    pub bm: u8,
    pub ds: u8,
    pub bfr: u8,
}

impl Default for CnmiSet {
    fn default() -> Self {
        Self {
            mode: 2,
            mt: 2,
            bm: 0,
            ds: 1,
            bfr: 0,
        }
    }
}

impl AtCommand for CnmiSet {
    const META: CommandMeta = CommandMeta::new(
        "+CNMI",
        Exclusivity::Sequential,
        Duration::from_secs(2),
        None,
        PreconditionMask::NONE,
    );
    type Response = ();

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const PREFIX: &[u8] = b"AT+CNMI=";
        // 5 single digits + 4 commas + prefix.
        let need = PREFIX.len() + 5 + 4;
        if out.len() < need {
            return Err(EncodeErr::BufferTooSmall {
                need,
                have: out.len(),
            });
        }
        for v in [self.mode, self.mt, self.bm, self.ds, self.bfr] {
            if v > 9 {
                return Err(EncodeErr::BadArgument);
            }
        }
        let mut i = 0;
        out[i..i + PREFIX.len()].copy_from_slice(PREFIX);
        i += PREFIX.len();
        for (k, v) in [self.mode, self.mt, self.bm, self.ds, self.bfr]
            .iter()
            .enumerate()
        {
            if k > 0 {
                out[i] = b',';
                i += 1;
            }
            out[i] = b'0' + *v;
            i += 1;
        }
        Ok(i)
    }

    fn decode(input: &[u8]) -> Result<(), DecodeErr> {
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

/// `AT+CNMI?` — read current new-message URC routing.
pub struct CnmiQuery;

impl AtCommand for CnmiQuery {
    const META: CommandMeta = CommandMeta::new(
        "+CNMI",
        Exclusivity::Concurrent,
        Duration::from_millis(500),
        None,
        PreconditionMask::NONE,
    );
    type Response = CnmiSet;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+CNMI?";
        if out.len() < Q.len() {
            return Err(EncodeErr::BufferTooSmall {
                need: Q.len(),
                have: out.len(),
            });
        }
        out[..Q.len()].copy_from_slice(Q);
        Ok(Q.len())
    }

    fn decode(input: &[u8]) -> Result<CnmiSet, DecodeErr> {
        let mut f = CsvFields::new(body_after(input, b"+CNMI:")?);
        Ok(CnmiSet {
            mode: f.next_u8()?,
            mt: f.next_u8()?,
            bm: f.next_u8()?,
            ds: f.next_u8()?,
            bfr: f.next_u8()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_default() {
        let mut buf = [0u8; 32];
        let n = CnmiSet::default().encode(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"AT+CNMI=2,2,0,1,0");
    }

    #[test]
    fn double_digit_field_rejected() {
        let mut buf = [0u8; 32];
        let s = CnmiSet {
            bfr: 10,
            ..CnmiSet::default()
        };
        assert!(matches!(s.encode(&mut buf), Err(EncodeErr::BadArgument)));
    }

    #[test]
    fn query_decodes_default_tuple() {
        assert_eq!(
            CnmiQuery::decode(b"+CNMI: 2,2,0,1,0\r\nOK\r\n").unwrap(),
            CnmiSet::default()
        );
    }

    #[test]
    fn query_decodes_drift() {
        // What a freshly-booted FM350 emits: mode=0 (buffer URCs in TA),
        // mt=0 (no +CMT routing). Reconcile must detect this and SET the
        // defaults.
        let s = CnmiQuery::decode(b"+CNMI: 0,0,0,0,0\r\nOK\r\n").unwrap();
        assert_eq!(s.mode, 0);
        assert_eq!(s.mt, 0);
        assert_ne!(s, CnmiSet::default());
    }

    #[test]
    fn query_rejects_missing_prefix() {
        assert!(matches!(
            CnmiQuery::decode(b"OK\r\n"),
            Err(DecodeErr::WrongPrefix)
        ));
    }

    #[test]
    fn query_rejects_short_tuple() {
        assert!(CnmiQuery::decode(b"+CNMI: 2,2,0\r\nOK\r\n").is_err());
    }
}
