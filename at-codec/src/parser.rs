//! Shared response-parsing helpers used by per-command codecs.
//!
//! Per-command modules under `crate::commands` are expected to share
//! framing primitives (whitespace trim, line-with-prefix lookup, integer
//! parsing). Keeping them here prevents drift between commands.

use alloc::string::{String, ToString};

use crate::command::DecodeErr;

/// Validate a response slice as UTF-8 and own it as a `String`. Multiple
/// decoders need this exact shape (`Result<String, DecodeErr::Malformed>`
/// on bad UTF-8); centralised so the malformed-mapping is consistent.
pub fn bytes_to_string(b: &[u8]) -> Result<String, DecodeErr> {
    core::str::from_utf8(b)
        .map(ToString::to_string)
        .map_err(|_| DecodeErr::Malformed)
}

/// Trim leading and trailing ASCII whitespace (incl. `\r`, `\n`).
pub fn trim_ascii(mut s: &[u8]) -> &[u8] {
    while let [first, rest @ ..] = s {
        if first.is_ascii_whitespace() {
            s = rest;
        } else {
            break;
        }
    }
    while let [rest @ .., last] = s {
        if last.is_ascii_whitespace() {
            s = rest;
        } else {
            break;
        }
    }
    s
}

/// Find the first line in `input` whose trimmed form starts with `prefix`.
/// The returned slice is already trimmed.
pub fn first_line_with_prefix<'a>(input: &'a [u8], prefix: &[u8]) -> Option<&'a [u8]> {
    for raw in input.split(|&b| b == b'\n') {
        let line = trim_ascii(raw);
        if line.starts_with(prefix) {
            return Some(line);
        }
    }
    None
}

/// Locate the first response line whose trimmed form starts with `prefix`,
/// and return the body slice (the part *after* the prefix, trimmed). Wraps
/// the two-step `first_line_with_prefix` + slice-and-trim that almost every
/// per-command decoder repeats.
pub fn body_after<'a>(input: &'a [u8], prefix: &[u8]) -> Result<&'a [u8], DecodeErr> {
    let line = first_line_with_prefix(input, prefix).ok_or(DecodeErr::WrongPrefix)?;
    Ok(trim_ascii(&line[prefix.len()..]))
}

/// Field-by-field reader over a CSV body. `required()` errors with
/// `Malformed` when fields run out; `optional()` returns `None`. Fields are
/// trimmed of ASCII whitespace before being handed back. `expect_done()`
/// errors if any unconsumed field remains — use it for grammars that
/// reject trailing fields (`+CESQ`); skip it for grammars that tolerate
/// them (`+CEREG` reject-cause tail).
///
/// Semantics intentionally mirror `slice::split(b',')` so existing decoders
/// can swap to this without behavior change: an empty input still yields
/// one empty field on the first call.
pub struct CsvFields<'a> {
    rest: &'a [u8],
    exhausted: bool,
}

impl<'a> CsvFields<'a> {
    pub fn new(s: &'a [u8]) -> Self {
        Self {
            rest: s,
            exhausted: false,
        }
    }

    fn next_raw(&mut self) -> Option<&'a [u8]> {
        if self.exhausted {
            return None;
        }
        match self.rest.iter().position(|&b| b == b',') {
            Some(p) => {
                let head = &self.rest[..p];
                self.rest = &self.rest[p + 1..];
                Some(head)
            }
            None => {
                let head = self.rest;
                self.rest = &[];
                self.exhausted = true;
                Some(head)
            }
        }
    }

    pub fn required(&mut self) -> Result<&'a [u8], DecodeErr> {
        self.next_raw().map(trim_ascii).ok_or(DecodeErr::Malformed)
    }

    pub fn optional(&mut self) -> Option<&'a [u8]> {
        self.next_raw().map(trim_ascii)
    }

    pub fn next_i32(&mut self) -> Result<i32, DecodeErr> {
        parse_i32(self.required()?)
    }

    pub fn next_u8(&mut self) -> Result<u8, DecodeErr> {
        u8::try_from(self.next_i32()?).map_err(|_| DecodeErr::BadNumber)
    }

    pub fn opt_u8(&mut self) -> Result<Option<u8>, DecodeErr> {
        self.optional()
            .map(|f| parse_i32(f).and_then(|v| u8::try_from(v).map_err(|_| DecodeErr::BadNumber)))
            .transpose()
    }

    pub fn expect_done(&mut self) -> Result<(), DecodeErr> {
        if self.next_raw().is_some() {
            Err(DecodeErr::Malformed)
        } else {
            Ok(())
        }
    }
}

