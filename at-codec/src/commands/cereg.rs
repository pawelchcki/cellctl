//! AT+CEREG — EPS network registration status.
//!
//! Two `AtCommand` impls: `CeregQuery` (`AT+CEREG?`) and `CeregSet` (`AT+CEREG=<n>`).
//! The shell collector re-issued `AT+CEREG=2` every tick; here we issue it once
//! at session bootstrap so the query response carries TAC/cell_id/AcT.
//!
//! Response (n=2): `+CEREG: <n>,<stat>,"<tac>","<ci>",<AcT>`
//! Response (n=0): `+CEREG: <n>,<stat>`
//! Some firmwares pad with a trailing `,<cause_type>,<reject_cause>`.
//! 27.007 spells the cell-identity field `<ci>` on the wire; we surface it as
//! `cell_id` for consistency with `ServingCell` and the collector's
//! `cell_id:` tag.

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{first_line_with_prefix, parse_i32, parse_quoted_hex_u32, trim_ascii};

pub struct CeregQuery;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct CeregInfo {
    pub n: u8,
    /// 1=registered home, 5=registered roaming, others=unregistered/searching.
    pub stat: u8,
    pub tac: Option<u32>,
    pub cell_id: Option<u32>,
    pub act: Option<u8>,
}

impl CeregInfo {
    /// Match the shell's `cereg.registered` derivation: `stat ∈ {1, 5}`.
    pub fn registered(&self) -> bool {
        matches!(self.stat, 1 | 5)
    }
}

impl AtCommand for CeregQuery {
    const META: CommandMeta = CommandMeta::new(
        "+CEREG",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = CeregInfo;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+CEREG?";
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
        let line = first_line_with_prefix(input, b"+CEREG:").ok_or(DecodeErr::WrongPrefix)?;
        let rest = trim_ascii(&line[b"+CEREG:".len()..]);
        let mut it = rest.split(|&b| b == b',');
        let n = parse_i32(trim_ascii(it.next().ok_or(DecodeErr::Malformed)?))?;
        let stat = parse_i32(trim_ascii(it.next().ok_or(DecodeErr::Malformed)?))?;
        let tac = it.next();
        let cell_id = it.next();
        let act = it.next();
        let (tac, cell_id, act) = match (tac, cell_id, act) {
            (Some(t), Some(c), Some(a)) => {
                let t = parse_quoted_hex_u32(trim_ascii(t))?;
                let c = parse_quoted_hex_u32(trim_ascii(c))?;
                let a = parse_i32(trim_ascii(a))?;
                let a = u8::try_from(a).map_err(|_| DecodeErr::BadNumber)?;
                (t, c, Some(a))
            }
            (None, None, None) => (None, None, None),
            _ => return Err(DecodeErr::Malformed),
        };
        // Trailing reject-cause fields tolerated but unused.
        Ok(CeregInfo {
            n: u8::try_from(n).map_err(|_| DecodeErr::BadNumber)?,
            stat: u8::try_from(stat).map_err(|_| DecodeErr::BadNumber)?,
            tac,
            cell_id,
            act,
        })
    }
}

