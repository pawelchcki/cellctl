//! `cellctl dump` — host tooling over recorded AT-traffic dump files.
//!
//! Operates on the line-oriented dump format produced by `at-engine`'s
//! `RecordingTransport`:
//!
//! ```text
//! <unix_micros>\t<dir>\t<hex_payload>\n
//! ```
//!
//! where `<dir>` is `R` (modem→host) or `T` (host→modem), and
//! `<hex_payload>` is lowercase hex without separators.
//!
//! Subcommands:
//! - `cut --on=ok-error-boundary <file>` — emit one slice per `OK` /
//!   `ERROR` / `+CME ERROR:` / `+CMS ERROR:` final result code.
//! - `cut --command=<prefix> <file>` — emit one slice per matching TX
//!   command.
//! - `grep <pattern> <file>` — pass through lines whose decoded payload
//!   contains `pattern` as a substring.
//! - `redact --field=imsi|apn-password|serving-cell|all <file>` — rewrite
//!   the named field(s) inside the decoded payload, then re-encode.
//!   `serving-cell` scrubs TAC / cell_id / PLMN / operator-alpha from
//!   `+CEREG:` / `+CGREG:` / `+C5GREG:` / `+COPS:` / `+EONSNWNAME:` lines.
//!   `all` chains every known field for safe-to-share fixture preparation.
//!
//! `<file>` is required; the binary is `no_std` + `nolibc-rt` and has no
//! buffered stdin reader, so stdin input would need that piece first.
//! Writes go to stdout. Exits 64 on usage errors and 65 on dump-format
//! malformation — either at parse time (unknown direction byte, bad
//! timestamp, odd-length hex) or at redact time (a `+CGDCONT=` / `+CIMI:`
//! line the redactor cannot safely scrub). Malformed records are reported
//! per-line on stderr so a corrupted slice cannot silently leak the field
//! we were asked to scrub.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use at_engine::dump::{hex_decode, hex_encode, Direction};
use rustix::fs::{Mode, OFlags};

const USAGE: &str = "\
usage: cellctl dump <subcommand> [options...] <file>

subcommands:
  cut    --on=ok-error-boundary | --command=<prefix>
  grep   <pattern>
  redact --field=imsi|apn-password|serving-cell|sms-body|msisdn|all
";

pub fn dispatch(args: Vec<String>) -> i32 {
    let mut iter = args.into_iter();
    let sub = match iter.next() {
        Some(s) => s,
        None => {
            nolibc_rt::eprintln!("{USAGE}");
            return 64;
        }
    };
    let rest: Vec<String> = iter.collect();
    match sub.as_str() {
        "cut" => cut(rest),
        "grep" => grep(rest),
        "redact" => redact(rest),
        "--help" | "-h" | "help" => {
            nolibc_rt::println!("{USAGE}");
            0
        }
        other => {
            nolibc_rt::eprintln!("dump: unknown subcommand: {other}");
            nolibc_rt::eprintln!("{USAGE}");
            64
        }
    }
}

// --- Subcommand handlers -----------------------------------------------------

/// Mutually exclusive "where to cut" — parsed once at arg time so the
/// "exactly one of" XOR check is replaced by construction-by-cases.
enum CutMode {
    OkErrorBoundary,
    Command(String),
}

fn cut(args: Vec<String>) -> i32 {
    let mut on_boundary = false;
    let mut command_prefix: Option<String> = None;
    let mut path: Option<String> = None;
    for arg in args {
        if arg == "--on=ok-error-boundary" {
            on_boundary = true;
        } else if let Some(v) = arg.strip_prefix("--command=") {
            command_prefix = Some(v.to_string());
        } else if path.is_none() {
            path = Some(arg);
        } else {
            nolibc_rt::eprintln!("cut: unexpected argument: {arg}");
            return 64;
        }
    }
    let mode = match (on_boundary, command_prefix) {
        (true, None) => CutMode::OkErrorBoundary,
        (false, Some(p)) if !p.is_empty() => CutMode::Command(p),
        (false, Some(_)) => {
            nolibc_rt::eprintln!("cut: --command=<prefix> must be non-empty");
            return 64;
        }
        _ => {
            // Both flags or neither: the caller has not specified a
            // unique mode. Always rejected — silent empty output would
            // hide the misuse.
            nolibc_rt::eprintln!(
                "cut: specify exactly one of --on=ok-error-boundary or --command=<prefix>"
            );
            return 64;
        }
    };
    let bytes = match read_input(path.as_deref()) {
        Ok(b) => b,
        Err(code) => return code,
    };
    let ParseOutcome { lines, malformed } = parse_lines(&bytes);
    let slices = match mode {
        CutMode::OkErrorBoundary => cut_on_ok_error(&lines),
        CutMode::Command(p) => cut_on_command(&lines, p.as_bytes()),
    };
    for (i, slice) in slices.iter().enumerate() {
        nolibc_rt::println!("=== slice {i} ===");
        for line in slice {
            nolibc_rt::println!("{}", encode_line(line));
        }
    }
    if malformed > 0 {
        nolibc_rt::eprintln!("cut: {malformed} line(s) skipped due to malformation");
        return 65;
    }
    0
}

fn grep(args: Vec<String>) -> i32 {
    let mut iter = args.into_iter();
    let pattern = match iter.next() {
        Some(p) => p,
        None => {
            nolibc_rt::eprintln!("grep: missing <pattern>");
            return 64;
        }
    };
    let path = iter.next();
    if iter.next().is_some() {
        nolibc_rt::eprintln!("grep: too many arguments");
        return 64;
    }
    if pattern.is_empty() {
        nolibc_rt::eprintln!("grep: empty pattern");
        return 64;
    }
    let bytes = match read_input(path.as_deref()) {
        Ok(b) => b,
        Err(code) => return code,
    };
    let ParseOutcome { lines, malformed } = parse_lines(&bytes);
    let needle = pattern.as_bytes();
    for line in lines {
        if contains_subslice(&line.payload, needle) {
            nolibc_rt::println!("{}", encode_line(&line));
        }
    }
    if malformed > 0 {
        nolibc_rt::eprintln!("grep: {malformed} line(s) skipped due to malformation");
        return 65;
    }
    0
}

/// Field selector for `redact --field=`. Parsed once at arg time so the
/// dispatch is exhaustive — there is no `_ => no-op` arm that could
/// silently leak PII when a future caller passes an unknown field.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum RedactField {
    Imsi,
    ApnPassword,
    SmsBody,
    Msisdn,
    /// TAC / cell_id / PLMN / operator-alpha across the network-registration
    /// and operator-selection info lines.
    ServingCell,
    /// Chain every known redactor so fixtures land safe-to-commit in one
    /// pass.
    All,
}