/// Split a CSV body on commas that fall *outside* double-quoted regions, so a
/// quoted field may itself contain commas without being split (`+COPS` operator
/// names, `+CNUM` alpha tags). Fields are returned verbatim — quotes intact,
/// untrimmed — so callers apply `trim_ascii` / `parse_quoted` as the grammar
/// needs. Errors with `Malformed` if the body holds more than `N` fields.
/// Use the plain `CsvFields` reader instead when no field can contain a quote.
pub fn split_quoted_csv<const N: usize>(rest: &[u8]) -> Result<heapless::Vec<&[u8], N>, DecodeErr> {
    let mut fields: heapless::Vec<&[u8], N> = heapless::Vec::new();
    let mut start = 0usize;
    let mut in_quote = false;
    for (i, &b) in rest.iter().enumerate() {
        match b {
            b'"' => in_quote = !in_quote,
            b',' if !in_quote => {
                fields
                    .push(&rest[start..i])
                    .map_err(|_| DecodeErr::Malformed)?;
                start = i + 1;
            }
            _ => {}
        }
    }
    fields
        .push(&rest[start..])
        .map_err(|_| DecodeErr::Malformed)?;
    Ok(fields)
}

/// Parse a comma-separated list of decimal integers (signed) into a fixed-size
/// array. Whitespace inside fields is trimmed. Empty fields are an error.
/// Use this for AT response bodies whose grammar is a known-arity tuple of
/// integers (`+CESQ:`, `+CGACT:` rows, `+EDMFAPP=6,4`).
pub fn parse_csv_ints<const N: usize>(s: &[u8]) -> Result<[i32; N], DecodeErr> {
    let mut out = [0i32; N];
    let mut i = 0usize;
    for raw in s.split(|&b| b == b',') {
        if i >= N {
            return Err(DecodeErr::Malformed);
        }
        out[i] = parse_i32(trim_ascii(raw))?;
        i += 1;
    }
    if i != N {
        return Err(DecodeErr::Malformed);
    }
    Ok(out)
}

/// Parse a signed decimal integer; allows a leading `-`.
pub fn parse_i32(s: &[u8]) -> Result<i32, DecodeErr> {
    let s = trim_ascii(s);
    if s.is_empty() {
        return Err(DecodeErr::BadNumber);
    }
    let (neg, digits) = match s.first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    if digits.is_empty() {
        return Err(DecodeErr::BadNumber);
    }
    let mut n: i64 = 0;
    for &b in digits {
        if !b.is_ascii_digit() {
            return Err(DecodeErr::BadNumber);
        }
        n = n
            .checked_mul(10)
            .and_then(|v| v.checked_add((b - b'0') as i64))
            .ok_or(DecodeErr::BadNumber)?;
    }
    let v = if neg { -n } else { n };
    i32::try_from(v).map_err(|_| DecodeErr::BadNumber)
}