/// Parse a `+CEREG:` URC body (the bytes AFTER the `+CEREG:` prefix).
///
/// 27.007 §7.10 says URC bodies omit the leading `<n>`, but Fibocom /
/// MediaTek firmwares emit response-format URCs that include it. Both
/// shapes are accepted by sniffing the field count:
///   * 1 field        → `<stat>` (standard short)
///   * 2 fields       → `<n>,<stat>` (vendor short-as-response)
///   * 4 fields       → `<stat>,<tac>,<ci>,<AcT>` (standard long)
///   * 5 fields       → `<n>,<stat>,<tac>,<ci>,<AcT>` (vendor long-as-response)
///   * 6 / 7 fields   → either of the above + `<reject_type>,<reject_cause>`
///
/// Re-uses the response decoder's quoted-hex / decimal helpers so the
/// URC and query results share the same TAC / CI / AcT semantics.
pub fn parse_cereg_urc_body(body: &[u8]) -> Result<CeregInfo, DecodeErr> {
    let body = trim_ascii(body);
    let fields: heapless::Vec<&[u8], 8> = body.split(|&b| b == b',').take(8).collect();
    // Vendor variants prepend `<n>`. Fields[0] is always numeric; the prefix
    // shows up as a bare-numeric second field where the standard shape would
    // have either nothing (short form) or a quoted TAC (long form):
    //   * exactly 2 fields → `<n>,<stat>` (both bare-numeric)
    //   * >=4 fields where field[1] is bare-numeric and field[2] is the
    //     quoted TAC → `<n>,<stat>,<tac>,<ci>,...`
    // The field[2]-quoted guard on the long form keeps a denied-registration
    // `<stat>,,,,<cause>,<reject>` (empty TAC/CI) from looking like a prefix.
    let has_n_prefix = match fields.len() {
        2 => !fields[1].contains(&b'"'),
        _ => fields.len() >= 4 && !fields[1].contains(&b'"') && fields[2].contains(&b'"'),
    };
    let (stat_idx, long_start) = if has_n_prefix { (1, 2) } else { (0, 1) };
    if fields.len() <= stat_idx {
        return Err(DecodeErr::Malformed);
    }
    let stat = parse_i32(trim_ascii(fields[stat_idx]))?;
    let (tac, cell_id, act) = if fields.len() >= long_start + 3 {
        let t = parse_quoted_hex_u32(trim_ascii(fields[long_start]))?;
        let c = parse_quoted_hex_u32(trim_ascii(fields[long_start + 1]))?;
        let a = parse_i32(trim_ascii(fields[long_start + 2]))?;
        let a = u8::try_from(a).map_err(|_| DecodeErr::BadNumber)?;
        (t, c, Some(a))
    } else if fields.len() == stat_idx + 1 {
        (None, None, None)
    } else {
        return Err(DecodeErr::Malformed);
    };
    Ok(CeregInfo {
        n: 0,
        stat: u8::try_from(stat).map_err(|_| DecodeErr::BadNumber)?,
        tac,
        cell_id,
        act,
    })
}

pub struct CeregSet {
    /// Reporting verbosity. 2 = include TAC/CI/AcT in `+CEREG?` response.
    pub n: u8,
}

impl AtCommand for CeregSet {
    const META: CommandMeta = CommandMeta::new(
        "+CEREG=",
        Exclusivity::Sequential,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = ();

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        // Per 27.007 §7.10, `<n>` is 0..=4. Reject anything wider so a
        // caller bug surfaces here rather than wire-encoding `n=12` as
        // `AT+CEREG=2` via silent modular truncation.
        if self.n > 4 {
            return Err(EncodeErr::BadArgument);
        }
        let prefix = b"AT+CEREG=";
        let need = prefix.len() + 1;
        if out.len() < need {
            return Err(EncodeErr::BufferTooSmall {
                need,
                have: out.len(),
            });
        }
        out[..prefix.len()].copy_from_slice(prefix);
        out[prefix.len()] = b'0' + self.n;
        Ok(need)
    }

    fn decode(_: &[u8]) -> Result<(), DecodeErr> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_form() {
        let r = CeregQuery::decode(b"+CEREG: 0,1\r\nOK\r\n").unwrap();
        assert_eq!(r.stat, 1);
        assert!(r.tac.is_none());
        assert!(r.registered());
    }

    #[test]
    fn long_form() {
        let r = CeregQuery::decode(b"+CEREG: 2,1,\"01A4\",\"00B7C901\",7\r\nOK\r\n").unwrap();
        assert_eq!(r.stat, 1);
        assert_eq!(r.tac, Some(0x01A4));
        assert_eq!(r.cell_id, Some(0x00B7C901));
        assert_eq!(r.act, Some(7));
        assert!(r.registered());
    }

