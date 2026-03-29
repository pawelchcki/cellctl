//! Raw passthrough — escape hatch for the bringup recipe override DSL.
//!
//! The TOML override syntax (`cmd = "+EXAMPLE=1,2"`, `expect = "OK"`) needs
//! a runtime-typed command that can carry an arbitrary AT body and a
//! caller-chosen success match. Anything more expressive (typed args,
//! response decoding) belongs in a real `AtCommand` impl in this module.
//!
//! `Raw` is intentionally `Sequential` and gates on no preconditions: the
//! bringup orchestrator already controls when override steps run, and
//! adding extra gates would let a config edit silently no-op behind a
//! `NotReady` error.

use core::time::Duration;

use alloc::string::String;
use alloc::vec::Vec;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{bytes_to_string, trim_ascii};

/// A raw AT line. The body MUST start with `AT` (e.g. `AT+CFUN=4`); we
/// don't prepend it because some override callers want plain `ATZ` or
/// `ATE0` without the `+`.
///
/// The round-trip timeout is fixed by `Raw::META`; there's no per-instance
/// timeout override in the current `AtCommand` engine. If/when the
/// override DSL gains per-step time budgets, that wiring goes at the
/// orchestrator layer rather than on this struct.
pub struct Raw<'a> {
    pub body: &'a str,
}

impl<'a> Raw<'a> {
    pub fn new(body: &'a str) -> Self {
        Self { body }
    }
}

impl<'a> AtCommand for Raw<'a> {
    // The session reads `META.timeout()` for the round-trip deadline, so the
    // const must cover the worst case from the override DSL. 30s matches
    // the longest legitimate AT operation we've seen on the FM350
    // (`+CGACT=1,1` after a cold attach).
    const META: CommandMeta = CommandMeta::new(
        "+RAW",
        Exclusivity::Sequential,
        Duration::from_secs(30),
        None,
        PreconditionMask::NONE,
    );
    type Response = RawResponse;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        let body = self.body.as_bytes();
        // Bodies must look like AT lines so a typo'd config doesn't sail
        // past encode and produce a bare `+ERROR` from the modem. Accept
        // any case ("AT", "at", "At").
        let looks_like_at = body.len() >= 2
            && (body[0] == b'A' || body[0] == b'a')
            && (body[1] == b'T' || body[1] == b't');
        if !looks_like_at {
            return Err(EncodeErr::BadArgument);
        }
        for &b in body {
            if b == b'\r' || b == b'\n' {
                return Err(EncodeErr::BadArgument);
            }
        }
        if out.len() < body.len() {
            return Err(EncodeErr::BufferTooSmall {
                need: body.len(),
                have: out.len(),
            });
        }
        out[..body.len()].copy_from_slice(body);
        Ok(body.len())
    }

    fn decode(input: &[u8]) -> Result<RawResponse, DecodeErr> {
        let mut lines: Vec<String> = Vec::new();
        for raw in input.split(|&b| b == b'\n') {
            let line = trim_ascii(raw);
            if line.is_empty() {
                continue;
            }
            lines.push(bytes_to_string(line)?);
        }
        Ok(RawResponse { lines })
    }
}

/// Lines from the response body, minus the final result code (`OK` /
/// `ERROR` / `+CME ERROR:` are stripped by the session before `decode` is
/// called). The override DSL's `expect = "<token>"` checks substrings
/// against `lines.join("\n")`.
#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Serialize)]
pub struct RawResponse {
    pub lines: Vec<String>,
}

impl RawResponse {
    pub fn contains(&self, needle: &str) -> bool {
        self.lines.iter().any(|l| l.contains(needle))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_passthrough() {
        let mut buf = [0u8; 32];
        let n = Raw::new("AT+CFUN=4").encode(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"AT+CFUN=4");
    }

    #[test]
    fn encode_rejects_non_at_body() {
        let mut buf = [0u8; 32];
        assert!(matches!(
            Raw::new("CFUN=4").encode(&mut buf),
            Err(EncodeErr::BadArgument)
        ));
    }

    #[test]
    fn encode_rejects_embedded_newline() {
        let mut buf = [0u8; 32];
        assert!(matches!(
            Raw::new("AT+X\nAT+Y").encode(&mut buf),
            Err(EncodeErr::BadArgument)
        ));
    }

    #[test]
    fn decode_keeps_nonempty_lines() {
        let r = Raw::decode(b"+VENDOR: 1\r\n+VENDOR: 2\r\n").unwrap();
        assert_eq!(r.lines, alloc::vec!["+VENDOR: 1", "+VENDOR: 2"]);
        assert!(r.contains("+VENDOR: 1"));
        assert!(!r.contains("+OTHER:"));
    }

    #[test]
    fn decode_empty_body_is_empty_response() {
        let r = Raw::decode(b"").unwrap();
        assert!(r.lines.is_empty());
    }
}