/// Strip surrounding ASCII double-quotes if present. Does not unescape — AT
/// responses don't use escape sequences inside quoted fields. Returns the
/// inner slice (trimmed of whitespace before quote-stripping).
pub fn parse_quoted(s: &[u8]) -> &[u8] {
    let s = trim_ascii(s);
    if s.len() >= 2 && s.first() == Some(&b'"') && s.last() == Some(&b'"') {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

/// Parse a quoted hex u32 (e.g. `"01A4"` from `+CEREG?` TAC/CI fields). Empty
/// or `""` returns `None` rather than an error so callers can express "no
/// value".
pub fn parse_quoted_hex_u32(s: &[u8]) -> Result<Option<u32>, DecodeErr> {
    let inner = parse_quoted(s);
    if inner.is_empty() {
        return Ok(None);
    }
    let mut n: u32 = 0;
    for &b in inner {
        let d = match b {
            b'0'..=b'9' => (b - b'0') as u32,
            b'a'..=b'f' => (b - b'a' + 10) as u32,
            b'A'..=b'F' => (b - b'A' + 10) as u32,
            _ => return Err(DecodeErr::BadNumber),
        };
        n = n.checked_mul(16).ok_or(DecodeErr::BadNumber)?;
        n = n.checked_add(d).ok_or(DecodeErr::BadNumber)?;
    }
    Ok(Some(n))
}

pub fn parse_u8(s: &[u8]) -> Result<u8, DecodeErr> {
    let s = trim_ascii(s);
    if s.is_empty() {
        return Err(DecodeErr::BadNumber);
    }
    let mut n: u32 = 0;
    for &b in s {
        if !b.is_ascii_digit() {
            return Err(DecodeErr::BadNumber);
        }
        n = n
            .checked_mul(10)
            .and_then(|v| v.checked_add((b - b'0') as u32))
            .ok_or(DecodeErr::BadNumber)?;
    }
    u8::try_from(n).map_err(|_| DecodeErr::BadNumber)
}

/// Parse an unsigned decimal u16. Empty input, non-digits, and overflow
/// all return `Err(BadNumber)` — kept symmetric with `parse_u8` so callers
/// don't have to remember which signature they got.
pub fn parse_u16(s: &[u8]) -> Result<u16, DecodeErr> {
    if s.is_empty() {
        return Err(DecodeErr::BadNumber);
    }
    let mut n: u32 = 0;
    for &b in s {
        if !b.is_ascii_digit() {
            return Err(DecodeErr::BadNumber);
        }
        n = n
            .checked_mul(10)
            .and_then(|v| v.checked_add((b - b'0') as u32))
            .ok_or(DecodeErr::BadNumber)?;
    }
    u16::try_from(n).map_err(|_| DecodeErr::BadNumber)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trim_strips_crlf() {
        assert_eq!(trim_ascii(b"\r\n  hi  \r\n"), b"hi");
        assert_eq!(trim_ascii(b""), b"");
        assert_eq!(trim_ascii(b"   "), b"");
    }

    #[test]
    fn first_line_picks_matching_prefix() {
        let buf = b"\r\nNOISE\r\n+CSQ: 1,2\r\nOK\r\n";
        let line = first_line_with_prefix(buf, b"+CSQ:").unwrap();
        assert_eq!(line, b"+CSQ: 1,2");
    }

    #[test]
    fn first_line_none_when_absent() {
        assert!(first_line_with_prefix(b"OK\r\n", b"+CSQ:").is_none());
    }

    #[test]
    fn parse_u8_accepts_valid() {
        assert_eq!(parse_u8(b"0").unwrap(), 0);
        assert_eq!(parse_u8(b"  255  ").unwrap(), 255);
    }

    #[test]
    fn parse_u8_rejects_overflow_and_nondigits() {
        assert!(matches!(parse_u8(b"256"), Err(DecodeErr::BadNumber)));
        assert!(matches!(parse_u8(b"1a"), Err(DecodeErr::BadNumber)));
        assert!(matches!(parse_u8(b""), Err(DecodeErr::BadNumber)));
    }

    #[test]
    fn parse_u16_accepts_valid_rejects_garbage() {
        assert_eq!(parse_u16(b"65535").unwrap(), 65535);
        assert_eq!(parse_u16(b"0").unwrap(), 0);
        assert!(matches!(parse_u16(b""), Err(DecodeErr::BadNumber)));
        assert!(matches!(parse_u16(b"65536"), Err(DecodeErr::BadNumber)));
        assert!(matches!(parse_u16(b"foo"), Err(DecodeErr::BadNumber)));
    }

    #[test]
    fn parse_csv_ints_arity_must_match() {
        assert_eq!(parse_csv_ints::<3>(b"1,2,3").unwrap(), [1, 2, 3]);
        assert_eq!(parse_csv_ints::<2>(b" 0 , -5 ").unwrap(), [0, -5]);
        assert!(matches!(
            parse_csv_ints::<3>(b"1,2"),
            Err(DecodeErr::Malformed)
        ));
        assert!(matches!(
            parse_csv_ints::<2>(b"1,2,3"),
            Err(DecodeErr::Malformed)
        ));
    }

    #[test]
    fn parse_i32_handles_signs() {
        assert_eq!(parse_i32(b"42").unwrap(), 42);
        assert_eq!(parse_i32(b"-42").unwrap(), -42);
        assert_eq!(parse_i32(b" +7 ").unwrap(), 7);
        assert!(matches!(parse_i32(b"--1"), Err(DecodeErr::BadNumber)));
        assert!(matches!(parse_i32(b"-"), Err(DecodeErr::BadNumber)));
    }

    #[test]
    fn parse_quoted_strips_double_quotes() {
        assert_eq!(parse_quoted(b"\"hi\""), b"hi");
        assert_eq!(parse_quoted(b" \"x\" "), b"x");
        assert_eq!(parse_quoted(b"raw"), b"raw");
        assert_eq!(parse_quoted(b"\"\""), b"");
    }

    #[test]
    fn body_after_strips_prefix_and_trims() {
        let input = b"\r\n+CSQ: 14,99\r\nOK\r\n";
        assert_eq!(body_after(input, b"+CSQ:").unwrap(), b"14,99");
    }

    #[test]
    fn body_after_wrong_prefix_errors() {
        assert!(matches!(
            body_after(b"OK\r\n", b"+CSQ:"),
            Err(DecodeErr::WrongPrefix)
        ));
    }

    #[test]
    fn csv_fields_required_optional_done() {
        let mut f = CsvFields::new(b"1, 2,3");
        assert_eq!(f.next_i32().unwrap(), 1);
        assert_eq!(f.next_i32().unwrap(), 2);
        assert_eq!(f.next_i32().unwrap(), 3);
        assert!(f.expect_done().is_ok());
    }

    #[test]
    fn csv_fields_required_runs_out() {
        let mut f = CsvFields::new(b"1");
        assert_eq!(f.next_i32().unwrap(), 1);
        assert!(matches!(f.required(), Err(DecodeErr::Malformed)));
    }

    #[test]
    fn csv_fields_optional_yields_none_after_exhaustion() {
        let mut f = CsvFields::new(b"1,2");
        assert_eq!(f.next_u8().unwrap(), 1);
        assert_eq!(f.opt_u8().unwrap(), Some(2));
        assert_eq!(f.opt_u8().unwrap(), None);
        assert!(f.expect_done().is_ok());
    }

    #[test]
    fn csv_fields_expect_done_rejects_trailing() {
        let mut f = CsvFields::new(b"1,2,3");
        assert_eq!(f.next_u8().unwrap(), 1);
        assert_eq!(f.next_u8().unwrap(), 2);
        assert!(matches!(f.expect_done(), Err(DecodeErr::Malformed)));
    }

    #[test]
    fn csv_fields_u8_overflow_is_bad_number() {
        let mut f = CsvFields::new(b"256");
        assert!(matches!(f.next_u8(), Err(DecodeErr::BadNumber)));
    }

    #[test]
    fn csv_fields_trailing_empty_field_after_comma() {
        // `b"1,"` → ["1", ""]; matches slice::split semantics.
        let mut f = CsvFields::new(b"1,");
        assert_eq!(f.next_i32().unwrap(), 1);
        assert_eq!(f.optional().unwrap(), b"");
        assert_eq!(f.optional(), None);
    }

    #[test]
    fn parse_quoted_hex_u32_handles_empty_and_overflow() {
        assert_eq!(parse_quoted_hex_u32(b"\"01A4\"").unwrap(), Some(0x01A4));
        assert_eq!(parse_quoted_hex_u32(b"\"\"").unwrap(), None);
        assert_eq!(
            parse_quoted_hex_u32(b"\"FFFFFFFF\"").unwrap(),
            Some(u32::MAX)
        );
        assert!(matches!(
            parse_quoted_hex_u32(b"\"100000000\""),
            Err(DecodeErr::BadNumber)
        ));
        assert!(matches!(
            parse_quoted_hex_u32(b"\"xy\""),
            Err(DecodeErr::BadNumber)
        ));
    }
}