    #[test]
    fn unregistered() {
        let r = CeregQuery::decode(b"+CEREG: 2,2,\"\",\"\",7\r\nOK\r\n").unwrap();
        assert_eq!(r.stat, 2);
        assert!(r.tac.is_none());
        assert!(!r.registered());
    }

    #[test]
    fn long_with_trailing_reject() {
        // +CEREG: 2,3,"01A4","00B7C901",7,0,17 — 7-tuple with reject info
        let r = CeregQuery::decode(b"+CEREG: 2,3,\"01A4\",\"00B7C901\",7,0,17\r\n").unwrap();
        assert_eq!(r.stat, 3);
        assert_eq!(r.act, Some(7));
    }

    #[test]
    fn encode_set() {
        let mut buf = [0u8; 16];
        let n = CeregSet { n: 2 }.encode(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"AT+CEREG=2");
    }

    #[test]
    fn urc_short_form() {
        let r = parse_cereg_urc_body(b" 1").unwrap();
        assert_eq!(r.stat, 1);
        assert!(r.tac.is_none());
        assert!(r.registered());
    }

    #[test]
    fn urc_long_form() {
        let r = parse_cereg_urc_body(b" 1,\"01A4\",\"00B7C901\",7").unwrap();
        assert_eq!(r.stat, 1);
        assert_eq!(r.tac, Some(0x01A4));
        assert_eq!(r.cell_id, Some(0x00B7C901));
        assert_eq!(r.act, Some(7));
    }

    #[test]
    fn urc_long_with_reject_cause() {
        let r = parse_cereg_urc_body(b" 3,\"01A4\",\"00B7C901\",7,0,17").unwrap();
        assert_eq!(r.stat, 3);
        assert_eq!(r.act, Some(7));
        assert!(!r.registered());
    }

    #[test]
    fn urc_unregistered_long_form_empty_quotes() {
        let r = parse_cereg_urc_body(b" 2,\"\",\"\",7").unwrap();
        assert_eq!(r.stat, 2);
        assert!(r.tac.is_none());
        assert!(r.cell_id.is_none());
        assert_eq!(r.act, Some(7));
    }

    #[test]
    fn urc_rejects_partial_long_form() {
        // Two extra fields where four expected — malformed.
        assert!(matches!(
            parse_cereg_urc_body(b" 1,\"01A4\""),
            Err(DecodeErr::Malformed)
        ));
    }

    #[test]
    fn urc_fibocom_response_format_long_form() {
        // Real-world Fibocom FM350 emits URCs in response format, leading
        // `<n>=2` included: `+CEREG: 2,1,"DF18","04237134",13`.
        let r = parse_cereg_urc_body(b"2,1,\"DF18\",\"04237134\",13").unwrap();
        assert_eq!(r.stat, 1);
        assert_eq!(r.tac, Some(0xDF18));
        assert_eq!(r.cell_id, Some(0x04237134));
        assert_eq!(r.act, Some(13));
        assert!(r.registered());
    }

    #[test]
    fn urc_fibocom_response_format_unregistered() {
        let r = parse_cereg_urc_body(b"2,2,\"FFFF\",\"0FFFFFFF\",0").unwrap();
        assert_eq!(r.stat, 2);
        assert!(!r.registered());
    }

    #[test]
    fn urc_vendor_short_form_with_n_prefix() {
        // Vendor short-as-response URC: `<n>,<stat>` with no location fields.
        // Field[0] is `<n>`, field[1] is `<stat>` — must not be read as
        // `<stat>,<tac>` (which would reject as malformed).
        let r = parse_cereg_urc_body(b"2,1").unwrap();
        assert_eq!(r.stat, 1);
        assert!(r.tac.is_none());
        assert!(r.cell_id.is_none());
        assert!(r.registered());
    }

    #[test]
    fn encode_set_rejects_out_of_range_n() {
        let mut buf = [0u8; 16];
        assert!(matches!(
            CeregSet { n: 12 }.encode(&mut buf),
            Err(EncodeErr::BadArgument)
        ));
    }
}