impl RedactField {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "imsi" => Some(Self::Imsi),
            "apn-password" => Some(Self::ApnPassword),
            "sms-body" => Some(Self::SmsBody),
            "msisdn" => Some(Self::Msisdn),
            "serving-cell" => Some(Self::ServingCell),
            "all" => Some(Self::All),
            _ => None,
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
enum RedactErr {
    /// `+CIMI:` value was empty / had no digits / had no closing quote.
    MalformedCimiValue,
    /// `+CMGL:` / `+CMGR:` info line was followed by a non-hex blob the
    /// sms redactor refused.
    SmsPduMalformed,
    /// A serving-cell info line had an opening `"` with no matching close.
    /// A malformed quoted field is treated as a leak risk, not a
    /// pass-through, so a corrupted capture surfaces loudly.
    ServingCellUnclosedQuote,
}

impl RedactErr {
    fn message(&self) -> &'static str {
        match self {
            Self::MalformedCimiValue => "+CIMI: value is malformed (empty or unclosed quote)",
            Self::SmsPduMalformed => "+CMGL:/+CMGR: PDU hex payload could not be parsed",
            Self::ServingCellUnclosedQuote => "serving-cell info line has an unclosed quoted field",
        }
    }
}

fn redact(args: Vec<String>) -> i32 {
    let mut field_arg: Option<String> = None;
    let mut path: Option<String> = None;
    for arg in args {
        if let Some(v) = arg.strip_prefix("--field=") {
            field_arg = Some(v.to_string());
        } else if path.is_none() {
            path = Some(arg);
        } else {
            nolibc_rt::eprintln!("redact: unexpected argument: {arg}");
            return 64;
        }
    }
    let field = match field_arg.as_deref().and_then(RedactField::parse) {
        Some(f) => f,
        None => {
            nolibc_rt::eprintln!("redact: --field=imsi|apn-password|sms-body|msisdn required");
            return 64;
        }
    };
    let bytes = match read_input(path.as_deref()) {
        Ok(b) => b,
        Err(code) => return code,
    };
    let ParseOutcome {
        lines,
        mut malformed,
    } = parse_lines(&bytes);
    for (idx, mut line) in lines.into_iter().enumerate() {
        match redact_payload(&line.payload, field) {
            Ok(p) => line.payload = p,
            Err(e) => {
                malformed += 1;
                nolibc_rt::eprintln!("redact: line {}: {}", idx + 1, e.message());
                // Don't emit the line: passing the un-redacted bytes
                // through on a malformed match risks leaking the field
                // we were asked to scrub.
                continue;
            }
        }
        nolibc_rt::println!("{}", encode_line(&line));
    }
    if malformed > 0 {
        nolibc_rt::eprintln!("redact: {malformed} line(s) skipped due to malformation");
        return 65;
    }
    0
}

// --- Format types and parser -------------------------------------------------

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DumpLine {
    pub ts_micros: u64,
    pub dir: Direction,
    pub payload: Vec<u8>,
}

/// Outcome of `parse_lines` — the parsed lines plus the count of input
/// records that failed parsing so callers must acknowledge corruption
/// rather than silently emit a partial result.
pub struct ParseOutcome {
    pub lines: Vec<DumpLine>,
    /// Number of non-empty input lines that failed to parse (bad
    /// timestamp, unknown direction byte, odd-length hex, …).
    pub malformed: u32,
}

fn parse_lines(bytes: &[u8]) -> ParseOutcome {
    let mut lines = Vec::new();
    let mut malformed = 0u32;
    for (idx, raw) in bytes.split(|&b| b == b'\n').enumerate() {
        if raw.is_empty() {
            continue;
        }
        match parse_line(raw) {
            Some(l) => lines.push(l),
            None => {
                malformed += 1;
                nolibc_rt::eprintln!("dump: line {}: malformed record (skipped)", idx + 1);
            }
        }
    }
    ParseOutcome { lines, malformed }
}

fn parse_line(raw: &[u8]) -> Option<DumpLine> {
    let mut parts = raw.split(|&b| b == b'\t');
    let ts = parts.next()?;
    let dir = parts.next()?;
    let hex = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let ts_str = core::str::from_utf8(ts).ok()?;
    let ts_micros: u64 = ts_str.parse().ok()?;
    let dir = match dir {
        b"R" => Direction::Rx,
        b"T" => Direction::Tx,
        _ => return None,
    };
    let payload = hex_decode(hex)?;
    Some(DumpLine {
        ts_micros,
        dir,
        payload,
    })
}

fn encode_line(line: &DumpLine) -> String {
    format!(
        "{}\t{}\t{}",
        line.ts_micros,
        line.dir.as_char(),
        hex_encode(&line.payload)
    )
}

// --- Cut implementations -----------------------------------------------------

