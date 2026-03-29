//! AT+COPS — operator selection.
//!
//! `+COPS: <mode>[,<format>,<oper>[,<AcT>]]`
//! `<oper>` is either a quoted string or a numeric PLMN depending on `<format>`.
//! We surface both representations in `OperatorInfo` so the emit layer can
//! tag with `operator:` and `plmn:` as the shell collector did.

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{
    first_line_with_prefix, parse_i32, parse_quoted, split_quoted_csv, trim_ascii,
};
use crate::plmn::Plmn;

pub struct CopsQuery;

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct OperatorInfo {
    pub mode: u8,
    pub format: Option<u8>,
    /// String operator name when `format` is 0 (long alpha) or 1 (short alpha),
    /// `None` when `format` is 2 (numeric) or absent.
    pub oper_name: Option<alloc::string::String>,
    /// Decoded PLMN when `format` is 2, else `None`. Stored as a structured
    /// `Plmn` (MCC + MNC + three-digit flag) rather than a flat `u32` so
    /// leading zeros — `MCC=001 / MNC=01` for the 3GPP test network — round
    /// trip cleanly through Display.
    pub plmn: Option<Plmn>,
    pub act: Option<u8>,
}

impl AtCommand for CopsQuery {
    const META: CommandMeta = CommandMeta::new(
        "+COPS",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = OperatorInfo;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+COPS?";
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
        use alloc::string::ToString;

        let line = first_line_with_prefix(input, b"+COPS:").ok_or(DecodeErr::WrongPrefix)?;
        let rest = trim_ascii(&line[b"+COPS:".len()..]);

        // Splitting on commas would break inside the quoted operator string
        // since names may contain commas (rare but possible) — split on commas
        // outside the quotes.
        let fields = split_quoted_csv::<5>(rest)?;

        let mode_raw = parse_i32(trim_ascii(fields.first().ok_or(DecodeErr::Malformed)?))?;
        let mode = u8::try_from(mode_raw).map_err(|_| DecodeErr::BadNumber)?;

        if fields.len() == 1 {
            return Ok(OperatorInfo {
                mode,
                format: None,
                oper_name: None,
                plmn: None,
                act: None,
            });
        }

        let format_raw = parse_i32(trim_ascii(fields[1]))?;
        let format = u8::try_from(format_raw).map_err(|_| DecodeErr::BadNumber)?;

        // When `format` is present (we got past the 1-field early return),
        // 27.007 §7.3 requires `<oper>` to follow. Refuse to invent an empty
        // body so a malformed `+COPS: 0,0` surfaces as a decoder error
        // instead of a metric tagged `operator:""`.
        let oper = trim_ascii(fields.get(2).copied().ok_or(DecodeErr::Malformed)?);

        let (oper_name, plmn) = match format {
            0 | 1 => {
                let inner = parse_quoted(oper);
                (
                    if inner.is_empty() {
                        None
                    } else {
                        Some(
                            core::str::from_utf8(inner)
                                .map_err(|_| DecodeErr::Malformed)?
                                .to_string(),
                        )
                    },
                    None,
                )
            }
            2 => {
                let inner = parse_quoted(oper);
                (None, Some(Plmn::from_numeric(inner)?))
            }
            // 27.007 §7.3 only defines formats 0/1/2. Refuse to synthesise an
            // empty operator name for an unknown format byte — that would
            // emit a metric tagged `operator:""` and silently mask firmware
            // drift.
            _ => return Err(DecodeErr::Malformed),
        };

        let act = fields
            .get(3)
            .map(|f| parse_i32(trim_ascii(f)))
            .transpose()?
            .map(|v| u8::try_from(v).map_err(|_| DecodeErr::BadNumber))
            .transpose()?;

        Ok(OperatorInfo {
            mode,
            format: Some(format),
            oper_name,
            plmn,
            act,
        })
    }
}

/// `AT+COPS=3,<format>` — set the format used in subsequent `+COPS?`
/// responses without changing the operator-selection mode (mode 3 is
/// "set format only" per 27.007 §7.3). Without this, many modems
/// default to numeric format (`<format>=2`) and `+COPS?` returns just
/// the PLMN — `oper_name` is `None`, so the LuCI Operator row stays
/// blank. Bootstrapping with `format=0` (long alphanumeric) once at
/// startup is enough to get the alpha name on every subsequent query.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CopsSet {
    pub format: CopsFormat,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum CopsFormat {
    LongAlpha = 0,
    ShortAlpha = 1,
    Numeric = 2,
}

