//! AT+CPMS — preferred SMS message storage.
//!
//! 3GPP TS 27.005 §3.2.2.1 read response:
//!   `+CPMS: <mem1>,<used1>,<total1>,<mem2>,<used2>,<total2>,<mem3>,<used3>,<total3>`
//! where `<memN>` are quoted strings (`"ME"`, `"SM"`, `"BM"`, ...). Some
//! firmwares omit the store names and emit only the integer triples (this
//! is the SET-command response format, which a few implementations
//! incorrectly return for the read query too). The decoder accepts both
//! shapes and exposes only the first `(used, total)` pair (the active
//! inbox), matching the shell collector's behaviour.

use alloc::string::String;
use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, parse_i32, CsvFields};

pub struct CpmsQuery;

/// Decoded `+CPMS?` reply. Per TS 27.005 §3.2.2.1 the read shape carries
/// three `(<mem>,<used>,<total>)` triples — the active inbox, the
/// destination for new SMS, and the destination for status reports.
/// Some firmwares omit the quoted store names and emit just the integer
/// triples; in that case `mem1` / `mem2` / `mem3` are `None`. `used` /
/// `total` always come from the first triple (the active inbox), matching
/// the shell collector's behaviour.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct CpmsInfo {
    pub mem1: Option<String>,
    pub mem2: Option<String>,
    pub mem3: Option<String>,
    pub used: u16,
    pub total: u16,
}

impl CpmsInfo {
    /// True when all three store slots are pinned to `expected` (e.g.
    /// `"ME"`). Returns `false` when any slot is absent — a firmware
    /// that elides store names is treated as drift so reconcile re-SETs
    /// rather than gambles on the elision.
    pub fn all_stores_match(&self, expected: &str) -> bool {
        let m = |slot: &Option<String>| slot.as_deref() == Some(expected);
        m(&self.mem1) && m(&self.mem2) && m(&self.mem3)
    }
}

impl AtCommand for CpmsQuery {
    const META: CommandMeta = CommandMeta::new(
        "+CPMS",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = CpmsInfo;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+CPMS?";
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
        let mut f = CsvFields::new(body_after(input, b"+CPMS:")?);
        // The first field disambiguates the two response shapes: a leading
        // quote means we're looking at the 9-field `<mem>,<used>,<total>`
        // triplet form; a digit means the 6-field no-name form.
        let first = f.required()?;
        let (mem1, used) = if first.starts_with(b"\"") {
            let mem = unquote(first);
            let used =
                u16::try_from(parse_i32(f.required()?)?).map_err(|_| DecodeErr::BadNumber)?;
            (Some(mem), used)
        } else {
            let used = u16::try_from(parse_i32(first)?).map_err(|_| DecodeErr::BadNumber)?;
            (None, used)
        };
        let total = u16::try_from(f.next_i32()?).map_err(|_| DecodeErr::BadNumber)?;
        // mem2/used2/total2 + mem3/used3/total3 — we only retain the names
        // (used by reconcile drift detection); the per-slot fill levels are
        // out of scope for this revision.
        let mem2 = read_optional_mem(&mut f)?;
        let mem3 = read_optional_mem(&mut f)?;
        Ok(CpmsInfo {
            mem1,
            mem2,
            mem3,
            used,
            total,
        })
    }
}

fn unquote(field: &[u8]) -> String {
    let inner = if field.first() == Some(&b'"') && field.last() == Some(&b'"') && field.len() >= 2 {
        &field[1..field.len() - 1]
    } else {
        field
    };
    String::from_utf8_lossy(inner).into_owned()
}

/// Read the next `(mem, used, total)` triple from `f` and return the
/// store name (or `None` for the no-name form). Consumes used/total as
/// well so the next call lands on the next triple's mem field.
fn read_optional_mem(f: &mut CsvFields<'_>) -> Result<Option<String>, DecodeErr> {
    let Some(first) = f.optional() else {
        return Ok(None);
    };
    let mem = if first.starts_with(b"\"") {
        let m = Some(unquote(first));
        // `used` field
        let _ = f.next_i32()?;
        m
    } else {
        // Already on the used field; nothing more to consume from this
        // slot's "name" position.
        let _ = parse_i32(first)?;
        None
    };
    // `total` field — required regardless of which shape we hit.
    let _ = f.next_i32()?;
    Ok(mem)
}

/// AT+CPMS=<mem1>,<mem2>,<mem3> — set preferred message stores. Wire
/// strings are limited to 8 ASCII chars (`"ME"`, `"SM"`, `"MT"`, …).
pub struct CpmsSet<'a> {
    pub mem1: &'a str,
    pub mem2: &'a str,
    pub mem3: &'a str,
}