fn cut_on_ok_error(lines: &[DumpLine]) -> Vec<Vec<DumpLine>> {
    let mut slices: Vec<Vec<DumpLine>> = Vec::new();
    let mut current: Vec<DumpLine> = Vec::new();
    for line in lines {
        current.push(line.clone());
        if line.dir == Direction::Rx && contains_final_result(&line.payload) {
            slices.push(core::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        slices.push(current);
    }
    slices
}

fn cut_on_command(lines: &[DumpLine], needle: &[u8]) -> Vec<Vec<DumpLine>> {
    let mut slices: Vec<Vec<DumpLine>> = Vec::new();
    let mut current: Vec<DumpLine> = Vec::new();
    for line in lines {
        let matches_tx = line.dir == Direction::Tx && contains_subslice(&line.payload, needle);
        if matches_tx && !current.is_empty() {
            slices.push(core::mem::take(&mut current));
        }
        current.push(line.clone());
    }
    if !current.is_empty() {
        slices.push(current);
    }
    slices
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// Per-line scan for a final result code. Mirrors `at-engine::session`'s
/// `final_result_code` invariant on already-recorded buffers — each
/// candidate is a complete line bounded by `\n` or buffer end (the
/// recorded payloads are post-hoc, so a tail without `\n` is a complete
/// line in this context, unlike the streaming engine where the reader
/// would still be advancing).
fn contains_final_result(payload: &[u8]) -> bool {
    for raw in payload.split(|&b| b == b'\n') {
        let line = trim_crlf(raw);
        if line == b"OK"
            || line == b"ERROR"
            || line.starts_with(b"+CME ERROR:")
            || line.starts_with(b"+CMS ERROR:")
        {
            return true;
        }
    }
    false
}

fn trim_crlf(buf: &[u8]) -> &[u8] {
    let mut end = buf.len();
    while end > 0 && (buf[end - 1] == b'\r' || buf[end - 1] == b'\n') {
        end -= 1;
    }
    &buf[..end]
}

// --- Redaction --------------------------------------------------------------

fn redact_payload(payload: &[u8], field: RedactField) -> Result<Vec<u8>, RedactErr> {
    match field {
        RedactField::Imsi => redact_cimi(payload),
        RedactField::ApnPassword => redact_apn_password(payload),
        RedactField::SmsBody => redact_sms_pdu(payload, crate::sms::redact::SmsRedactField::Body),
        RedactField::Msisdn => redact_sms_pdu(payload, crate::sms::redact::SmsRedactField::Msisdn),
        RedactField::ServingCell => redact_serving_cell(payload),
        RedactField::All => {
            // Chain in a stable order so the contract of `--field=all` is
            // independent of the enum's declaration order.
            let p = redact_cimi(payload)?;
            let p = redact_apn_password(&p)?;
            let p = redact_serving_cell(&p)?;
            let p = redact_sms_pdu(&p, crate::sms::redact::SmsRedactField::Body)?;
            redact_sms_pdu(&p, crate::sms::redact::SmsRedactField::Msisdn)
        }
    }
}

/// Info-line prefixes whose quoted fields identify the serving cell or
/// operator. The list is allow-listed rather than wildcarded so a future
/// vendor URC carrying a quoted name has to be opted in explicitly — a
/// stray match would replace a benign quoted field with `REDACTED` and
/// break round-trip semantics for unrelated callers.
const SERVING_CELL_PREFIXES: &[&[u8]] = &[
    b"+CEREG:",
    b"+CGREG:",
    b"+C5GREG:",
    b"+COPS:",
    b"+EONSNWNAME:",
];

/// Replace every non-empty quoted field on each serving-cell info line
/// with `"REDACTED"`. Empty quoted fields (the unregistered shape
/// `"",""`) are preserved verbatim — collapsing them would change the
/// semantics from "no value" to "redacted value present" and lie to the
/// reader. Multi-URC payloads (a single read that surfaced several
/// `+CEREG:` lines in one chunk) are handled line-by-line.
fn redact_serving_cell(payload: &[u8]) -> Result<Vec<u8>, RedactErr> {
    let mut out = Vec::with_capacity(payload.len());
    let mut i = 0;
    while i < payload.len() {
        // Span up to and including the next `\n` (or EOF) so the trailing
        // `\r\n` round-trips intact.
        let line_end = payload[i..]
            .iter()
            .position(|&b| b == b'\n')
            .map(|p| i + p + 1)
            .unwrap_or(payload.len());
        let span = &payload[i..line_end];
        let body = trim_crlf(span);
        let trail = &span[body.len()..];

        let trimmed = trim_leading_ws(body);
        let is_serving_cell_line = SERVING_CELL_PREFIXES.iter().any(|p| trimmed.starts_with(p));

        if is_serving_cell_line {
            // Preserve any leading whitespace verbatim, then rewrite the
            // body so the column layout stays close to the original.
            let lead_len = body.len() - trimmed.len();
            out.extend_from_slice(&body[..lead_len]);
            out.extend_from_slice(&redact_quoted_fields(trimmed)?);
        } else {
            out.extend_from_slice(body);
        }
        out.extend_from_slice(trail);
        i = line_end;
    }
    Ok(out)
}

fn trim_leading_ws(buf: &[u8]) -> &[u8] {
    let mut start = 0;
    while start < buf.len() && (buf[start] == b' ' || buf[start] == b'\t') {
        start += 1;
    }
    &buf[start..]
}

fn redact_quoted_fields(line: &[u8]) -> Result<Vec<u8>, RedactErr> {
    let mut out = Vec::with_capacity(line.len());
    let mut i = 0;
    while i < line.len() {
        if line[i] != b'"' {
            out.push(line[i]);
            i += 1;
            continue;
        }
        let body_start = i + 1;
        let close_offset = line[body_start..]
            .iter()
            .position(|&b| b == b'"')
            .ok_or(RedactErr::ServingCellUnclosedQuote)?;
        let body_end = body_start + close_offset;
        if body_end == body_start {
            // Empty quoted field — keep as `""` so unregistered rows do
            // not pretend to carry a redacted identifier.
            out.extend_from_slice(b"\"\"");
        } else {
            out.extend_from_slice(b"\"REDACTED\"");
        }
        i = body_end + 1;
    }
    Ok(out)
}

/// IMSI is 14 or 15 decimal digits (3GPP TS 23.003 §2.2): MCC (3) + MNC
/// (2 or 3) + MSIN (9 or 10). Any digit run shorter or longer is not an
/// IMSI and is left alone.
const IMSI_MIN_DIGITS: usize = 14;
const IMSI_MAX_DIGITS: usize = 15;

/// Rewrite IMSI occurrences inside `payload`. Three shapes are matched:
///
/// 1. `+CIMI: <digits>` — the "info-line-style" form some host helpers
///    construct (the prefix is not actually part of the standard response).
/// 2. `+CIMI: "<digits>"` — quoted variant the standard does not require
///    but some vendor stacks emit.
/// 3. A bare 14/15-digit run on its own line — the actual FM350 / 27.007
///    response shape (`\r\n123456789012345\r\nOK\r\n`).
///
/// All occurrences in `payload` are redacted (not just the first), so a
/// dual-PDP setup or any record carrying multiple `+CIMI:` info-lines is
/// fully scrubbed. A `+CIMI:` prefix with an empty value or non-digit
/// content inside its quotes is treated as malformed rather than passed
/// through, so a corrupted capture is loud.
fn redact_cimi(payload: &[u8]) -> Result<Vec<u8>, RedactErr> {
    let prefix = b"+CIMI: ";
    let mut intermediate = Vec::with_capacity(payload.len());
    let mut cursor = 0;
    while let Some(rel) = payload[cursor..]
        .windows(prefix.len())
        .position(|w| w == prefix)
    {
        let start = cursor + rel;
        intermediate.extend_from_slice(&payload[cursor..start + prefix.len()]);
        let consumed = redact_cimi_value(&payload[start + prefix.len()..], &mut intermediate)?;
        cursor = start + prefix.len() + consumed;
    }
    intermediate.extend_from_slice(&payload[cursor..]);
    Ok(redact_bare_imsi(&intermediate))
}

/// Handle the value immediately after a `+CIMI: ` prefix. Writes the
/// redacted form into `out` and returns how many bytes of `rest` were
/// consumed.
fn redact_cimi_value(rest: &[u8], out: &mut Vec<u8>) -> Result<usize, RedactErr> {
    if rest.first() == Some(&b'"') {
        let body = &rest[1..];
        let Some(close) = body.iter().position(|&b| b == b'"') else {
            return Err(RedactErr::MalformedCimiValue);
        };
        if close == 0 {
            return Err(RedactErr::MalformedCimiValue);
        }
        // Bytes between the digits and the closing quote must themselves
        // be digits. Anything else (whitespace, `\r`, junk) is malformed:
        // dropping those bytes would mutate a non-secret span and hide a
        // corrupted capture. Fail loud instead.
        if !body[..close].iter().all(|b| b.is_ascii_digit()) {
            return Err(RedactErr::MalformedCimiValue);
        }
        out.push(b'"');
        out.extend_from_slice(b"REDACTED");
        out.push(b'"');
        Ok(1 + close + 1)
    } else {
        let end = rest
            .iter()
            .position(|&b| !b.is_ascii_digit())
            .unwrap_or(rest.len());
        if end == 0 {
            return Err(RedactErr::MalformedCimiValue);
        }
        out.extend_from_slice(b"REDACTED");
        Ok(end)
    }
}

/// Scan for bare 14/15-digit IMSI runs at line boundaries and replace each
/// run with the redaction marker. A run is anchored either at start of
/// payload or right after a `\n`, and bounded either by `\n`/`\r\n` or
/// by end of payload (the recorder chunks per-read, so the trailing
/// newline can land in the next record). The SOF/EOF cases matter — a
/// truncated capture whose final bytes are the IMSI and a recording
/// that begins mid-frame both look like "digits next to the buffer
/// edge", and silently leaking either would defeat the redactor's
/// contract.
fn redact_bare_imsi(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len());
    let mut i = 0;
    if let Some(end) = imsi_run_at(payload, 0) {
        out.extend_from_slice(b"REDACTED");
        i = end;
    }
    while i < payload.len() {
        out.push(payload[i]);
        if payload[i] == b'\n' {
            if let Some(end) = imsi_run_at(payload, i + 1) {
                out.extend_from_slice(b"REDACTED");
                i = end;
                continue;
            }
        }
        i += 1;
    }
    out
}

fn imsi_run_at(payload: &[u8], start: usize) -> Option<usize> {
    if start >= payload.len() {
        return None;
    }
    let mut end = start;
    while end < payload.len() && payload[end].is_ascii_digit() {
        end += 1;
    }
    let digits = end - start;
    if !(IMSI_MIN_DIGITS..=IMSI_MAX_DIGITS).contains(&digits) {
        return None;
    }
    // A trailing `\r` followed by either `\n` or end-of-payload counts
    // as a boundary — captures truncated mid-CRLF must still scrub.
    let bounded = end == payload.len()
        || payload[end] == b'\n'
        || (payload[end] == b'\r' && (end + 1 == payload.len() || payload[end + 1] == b'\n'));
    if bounded {
        Some(end)
    } else {
        None
    }
}

/// `+CGDCONT=<cid>,<pdp>,<apn>,<addr>,<dcomp>,<hcomp>,<auth>,<user>,<pass>`
/// — when present, the password is the 9th field, bounded by the 8th and
/// 9th unquoted commas (or end-of-line). Every `+CGDCONT=` line in the
/// payload is processed: a record carrying two PDP setups must scrub both
/// passwords, and missing the second silently leaks a real secret.
///
/// Lines with fewer than 8 unquoted commas don't carry a password field
/// at all (`AT+CGDCONT=1,"IP"` and `AT+CGDCONT=1,"IP","internet"` are
/// valid short-form setters), so they pass through unchanged — there is
/// no secret to scrub.
fn redact_apn_password(payload: &[u8]) -> Result<Vec<u8>, RedactErr> {
    let prefix = b"+CGDCONT=";
    let mut out = Vec::with_capacity(payload.len());
    let mut cursor = 0;
    while let Some(rel) = payload[cursor..]
        .windows(prefix.len())
        .position(|w| w == prefix)
    {
        let start = cursor + rel;
        out.extend_from_slice(&payload[cursor..start + prefix.len()]);
        let body_start = start + prefix.len();
        let body = &payload[body_start..];
        let line_end = body
            .iter()
            .position(|&b| b == b'\r' || b == b'\n')
            .unwrap_or(body.len());
        let line = &body[..line_end];

        let mut commas: Vec<usize> = Vec::new();
        let mut in_quote = false;
        for (i, &b) in line.iter().enumerate() {
            if b == b'"' {
                in_quote = !in_quote;
            } else if b == b',' && !in_quote {
                commas.push(i);
            }
        }
        if commas.len() < 8 {
            // Short-form setter (e.g. `AT+CGDCONT=1,"IP"`) — no password
            // field to scrub. Emit the rest of the line verbatim.
            out.extend_from_slice(line);
        } else {
            let pwd_start = commas[7] + 1;
            let pwd_end = commas.get(8).copied().unwrap_or(line.len());
            let pwd_field = &line[pwd_start..pwd_end];
            out.extend_from_slice(&line[..pwd_start]);
            if pwd_field.first() == Some(&b'"')
                && pwd_field.last() == Some(&b'"')
                && pwd_field.len() >= 2
            {
                out.extend_from_slice(b"\"REDACTED\"");
            } else {
                out.extend_from_slice(b"REDACTED");
            }
            out.extend_from_slice(&line[pwd_end..]);
        }
        cursor = body_start + line_end;
    }
    out.extend_from_slice(&payload[cursor..]);
    Ok(out)
}

/// Replace SMS PDU hex blobs that follow a `+CMGL:` / `+CMGR:` / `+CMT:`
/// / `+CDS:` info line. Bytes outside such blobs are passed through
/// unchanged. Fails closed on a non-empty non-hex line in PDU position —
/// since this is a safety tool, we'd rather error than silently leak SMS
/// content from a malformed capture.
fn redact_sms_pdu(
    payload: &[u8],
    field: crate::sms::redact::SmsRedactField,
) -> Result<Vec<u8>, RedactErr> {
    let mut out = Vec::with_capacity(payload.len());
    let mut expect_pdu = false;
    for raw in payload.split_inclusive(|&b| b == b'\n') {
        let trimmed = trim_crlf(raw);
        if expect_pdu && !trimmed.is_empty() {
            if !is_hex_only(trimmed) {
                // Modem variants sometimes wrap or annotate the PDU line;
                // treating that as a passthrough would leak unredacted
                // bytes, so refuse instead.
                return Err(RedactErr::SmsPduMalformed);
            }
            match crate::sms::redact::redact_pdu_hex(trimmed, field) {
                Some(redacted) => {
                    out.extend_from_slice(redacted.as_bytes());
                    let tail_start = trimmed.len();
                    out.extend_from_slice(&raw[tail_start..]);
                }
                None => return Err(RedactErr::SmsPduMalformed),
            }
            expect_pdu = false;
            continue;
        }
        out.extend_from_slice(raw);
        // Empty lines preserve `expect_pdu` so a blank between the info
        // line and the hex blob (some firmwares insert one) doesn't drop
        // the redaction.
        if !trimmed.is_empty() {
            expect_pdu = trimmed.starts_with(b"+CMGL:")
                || trimmed.starts_with(b"+CMGR:")
                || trimmed.starts_with(b"+CMT:")
                || trimmed.starts_with(b"+CDS:");
        }
    }
    Ok(out)
}

fn is_hex_only(line: &[u8]) -> bool {
    !line.is_empty() && line.iter().all(|&b| b.is_ascii_hexdigit())
}

// --- File I/O ----------------------------------------------------------------

fn read_input(path: Option<&str>) -> Result<Vec<u8>, i32> {
    let Some(path) = path else {
        nolibc_rt::eprintln!("dump: <file> is required (stdin not supported)");
        return Err(64);
    };
    let fd = match rustix::fs::open(path, OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty()) {
        Ok(f) => f,
        Err(e) => {
            nolibc_rt::eprintln!("dump: open {}: errno {}", path, e.raw_os_error());
            return Err(2);
        }
    };
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match rustix::io::read(&fd, &mut buf) {
            Ok(0) => break,
            Ok(n) => out.extend_from_slice(&buf[..n]),
            Err(rustix::io::Errno::INTR) => continue,
            Err(e) => {
                nolibc_rt::eprintln!("dump: read {}: errno {}", path, e.raw_os_error());
                return Err(2);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn line(ts: u64, dir: Direction, payload: &[u8]) -> DumpLine {
        DumpLine {
            ts_micros: ts,
            dir,
            payload: payload.to_vec(),
        }
    }

    #[test]
    fn parse_round_trip() {
        let l = line(123, Direction::Tx, b"AT+CSQ\r");
        let encoded = encode_line(&l);
        let decoded = parse_line(encoded.as_bytes()).expect("parse");
        assert_eq!(decoded, l);
    }

    #[test]
    fn parse_rejects_unknown_direction() {
        let bad = b"123\tX\t4154";
        assert!(parse_line(bad).is_none());
    }

    #[test]
    fn cut_on_ok_error_slices_at_each_ok() {
        let lines = vec![
            line(1, Direction::Tx, b"AT+CSQ\r"),
            line(2, Direction::Rx, b"\r\n+CSQ: 1,2\r\nOK\r\n"),
            line(3, Direction::Tx, b"AT+CESQ\r"),
            line(4, Direction::Rx, b"\r\n+CESQ: 99\r\nOK\r\n"),
        ];
        let slices = cut_on_ok_error(&lines);
        assert_eq!(slices.len(), 2);
        assert_eq!(slices[0].len(), 2);
        assert_eq!(slices[1].len(), 2);
    }

    #[test]
    fn cut_on_ok_error_slices_at_cme_error() {
        let lines = vec![
            line(1, Direction::Tx, b"AT+UNKNOWN\r"),
            line(2, Direction::Rx, b"\r\n+CME ERROR: 4\r\n"),
            line(3, Direction::Tx, b"AT+CSQ\r"),
            line(4, Direction::Rx, b"\r\n+CSQ: 1,2\r\nOK\r\n"),
        ];
        let slices = cut_on_ok_error(&lines);
        assert_eq!(slices.len(), 2);
    }

    #[test]
    fn cut_on_ok_error_slices_at_cms_error() {
        let lines = vec![
            line(1, Direction::Tx, b"AT+CMGS=1\r"),
            line(2, Direction::Rx, b"\r\n+CMS ERROR: 304\r\n"),
        ];
        let slices = cut_on_ok_error(&lines);
        assert_eq!(slices.len(), 1);
    }

    #[test]
    fn cut_on_ok_error_slices_at_bare_error() {
        let lines = vec![
            line(1, Direction::Tx, b"AT+JUNK\r"),
            line(2, Direction::Rx, b"\r\nERROR\r\n"),
        ];
        let slices = cut_on_ok_error(&lines);
        assert_eq!(slices.len(), 1);
    }

    #[test]
    fn cut_on_ok_error_leaves_open_tail() {
        let lines = vec![
            line(1, Direction::Tx, b"AT+CSQ\r"),
            line(2, Direction::Rx, b"\r\n+CSQ: 1,2\r\nOK\r\n"),
            line(3, Direction::Tx, b"AT+CESQ\r"),
        ];
        let slices = cut_on_ok_error(&lines);
        assert_eq!(slices.len(), 2);
        assert_eq!(slices[1][0].payload, b"AT+CESQ\r");
    }

    #[test]
    fn cut_on_command_starts_each_slice_at_matching_tx() {
        let lines = vec![
            line(1, Direction::Tx, b"AT+CSQ\r"),
            line(2, Direction::Rx, b"\r\n+CSQ: 1,2\r\nOK\r\n"),
            line(3, Direction::Tx, b"AT+CESQ\r"),
            line(4, Direction::Rx, b"\r\nOK\r\n"),
        ];
        let slices = cut_on_command(&lines, b"AT+CESQ");
        assert_eq!(slices.len(), 2);
        assert_eq!(slices[0].len(), 2);
        assert_eq!(slices[1][0].payload, b"AT+CESQ\r");
    }

    #[test]
    fn redact_imsi_replaces_quoted_value() {
        let payload = b"\r\n+CIMI: \"123456789012345\"\r\nOK\r\n";
        let out = redact_payload(payload, RedactField::Imsi).expect("ok");
        assert!(!contains_subslice(&out, b"123456789012345"));
        assert!(contains_subslice(&out, b"REDACTED"));
    }

    #[test]
    fn redact_imsi_replaces_bare_digits() {
        let payload = b"\r\n+CIMI: 123456789012345\r\nOK\r\n";
        let out = redact_payload(payload, RedactField::Imsi).expect("ok");
        assert!(!contains_subslice(&out, b"123456789012345"));
        assert!(contains_subslice(&out, b"REDACTED"));
    }

    #[test]
    fn redact_imsi_bare_digits_at_payload_end() {
        // RecordingTransport chunks per-read, so a payload can legitimately
        // end on the IMSI digits with no trailing `\n` in this record.
        // Without an EOF-as-boundary case the redactor silently leaks.
        let payload = b"\r\n+CIMI:\n123456789012345";
        let out = redact_payload(payload, RedactField::Imsi).expect("ok");
        assert!(
            !contains_subslice(&out, b"123456789012345"),
            "IMSI leaked at end of payload: {:?}",
            core::str::from_utf8(&out).unwrap_or("<non-utf8>")
        );
        assert!(contains_subslice(&out, b"REDACTED"));
    }

    #[test]
    fn redact_imsi_empty_value_is_error() {
        // No digits and no quote — a truncated capture.
        let payload = b"\r\n+CIMI: \r\nOK\r\n";
        assert_eq!(
            redact_payload(payload, RedactField::Imsi),
            Err(RedactErr::MalformedCimiValue)
        );
    }

    #[test]
    fn redact_imsi_unclosed_quote_is_error() {
        let payload = b"\r\n+CIMI: \"123\r\nOK\r\n";
        assert_eq!(
            redact_payload(payload, RedactField::Imsi),
            Err(RedactErr::MalformedCimiValue)
        );
    }

    #[test]
    fn redact_imsi_thirteen_digit_run_is_left_alone() {
        // Below IMSI_MIN_DIGITS — could be an MSISDN, sequence number,
        // anything. The whole point of the digit-window check is that we
        // don't paint over unrelated numbers.
        let payload = b"\r\n1234567890123\r\nOK\r\n";
        let out = redact_payload(payload, RedactField::Imsi).expect("ok");
        assert_eq!(out, payload.to_vec());
    }

    #[test]
    fn redact_imsi_sixteen_digit_run_is_left_alone() {
        // Above IMSI_MAX_DIGITS — looks more like a card PAN than an IMSI.
        let payload = b"\r\n1234567890123456\r\nOK\r\n";
        let out = redact_payload(payload, RedactField::Imsi).expect("ok");
        assert_eq!(out, payload.to_vec());
    }

    #[test]
    fn redact_imsi_at_start_of_payload() {
        // Recording that begins mid-frame — first bytes are digits with
        // no leading `\n`. Must still redact.
        let payload = b"123456789012345\r\nOK\r\n";
        let out = redact_payload(payload, RedactField::Imsi).expect("ok");
        assert!(!contains_subslice(&out, b"123456789012345"));
        assert!(contains_subslice(&out, b"REDACTED"));
    }

    #[test]
    fn redact_imsi_at_end_of_payload_without_newline() {
        // Truncated capture — last bytes are the IMSI with no trailing
        // `\r\n`. Must still redact.
        let payload = b"\r\n123456789012345";
        let out = redact_payload(payload, RedactField::Imsi).expect("ok");
        assert!(!contains_subslice(&out, b"123456789012345"));
        assert!(contains_subslice(&out, b"REDACTED"));
    }

    #[test]
    fn redact_imsi_with_trailing_cr_only() {
        // `\r` at end-of-payload (truncated CRLF) must still bound the run.
        let payload = b"\r\n123456789012345\r";
        let out = redact_payload(payload, RedactField::Imsi).expect("ok");
        assert!(!contains_subslice(&out, b"123456789012345"));
    }

    #[test]
    fn redact_imsi_is_idempotent() {
        // Running the redactor twice must not mangle the marker — a
        // future regex tweak that lets `REDACTED` itself match would be
        // caught here.
        let payload = b"\r\n123456789012345\r\nOK\r\n";
        let once = redact_payload(payload, RedactField::Imsi).expect("first pass");
        let twice = redact_payload(&once, RedactField::Imsi).expect("second pass");
        assert_eq!(once, twice);
    }

    #[test]
    fn redact_apn_password_replaces_quoted_field() {
        let payload = b"AT+CGDCONT=1,\"IP\",\"internet\",\"\",0,0,0,\"alice\",\"hunter2\"\r";
        let out = redact_payload(payload, RedactField::ApnPassword).expect("ok");
        assert!(!contains_subslice(&out, b"hunter2"));
        assert!(contains_subslice(&out, b"REDACTED"));
        // User field "alice" must be untouched.
        assert!(contains_subslice(&out, b"alice"));
    }

    #[test]
    fn redact_apn_password_short_form_passes_through() {
        // `AT+CGDCONT=1,"IP","internet",""` is a valid short-form
        // setter without a password field — pass through unchanged.
        let payload = b"AT+CGDCONT=1,\"IP\",\"internet\",\"\"\r";
        let out = redact_payload(payload, RedactField::ApnPassword).expect("ok");
        assert_eq!(out, payload);
    }

    #[test]
    fn redact_apn_password_unrelated_line_passes_through() {
        let payload = b"\r\n+CSQ: 1,2\r\nOK\r\n";
        let out = redact_payload(payload, RedactField::ApnPassword).expect("ok");
        assert_eq!(out, payload.to_vec());
    }

    #[test]
    fn redact_apn_password_unquoted_bare_password_replaced() {
        // Some captures don't quote the password field. Without coverage the
        // `pwd_field.first()==Some(&b'"')` branch silently fell through to the
        // unquoted arm; this test pins the bare password is fully scrubbed.
        let payload = b"AT+CGDCONT=1,\"IP\",\"internet\",\"\",0,0,0,alice,bare_secret\r";
        let out = redact_payload(payload, RedactField::ApnPassword).expect("ok");
        assert!(
            !contains_subslice(&out, b"bare_secret"),
            "bare password leaked: {:?}",
            core::str::from_utf8(&out).unwrap_or("<non-utf8>")
        );
        assert!(contains_subslice(&out, b"REDACTED"));
        // User field "alice" must be untouched.
        assert!(contains_subslice(&out, b"alice"));
    }

    #[test]
    fn redact_apn_password_redacts_every_cgdcont_in_payload() {
        // Dual-PDP setup: one record can carry two `+CGDCONT=` writes. The
        // single-windows().position() variant only redacted the first match
        // and silently leaked the second password.
        let payload = b"AT+CGDCONT=1,\"IP\",\"a\",\"\",0,0,0,\"u1\",\"first_secret\"\r\n\
              AT+CGDCONT=2,\"IP\",\"b\",\"\",0,0,0,\"u2\",\"second_secret\"\r\n";
        let out = redact_payload(payload, RedactField::ApnPassword).expect("ok");
        assert!(
            !contains_subslice(&out, b"first_secret"),
            "first password leaked"
        );
        assert!(
            !contains_subslice(&out, b"second_secret"),
            "second password leaked"
        );
    }

    #[test]
    fn redact_imsi_redacts_every_cimi_prefix_in_payload() {
        // Two `+CIMI:` info-lines in one record — both must be redacted.
        let payload = b"\r\n+CIMI: 111111111111111\r\n+CIMI: 222222222222222\r\n";
        let out = redact_payload(payload, RedactField::Imsi).expect("ok");
        assert!(
            !contains_subslice(&out, b"111111111111111"),
            "first IMSI leaked"
        );
        assert!(
            !contains_subslice(&out, b"222222222222222"),
            "second IMSI leaked"
        );
    }

    #[test]
    fn redact_imsi_bare_digits_at_payload_start() {
        // `RecordingTransport` chunks per-read: the leading `\r\n` can land
        // in the previous record, leaving the IMSI at offset 0 of this one.
        // Without start-of-payload as a valid run anchor the redactor leaks.
        let payload = b"123456789012345\r\nOK\r\n";
        let out = redact_payload(payload, RedactField::Imsi).expect("ok");
        assert!(
            !contains_subslice(&out, b"123456789012345"),
            "IMSI leaked at start of payload: {:?}",
            core::str::from_utf8(&out).unwrap_or("<non-utf8>")
        );
        assert!(contains_subslice(&out, b"REDACTED"));
    }

    #[test]
    fn redact_imsi_quoted_with_non_digit_content_is_error() {
        // The previous quoted branch jumped from the digits straight to
        // `body[close..]`, silently dropping any non-digit bytes between
        // them. That mutates non-secret content under the guise of
        // redaction, so the redactor now refuses the line.
        let payload = b"\r\n+CIMI: \"123456789012345 \"\r\nOK\r\n";
        assert_eq!(
            redact_payload(payload, RedactField::Imsi),
            Err(RedactErr::MalformedCimiValue)
        );
    }

    #[test]
    fn hex_round_trip() {
        let bytes = b"hello\xff\x00world";
        assert_eq!(
            hex_decode(hex_encode(bytes).as_bytes()),
            Some(bytes.to_vec())
        );
    }

    #[test]
    fn hex_decode_rejects_odd_length() {
        assert_eq!(hex_decode(b"abc"), None);
    }

    #[test]
    fn hex_decode_rejects_non_hex() {
        assert_eq!(hex_decode(b"zz"), None);
    }

    #[test]
    fn parse_lines_reports_malformed_records() {
        // The well-formed records should still parse, but the garbage
        // line must be counted as malformed so callers can fail loud
        // rather than silently emit a partial result.
        let bytes = b"123\tT\t4154\nGARBAGE_LINE\n456\tR\t4f4b0d0a\n";
        let ParseOutcome { lines, malformed } = parse_lines(bytes);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].payload, b"AT");
        assert_eq!(lines[1].payload, b"OK\r\n");
        assert_eq!(malformed, 1);
    }

    #[test]
    fn parse_lines_clean_input_has_no_malformed() {
        let bytes = b"123\tT\t4154\n456\tR\t4f4b0d0a\n";
        let ParseOutcome { lines, malformed } = parse_lines(bytes);
        assert_eq!(malformed, 0);
        assert_eq!(lines.len(), 2);
    }

    #[test]
    fn redact_field_parse_rejects_unknown() {
        assert!(RedactField::parse("never-a-field").is_none());
        assert_eq!(RedactField::parse("imsi"), Some(RedactField::Imsi));
        assert_eq!(
            RedactField::parse("apn-password"),
            Some(RedactField::ApnPassword)
        );
        assert_eq!(RedactField::parse("sms-body"), Some(RedactField::SmsBody));
        assert_eq!(RedactField::parse("msisdn"), Some(RedactField::Msisdn));
        assert_eq!(
            RedactField::parse("serving-cell"),
            Some(RedactField::ServingCell)
        );
        assert_eq!(RedactField::parse("all"), Some(RedactField::All));
    }

    #[test]
    fn redact_serving_cell_replaces_tac_and_cell_id_in_cereg_query() {
        // `+CEREG?` long form: n,stat,"<tac>","<ci>",AcT.
        let payload = b"\r\n+CEREG: 2,1,\"DF18\",\"04237134\",13\r\nOK\r\n";
        let out = redact_payload(payload, RedactField::ServingCell).expect("ok");
        assert!(!contains_subslice(&out, b"DF18"));
        assert!(!contains_subslice(&out, b"04237134"));
        // Numeric fields outside the quotes must be untouched.
        assert!(contains_subslice(&out, b"+CEREG: 2,1,"));
        assert!(contains_subslice(&out, b",13\r\n"));
        assert!(contains_subslice(&out, b"\"REDACTED\""));
    }

    #[test]
    fn redact_serving_cell_replaces_tac_and_cell_id_in_cereg_urc() {
        // URC form (no `<n>` prefix): stat,"<tac>","<ci>",AcT.
        let payload = b"\r\n+CEREG: 1,\"DF18\",\"04106C32\",13\r\n";
        let out = redact_payload(payload, RedactField::ServingCell).expect("ok");
        assert!(!contains_subslice(&out, b"DF18"));
        assert!(!contains_subslice(&out, b"04106C32"));
    }

    #[test]
    fn redact_serving_cell_replaces_plmn_in_cops() {
        let payload = b"\r\n+COPS:0,2,\"26003\",13\r\nOK\r\n";
        let out = redact_payload(payload, RedactField::ServingCell).expect("ok");
        assert!(!contains_subslice(&out, b"26003"));
        assert!(contains_subslice(&out, b"\"REDACTED\""));
    }

    #[test]
    fn redact_serving_cell_replaces_alpha_operator_in_cops() {
        let payload = b"\r\n+COPS: 0,0,\"T-Mobile\",7\r\nOK\r\n";
        let out = redact_payload(payload, RedactField::ServingCell).expect("ok");
        assert!(!contains_subslice(&out, b"T-Mobile"));
    }

    #[test]
    fn redact_serving_cell_replaces_eonsnwname_operator() {
        // Vendor URC. Has two quoted fields — both should land redacted.
        let payload = b"\r\n+EONSNWNAME: 1, 0, \"Orange\", 0, \"Org\"\r\n";
        let out = redact_payload(payload, RedactField::ServingCell).expect("ok");
        assert!(!contains_subslice(&out, b"Orange"));
        assert!(!contains_subslice(&out, b"\"Org\""));
    }

    #[test]
    fn redact_serving_cell_preserves_empty_quoted_fields() {
        // `+CEREG: 2,2,"","",7` is the "unregistered, no TAC/CI" shape.
        // Replacing `""` with `"REDACTED"` would lie about the row.
        let payload = b"\r\n+CEREG: 2,2,\"\",\"\",7\r\nOK\r\n";
        let out = redact_payload(payload, RedactField::ServingCell).expect("ok");
        assert!(contains_subslice(&out, b"\"\",\"\""));
        assert!(!contains_subslice(&out, b"REDACTED"));
    }

    #[test]
    fn redact_serving_cell_handles_multi_urc_burst() {
        // One DumpLine.payload may contain several URCs back-to-back —
        // exactly the shape the FM350 emits during a CFUN cycle.
        let payload =
            b"\r\n+CEREG: 1,\"DF18\",\"04106C32\",13\r\n\r\n+EONSNWNAME: 1, 0, \"Orange\", 0, \"\"\r\n";
        let out = redact_payload(payload, RedactField::ServingCell).expect("ok");
        assert!(!contains_subslice(&out, b"DF18"));
        assert!(!contains_subslice(&out, b"04106C32"));
        assert!(!contains_subslice(&out, b"Orange"));
        // The trailing empty quoted field stays empty.
        assert!(contains_subslice(&out, b", 0, \"\""));
    }

    #[test]
    fn redact_serving_cell_pass_through_unrelated_lines() {
        let payload = b"\r\n+CSQ: 1,2\r\nOK\r\n";
        let out = redact_payload(payload, RedactField::ServingCell).expect("ok");
        assert_eq!(out, payload.to_vec());
    }

    #[test]
    fn redact_serving_cell_unclosed_quote_is_error() {
        let payload = b"\r\n+CEREG: 1,\"DF18,\"04106C32\",13\r\n";
        assert_eq!(
            redact_payload(payload, RedactField::ServingCell),
            Err(RedactErr::ServingCellUnclosedQuote)
        );
    }

    #[test]
    fn redact_serving_cell_is_idempotent() {
        let payload = b"\r\n+CEREG: 2,1,\"DF18\",\"04237134\",13\r\n";
        let once = redact_payload(payload, RedactField::ServingCell).expect("first");
        let twice = redact_payload(&once, RedactField::ServingCell).expect("second");
        assert_eq!(once, twice);
    }

    #[test]
    fn redact_all_chains_imsi_apn_and_serving_cell() {
        // One payload carrying every PII shape the redactor knows about.
        let payload = b"\r\n123456789012345\r\n+CEREG: 2,1,\"DF18\",\"04237134\",13\r\n+CGDCONT=1,\"IP\",\"internet\",\"\",0,0,0,\"alice\",\"hunter2\"\r\n";
        let out = redact_payload(payload, RedactField::All).expect("ok");
        assert!(!contains_subslice(&out, b"123456789012345"));
        assert!(!contains_subslice(&out, b"DF18"));
        assert!(!contains_subslice(&out, b"04237134"));
        assert!(!contains_subslice(&out, b"hunter2"));
    }

    // --- Fixture-driven coverage ------------------------------------------
    //
    // `tests/fixtures/at_session.dump` is a recording shape captured against
    // a Fibocom FM350-GL, with subscriber-identifying values overwritten by
    // synthetic 3GPP test-network values (MCC 001 / MNC 01 — reserved for
    // testing per TS 23.003 §2.2). Sequence: ATE0, CMEE/CSCON/CGEREP/CEREG
    // enable URCs, CSQ / CIMI / CGDCONT? / CGMI / CGMM / CGMR / CEREG? /
    // COPS? / CCLK?, an unknown command for a +CME ERROR boundary, and a
    // CFUN=4/1 cycle to elicit registration URCs (+CEREG, +CIREPI, +CNEMIU,
    // +CPIN: READY, +EONSNWNAME). Pinning behaviour against this artifact
    // catches any regression in the parse → cut → redact pipeline against
    // real-world byte shapes.
    //
    // Re-capture (use a lab modem with a test SIM; never against a SIM
    // tied to a real subscriber line — the IMSI/TAC/cell_id fields below
    // must be safe to commit forever):
    //
    //   cellctl capture --tty=/dev/ttyUSB2 --duration=60 \
    //                   --out=raw.dump -- \
    //                   ATE0 'AT+CMEE=1' 'AT+CSCON=1' 'AT+CGEREP=2,0' \
    //                   'AT+CEREG=2' 'AT+CSQ' 'AT+CIMI' 'AT+CGDCONT?' \
    //                   'AT+CGMI' 'AT+CGMM' 'AT+CGMR' 'AT+CEREG?' \
    //                   'AT+COPS?' 'AT+CCLK?' 'AT+VENDOR_BOGUS' \
    //                   'AT+CFUN=4' 'AT+CFUN=1'
    //   cellctl dump redact --field=all raw.dump > tests/fixtures/at_session.dump
    //
    // `--field=all` chains imsi + apn-password + serving-cell so the
    // committed fixture cannot accidentally surface a real subscriber id
    // even if someone reruns the capture against a non-test SIM.

    const SESSION_FIXTURE: &[u8] = include_bytes!("../../../tests/fixtures/at_session.dump");
    /// Synthetic IMSI on the 3GPP test PLMN (MCC 001 / MNC 01) baked into
    /// the fixture — exercises the redactor's bare-digit path without
    /// shipping a real subscriber identity.
    const FIXTURE_IMSI: &[u8] = b"001010123456789";

    fn fixture_lines() -> Vec<DumpLine> {
        let outcome = parse_lines(SESSION_FIXTURE);
        assert_eq!(
            outcome.malformed, 0,
            "fixture should be byte-clean — re-capture with capture_at_session.py if this fails"
        );
        outcome.lines
    }

    #[test]
    fn fixture_parses_with_balanced_directions() {
        let lines = fixture_lines();
        assert!(
            lines.len() >= 12,
            "expected >=12 frames, got {}",
            lines.len()
        );
        let tx = lines.iter().filter(|l| l.dir == Direction::Tx).count();
        let rx = lines.iter().filter(|l| l.dir == Direction::Rx).count();
        // Each TX command produces at least one RX response on a working
        // modem; URC bursts add extra RX frames. RX should never be zero.
        assert!(tx > 0 && rx > 0, "tx={tx} rx={rx}");
        assert!(rx >= tx - 1, "too few RX frames: tx={tx} rx={rx}");
    }

    #[test]
    fn fixture_cut_on_ok_error_yields_multiple_slices() {
        let lines = fixture_lines();
        let slices = cut_on_ok_error(&lines);
        // CSQ/CIMI/CGDCONT?/CGMI/CGMM/CGMR/CEREG?/COPS?/CCLK? + VENDOR
        // (CME ERROR) + CFUN=4 + CFUN=1 → at least 8 boundaries.
        assert!(
            slices.len() >= 8,
            "expected >=8 slices on real fixture, got {}",
            slices.len()
        );
    }

    #[test]
    fn fixture_contains_cme_error_boundary() {
        let lines = fixture_lines();
        assert!(
            lines
                .iter()
                .any(|l| contains_subslice(&l.payload, b"+CME ERROR:")),
            "fixture missing +CME ERROR: line"
        );
    }

    #[test]
    fn fixture_contains_real_urc() {
        // +CIREPI / +CEREG / +EONSNWNAME / +CPIN: READY all appear during
        // the CFUN=4 → CFUN=1 cycle. Any one of them proves URCs landed in
        // the recording, which is the load-bearing test-suite invariant.
        let lines = fixture_lines();
        let payload: Vec<u8> = lines
            .iter()
            .flat_map(|l| l.payload.iter().copied())
            .collect();
        let urcs = [
            &b"+CIREPI:"[..],
            &b"+CEREG:"[..],
            &b"+CPIN:"[..],
            &b"+EONSNWNAME"[..],
        ];
        let hits = urcs
            .iter()
            .filter(|u| contains_subslice(&payload, u))
            .count();
        assert!(hits >= 2, "expected >=2 URC kinds in fixture, got {hits}");
    }

    #[test]
    fn fixture_redact_imsi_strips_subscriber_id() {
        let lines = fixture_lines();
        // Sanity: the un-redacted fixture must contain the IMSI somewhere
        // (otherwise the test could pass on an empty file).
        assert!(
            lines
                .iter()
                .any(|l| contains_subslice(&l.payload, FIXTURE_IMSI)),
            "fixture should contain IMSI {} pre-redaction",
            core::str::from_utf8(FIXTURE_IMSI).unwrap()
        );
        let mut saw_redaction = false;
        for line in lines {
            let out = redact_payload(&line.payload, RedactField::Imsi).expect("ok");
            assert!(
                !contains_subslice(&out, FIXTURE_IMSI),
                "IMSI leaked through redact at ts={}",
                line.ts_micros
            );
            if contains_subslice(&out, b"REDACTED") {
                saw_redaction = true;
            }
        }
        assert!(
            saw_redaction,
            "fixture should exercise the IMSI redact path"
        );
    }

    #[test]
    fn fixture_redact_serving_cell_strips_tower_identifiers() {
        // The synthetic identifiers baked into the fixture (TAC "0001",
        // cell_id "00000001"/"00000002", PLMN "00101", operator "TestOp")
        // exercise every quoted-field shape the redactor handles. After
        // `--field=serving-cell`, none of them must survive.
        let lines = fixture_lines();
        let identifiers: &[&[u8]] = &[
            b"\"0001\"",
            b"\"00000001\"",
            b"\"00000002\"",
            b"\"00101\"",
            b"\"TestOp\"",
        ];
        for ident in identifiers {
            assert!(
                lines.iter().any(|l| contains_subslice(&l.payload, ident)),
                "fixture should contain {} pre-redaction",
                core::str::from_utf8(ident).unwrap()
            );
        }
        for line in lines {
            let out = redact_payload(&line.payload, RedactField::ServingCell).expect("ok");
            for ident in identifiers {
                assert!(
                    !contains_subslice(&out, ident),
                    "{} leaked through serving-cell redact at ts={}",
                    core::str::from_utf8(ident).unwrap(),
                    line.ts_micros,
                );
            }
        }
    }

    #[test]
    fn fixture_grep_finds_cimi_command() {
        let lines = fixture_lines();
        let hits: Vec<_> = lines
            .iter()
            .filter(|l| contains_subslice(&l.payload, b"AT+CIMI"))
            .collect();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].dir, Direction::Tx);
    }

    #[test]
    fn fixture_cut_on_command_isolates_cimi_exchange() {
        let lines = fixture_lines();
        let slices = cut_on_command(&lines, b"AT+CIMI");
        assert!(slices.len() >= 2);
        let cimi_slice = slices.iter().find(|s| {
            s.first()
                .map(|l| contains_subslice(&l.payload, b"AT+CIMI"))
                .unwrap_or(false)
        });
        assert!(cimi_slice.is_some(), "no slice starts with AT+CIMI");
    }
}
