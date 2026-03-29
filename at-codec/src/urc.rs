//! URC enum + parser for SMS / status-report / USSD lines.
//!
//! `+CMTI:` is single-line (memory store + index). `+CMT:` and `+CDS:` are
//! two-line URCs whose second line is a PDU hex blob — feed bytes through
//! `UrcStream` to handle the mid-line buffering. Other URCs the engine
//! cares about pass through as `Other` so callers can choose whether to
//! observe them or drop them.

use alloc::string::String;
use alloc::vec::Vec;

use crate::parser::{trim_ascii, CsvFields};
use crate::pdu::hex_decode;

/// Parsed URC payload.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Urc {
    /// `+CMTI: "ME",3` — new SMS waiting at the given memory + index.
    Cmti { mem: String, index: u16 },
    /// `+CMT: ,<length>\r\n<PDU-hex>` — full SMS-DELIVER routed to TE.
    Cmt { pdu: Vec<u8> },
    /// `+CDS: <length>\r\n<PDU-hex>` — status report.
    Cds { pdu: Vec<u8> },
    /// `+CUSD: <m>[,<str>,<dcs>]` — USSD response. `ussd_string` is
    /// `None` for a bare `+CUSD: <m>` terminal notification (e.g.
    /// `2` = USSD terminated by network, `4` = operation not supported).
    Cusd {
        m: u8,
        ussd_string: Option<UssdString>,
    },
}

/// The optional `<str>,<dcs>` tail of `+CUSD:` — the USSD-String and
/// its 23.038 CBS data coding scheme (27.007 §7.15). The two fields
/// travel together on the wire: `<str>` without `<dcs>` is malformed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UssdString {
    /// Hex-encoded `<str>` body as received (surrounding quotes stripped).
    pub resp_hex: Vec<u8>,
    /// `<dcs>` — 23.038 CBS data coding scheme octet.
    pub dcs: u8,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum UrcParseErr {
    Malformed,
    BadNumber,
    BadHex,
}

/// Parse a CMTI body (`"ME",3`).
pub fn parse_cmti(body: &[u8]) -> Result<Urc, UrcParseErr> {
    let mut f = CsvFields::new(body);
    let mem_field = f.required().map_err(|_| UrcParseErr::Malformed)?;
    let mem_inner = if mem_field.first() == Some(&b'"') && mem_field.last() == Some(&b'"') {
        &mem_field[1..mem_field.len() - 1]
    } else {
        mem_field
    };
    let mem = core::str::from_utf8(mem_inner)
        .map_err(|_| UrcParseErr::Malformed)?
        .into();
    let idx = crate::parser::parse_u16(f.required().map_err(|_| UrcParseErr::Malformed)?)
        .map_err(|_| UrcParseErr::BadNumber)?;
    Ok(Urc::Cmti { mem, index: idx })
}

/// Parse a CUSD body (`<m>[,<"str">,<dcs>]`).
///
/// Per 27.007 §7.15 `<str>`/`<dcs>` are optional as a pair — carriers
/// answer unsupported/terminated USSD with a bare `+CUSD: 2` or
/// `+CUSD: 4`. When `<str>` IS present, `<dcs>` stays required:
/// defaulting it would conflate "modem said 15" with "we guessed 15"
/// and silently route UCS-2 USSD as GSM-7.
pub fn parse_cusd(body: &[u8]) -> Result<Urc, UrcParseErr> {
    let mut f = CsvFields::new(body);
    let m = f.next_u8().map_err(|_| UrcParseErr::BadNumber)?;
    let ussd_string = match f.optional() {
        None => None,
        Some(raw) => {
            let inner = if raw.first() == Some(&b'"') && raw.last() == Some(&b'"') {
                &raw[1..raw.len() - 1]
            } else {
                raw
            };
            let dcs = f.next_u8().map_err(|_| UrcParseErr::BadNumber)?;
            Some(UssdString {
                resp_hex: inner.to_vec(),
                dcs,
            })
        }
    };
    Ok(Urc::Cusd { m, ussd_string })
}

/// Identifies which two-line URC was pending when an outcome refers to it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum TwoLineKind {
    Cmt,
    Cds,
}

impl TwoLineKind {
    /// Stable lowercase tag for telemetry / logs.
    pub const fn as_tag(self) -> &'static str {
        match self {
            TwoLineKind::Cmt => "cmt",
            TwoLineKind::Cds => "cds",
        }
    }
}