impl<'a> AtCommand for CpmsSet<'a> {
    const META: CommandMeta = CommandMeta::new(
        "+CPMS",
        Exclusivity::Sequential,
        Duration::from_secs(2),
        None,
        PreconditionMask::NONE,
    );
    type Response = ();

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const PREFIX: &[u8] = b"AT+CPMS=";
        // TS 27.005 §3.2.2.1 store names are short ASCII tokens (`ME`,
        // `SM`, `SR`, `BM`, `MT`, ...). Reject anything that could break
        // out of the quoted argument or confuse the modem parser before
        // we serialise it on the wire.
        for m in [self.mem1, self.mem2, self.mem3] {
            if m.is_empty() || m.len() > 8 {
                return Err(EncodeErr::BadArgument);
            }
            if !m.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                return Err(EncodeErr::BadArgument);
            }
        }
        let need = PREFIX.len() + 6 + 2 + self.mem1.len() + self.mem2.len() + self.mem3.len();
        if out.len() < need {
            return Err(EncodeErr::BufferTooSmall {
                need,
                have: out.len(),
            });
        }
        let mut i = 0;
        out[i..i + PREFIX.len()].copy_from_slice(PREFIX);
        i += PREFIX.len();
        for (k, m) in [self.mem1, self.mem2, self.mem3].iter().enumerate() {
            if k > 0 {
                out[i] = b',';
                i += 1;
            }
            out[i] = b'"';
            i += 1;
            out[i..i + m.len()].copy_from_slice(m.as_bytes());
            i += m.len();
            out[i] = b'"';
            i += 1;
        }
        Ok(i)
    }

    fn decode(input: &[u8]) -> Result<(), DecodeErr> {
        for line in input.split(|&b| b == b'\n') {
            let line = crate::parser::trim_ascii(line);
            if line.is_empty() || line.starts_with(b"+") {
                continue;
            }
            return Err(DecodeErr::Malformed);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpms_set_encodes_three_quoted_stores() {
        let mut buf = [0u8; 64];
        let n = CpmsSet {
            mem1: "ME",
            mem2: "ME",
            mem3: "ME",
        }
        .encode(&mut buf)
        .unwrap();
        assert_eq!(&buf[..n], b"AT+CPMS=\"ME\",\"ME\",\"ME\"");
    }

    #[test]
    fn full_six_field_no_store_names() {
        // Set-command response shape that some firmwares return for read.
        let r = CpmsQuery::decode(b"+CPMS: 0,30,0,30,0,30\r\nOK\r\n").unwrap();
        assert_eq!(r.used, 0);
        assert_eq!(r.total, 30);
        // No-name form: all three slots come back as None and reconcile
        // must treat that as drift (re-SET) rather than assume "ME".
        assert_eq!(r.mem1, None);
        assert_eq!(r.mem2, None);
        assert_eq!(r.mem3, None);
        assert!(!r.all_stores_match("ME"));
    }

    #[test]
    fn nine_field_with_quoted_store_names() {
        // FM350-GL real response — TS 27.005 read form with `"MT"` etc.
        let r =
            CpmsQuery::decode(b"+CPMS: \"MT\",10,75,\"MT\",10,75,\"MT\",10,75\r\nOK\r\n").unwrap();
        assert_eq!(r.used, 10);
        assert_eq!(r.total, 75);
        assert_eq!(r.mem1.as_deref(), Some("MT"));
        assert_eq!(r.mem2.as_deref(), Some("MT"));
        assert_eq!(r.mem3.as_deref(), Some("MT"));
        assert!(r.all_stores_match("MT"));
        assert!(!r.all_stores_match("ME"));
    }

    #[test]
    fn all_stores_match_me_after_reconcile() {
        // Post-reconcile shape we expect on every cellctl-managed modem:
        // every slot pinned to ME via `AT+CPMS="ME","ME","ME"`.
        let r = CpmsQuery::decode(b"+CPMS: \"ME\",0,30,\"ME\",0,30,\"ME\",0,30\r\nOK\r\n").unwrap();
        assert!(r.all_stores_match("ME"));
    }

    #[test]
    fn mixed_store_names_detected_as_drift() {
        // mem1=ME, mem2=SM, mem3=ME — partial drift. Reconcile must SET
        // because the SMS store invariant requires *all three* on ME.
        let r = CpmsQuery::decode(b"+CPMS: \"ME\",0,30,\"SM\",0,30,\"ME\",0,30\r\nOK\r\n").unwrap();
        assert_eq!(r.mem1.as_deref(), Some("ME"));
        assert_eq!(r.mem2.as_deref(), Some("SM"));
        assert_eq!(r.mem3.as_deref(), Some("ME"));
        assert!(!r.all_stores_match("ME"));
    }
}