impl AtCommand for CopsSet {
    const META: CommandMeta = CommandMeta::new(
        "+COPS",
        Exclusivity::Sequential,
        Duration::from_secs(2),
        None,
        PreconditionMask::NONE,
    );
    type Response = ();

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        // `AT+COPS=3,<f>` — 11 bytes total.
        const PREFIX: &[u8] = b"AT+COPS=3,";
        let need = PREFIX.len() + 1;
        if out.len() < need {
            return Err(EncodeErr::BufferTooSmall {
                need,
                have: out.len(),
            });
        }
        out[..PREFIX.len()].copy_from_slice(PREFIX);
        out[PREFIX.len()] = b'0' + self.format as u8;
        Ok(need)
    }

    fn decode(input: &[u8]) -> Result<(), DecodeErr> {
        // No information response; just OK / ERROR. Treat anything
        // other than empty/blank or unsolicited URC lines as malformed.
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

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;

    #[test]
    fn mode_only() {
        let r = CopsQuery::decode(b"+COPS: 0\r\nOK\r\n").unwrap();
        assert_eq!(r.mode, 0);
        assert!(r.oper_name.is_none());
    }

    #[test]
    fn long_alpha() {
        let r = CopsQuery::decode(b"+COPS: 0,0,\"T-Mobile\",7\r\nOK\r\n").unwrap();
        assert_eq!(r.oper_name.as_deref(), Some("T-Mobile"));
        assert_eq!(r.act, Some(7));
    }

    #[test]
    fn numeric_plmn() {
        let r = CopsQuery::decode(b"+COPS: 0,2,\"26002\",7\r\nOK\r\n").unwrap();
        let p = r.plmn.expect("plmn present");
        assert_eq!(p.mcc, 260);
        assert_eq!(p.mnc, 2);
        assert!(!p.mnc_three_digit);
        assert!(r.oper_name.is_none());
    }

    #[test]
    fn numeric_plmn_preserves_leading_zero_mcc() {
        // 3GPP test PLMN — `00101` must not collapse to `101`.
        let r = CopsQuery::decode(b"+COPS: 0,2,\"00101\",7\r\nOK\r\n").unwrap();
        let p = r.plmn.expect("plmn present");
        assert_eq!(p.mcc, 1);
        assert_eq!(p.mnc, 1);
        assert!(!p.mnc_three_digit);
        assert_eq!(p.to_string(), "00101");
    }

    #[test]
    fn quoted_operator_with_comma_does_not_split() {
        let r = CopsQuery::decode(b"+COPS: 0,0,\"Foo, Bar\",7\r\nOK\r\n").unwrap();
        assert_eq!(r.oper_name, Some("Foo, Bar".to_string()));
    }

    #[test]
    fn unknown_format_byte_is_malformed() {
        // 27.007 §7.3 defines only 0/1/2. A future or buggy firmware
        // emitting `+COPS: 0,3,"..."` must surface as a decoder error
        // rather than `oper_name: None, plmn: None`.
        assert!(matches!(
            CopsQuery::decode(b"+COPS: 0,3,\"weird\"\r\nOK\r\n"),
            Err(DecodeErr::Malformed)
        ));
    }

    #[test]
    fn missing_oper_field_after_format_is_malformed() {
        // `+COPS: 0,0` (mode + format with no oper) is malformed per
        // 27.007 §7.3. Reject it rather than synthesising an empty
        // operator name.
        assert!(matches!(
            CopsQuery::decode(b"+COPS: 0,0\r\nOK\r\n"),
            Err(DecodeErr::Malformed)
        ));
    }

    #[test]
    fn cops_set_long_alpha_encodes_format_only() {
        let mut buf = [0u8; 16];
        let n = CopsSet {
            format: CopsFormat::LongAlpha,
        }
        .encode(&mut buf)
        .unwrap();
        // `=3,<f>` is mode=3 ("set format only") so existing operator
        // selection isn't disturbed. f=0 is long alphanumeric.
        assert_eq!(&buf[..n], b"AT+COPS=3,0");
    }

    #[test]
    fn cops_set_numeric_encodes_format_two() {
        let mut buf = [0u8; 16];
        let n = CopsSet {
            format: CopsFormat::Numeric,
        }
        .encode(&mut buf)
        .unwrap();
        assert_eq!(&buf[..n], b"AT+COPS=3,2");
    }

    #[test]
    fn cops_set_decode_accepts_empty_or_blank_lines() {
        // Modems acknowledge the SET with bare OK (consumed at the
        // session layer); a blank info-line stream decodes to ().
        assert!(CopsSet::decode(b"\r\n").is_ok());
        assert!(CopsSet::decode(b"").is_ok());
    }
}