/// Identifies which single-line URC body failed to parse.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SingleLineKind {
    Cmti,
    Cusd,
}

impl SingleLineKind {
    /// Stable lowercase tag for telemetry / logs.
    pub const fn as_tag(self) -> &'static str {
        match self {
            SingleLineKind::Cmti => "cmti",
            SingleLineKind::Cusd => "cusd",
        }
    }
}

/// Outcome of feeding one line through `UrcStream`.
#[derive(Debug, Eq, PartialEq)]
pub enum FeedOutcome {
    /// Line not consumed by the stream: empty, unrecognised, or interleaved
    /// while pending. Caller decides whether to dispatch elsewhere.
    Idle,
    /// `+CMT:` / `+CDS:` first line consumed; a hex-PDU continuation is now
    /// expected.
    Opened,
    /// A complete URC has been parsed.
    Complete(Urc),
    /// Pending two-line state was cleared because a hex-shaped continuation
    /// was malformed (e.g. odd length). The PDU has been lost; callers
    /// should record a telemetry event so the loss is observable.
    Dropped(TwoLineKind),
    /// A single-line URC's prefix matched (`+CMTI:` / `+CUSD:`) but its
    /// body failed to parse. Distinct from `Idle` so callers can record
    /// a parse-error counter rather than collapsing the loss into the
    /// "unknown vendor URC" bucket.
    ParseFailed(SingleLineKind),
}

/// Two-line URC reassembly: feeds raw lines, surfaces a `FeedOutcome` per
/// line.
#[derive(Default)]
pub struct UrcStream {
    pending: Option<TwoLineKind>,
}

impl UrcStream {
    pub const fn new() -> Self {
        Self { pending: None }
    }

    /// True iff the stream has consumed a `+CMT:` / `+CDS:` first line and
    /// is waiting for the PDU-hex continuation.
    pub fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// Feed one trimmed line and report what happened.
    ///
    /// Mid-sequence (after `+CMT:` / `+CDS:` opener) only hex-shaped
    /// continuation lines are treated as the PDU; an interleaved unknown
    /// URC leaves pending intact (eating it would silently lose the PDU).
    /// A hex-shaped-but-malformed continuation clears pending and returns
    /// `Dropped` so the caller can record the silent-loss event.
    pub fn feed(&mut self, line: &[u8]) -> FeedOutcome {
        let line = trim_ascii(line);
        if line.is_empty() {
            return FeedOutcome::Idle;
        }
        if let Some(rest) = line.strip_prefix(b"+CMTI:") {
            return match parse_cmti(trim_ascii(rest)) {
                Ok(u) => FeedOutcome::Complete(u),
                Err(_) => FeedOutcome::ParseFailed(SingleLineKind::Cmti),
            };
        }
        if line.starts_with(b"+CMT:") {
            self.pending = Some(TwoLineKind::Cmt);
            return FeedOutcome::Opened;
        }
        if line.starts_with(b"+CDS:") {
            self.pending = Some(TwoLineKind::Cds);
            return FeedOutcome::Opened;
        }
        if let Some(rest) = line.strip_prefix(b"+CUSD:") {
            return match parse_cusd(trim_ascii(rest)) {
                Ok(u) => FeedOutcome::Complete(u),
                Err(_) => FeedOutcome::ParseFailed(SingleLineKind::Cusd),
            };
        }
        if let Some(kind) = self.pending {
            if !is_hex_only(line) {
                return FeedOutcome::Idle;
            }
            let bytes = match hex_decode(line) {
                Ok(b) => b,
                Err(_) => {
                    self.pending = None;
                    return FeedOutcome::Dropped(kind);
                }
            };
            self.pending = None;
            return FeedOutcome::Complete(match kind {
                TwoLineKind::Cmt => Urc::Cmt { pdu: bytes },
                TwoLineKind::Cds => Urc::Cds { pdu: bytes },
            });
        }
        FeedOutcome::Idle
    }
}

fn is_hex_only(line: &[u8]) -> bool {
    !line.is_empty() && line.iter().all(u8::is_ascii_hexdigit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cmti_parses() {
        let u = parse_cmti(b"\"ME\",7").unwrap();
        match u {
            Urc::Cmti { mem, index } => {
                assert_eq!(mem, "ME");
                assert_eq!(index, 7);
            }
            _ => panic!(),
        }
    }

    #[test]
    fn stream_assembles_cmt() {
        let mut s = UrcStream::new();
        assert_eq!(s.feed(b"+CMT: ,12"), FeedOutcome::Opened);
        match s.feed(b"0011AA") {
            FeedOutcome::Complete(Urc::Cmt { .. }) => {}
            other => panic!("expected Complete(Cmt), got {other:?}"),
        }
    }

    #[test]
    fn stream_assembles_cds() {
        let mut s = UrcStream::new();
        assert_eq!(s.feed(b"+CDS: 25"), FeedOutcome::Opened);
        match s.feed(b"DEADBEEF") {
            FeedOutcome::Complete(Urc::Cds { .. }) => {}
            other => panic!("expected Complete(Cds), got {other:?}"),
        }
    }

    #[test]
    fn cusd_parses() {
        let u = parse_cusd(b"0,\"Activate code 938472\",15").unwrap();
        match u {
            Urc::Cusd { m, ussd_string } => {
                assert_eq!(m, 0);
                let s = ussd_string.expect("<str>,<dcs> present");
                assert_eq!(s.dcs, 15);
                assert_eq!(s.resp_hex, b"Activate code 938472");
            }
            _ => panic!(),
        }
    }

    /// Bare `+CUSD: <m>` — 27.007 §7.15 makes `<str>,<dcs>` optional.
    /// Carriers report "USSD terminated by network" (2) and "operation
    /// not supported" (4) with no text; dropping these as parse errors
    /// would leave the pending session to ride out its full timeout.
    #[test]
    fn cusd_bare_m_parses_without_ussd_string() {
        for m in [2u8, 4u8] {
            let body = [b'0' + m];
            match parse_cusd(&body).unwrap() {
                Urc::Cusd {
                    m: got,
                    ussd_string,
                } => {
                    assert_eq!(got, m);
                    assert!(ussd_string.is_none(), "bare +CUSD: {m} carries no text");
                }
                other => panic!("expected Cusd, got {other:?}"),
            }
        }
    }

    #[test]
    fn stream_completes_bare_cusd() {
        let mut s = UrcStream::new();
        match s.feed(b"+CUSD: 2") {
            FeedOutcome::Complete(Urc::Cusd {
                m: 2,
                ussd_string: None,
            }) => {}
            other => panic!("expected Complete(Cusd bare), got {other:?}"),
        }
    }

    #[test]
    fn stream_preserves_pending_across_unknown_urc_interleave() {
        let mut s = UrcStream::new();
        assert_eq!(s.feed(b"+CMT: ,12"), FeedOutcome::Opened);
        assert!(s.is_pending());
        assert_eq!(s.feed(b"+CEREG: 1"), FeedOutcome::Idle);
        assert!(s.is_pending(), "pending must survive interleaved URC");
        match s.feed(b"0011AA") {
            FeedOutcome::Complete(Urc::Cmt { .. }) => {}
            other => panic!("expected Complete(Cmt), got {other:?}"),
        }
        assert!(!s.is_pending());
    }

    #[test]
    fn stream_drops_pending_on_hex_shaped_but_malformed_continuation() {
        let mut s = UrcStream::new();
        assert_eq!(s.feed(b"+CDS: 25"), FeedOutcome::Opened);
        assert_eq!(s.feed(b"ABC"), FeedOutcome::Dropped(TwoLineKind::Cds));
        assert!(!s.is_pending());
    }

    #[test]
    fn cusd_missing_dcs_is_parse_error() {
        // A CUSD body without the trailing dcs field must surface as a
        // parse error, not a silent default.
        let r = parse_cusd(b"0,\"4142\"");
        assert!(matches!(r, Err(UrcParseErr::BadNumber)));
    }

    #[test]
    fn stream_surfaces_parse_failed_for_malformed_cmti() {
        let mut s = UrcStream::new();
        // No closing quote, no comma, no index — body is unparseable.
        assert_eq!(
            s.feed(b"+CMTI: garbage"),
            FeedOutcome::ParseFailed(SingleLineKind::Cmti)
        );
    }

    #[test]
    fn stream_surfaces_parse_failed_for_malformed_cusd() {
        let mut s = UrcStream::new();
        // Missing dcs — same regression guarded by `cusd_missing_dcs_is_parse_error`,
        // but checked through `feed` so the engine path that does NOT have a
        // prefix handler installed for `+CUSD:` still surfaces the loss.
        assert_eq!(
            s.feed(b"+CUSD: 0,\"4142\""),
            FeedOutcome::ParseFailed(SingleLineKind::Cusd)
        );
    }
}
