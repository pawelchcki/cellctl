use alloc::format;
use alloc::string::String;

use crate::http::HttpError;

/// All operator failures collapse into one of four buckets so the CLI can
/// render a stable error string without per-operator branching.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// HTTP transport failure (DNS, TCP, TLS, malformed framing).
    #[error("transport: {0}")]
    Transport(#[from] HttpError),

    /// Auth flow failed — wrong/expired offline_token, missing cookies,
    /// step-up required, etc. `status` is the HTTP status that triggered
    /// the classification so the CLI can branch on 401 (rotate token) vs
    /// 403 (step-up / scope mismatch).
    #[error("auth (status {status}): {reason}")]
    Auth { status: u16, reason: String },

    /// Body was returned but didn't deserialize into the expected DTO.
    /// Carries the call stage (e.g. `/wia/account/status`) and the failing
    /// `serde_json` line/column so a wire-shape regression points at the
    /// failing field rather than handing back an opaque string.
    #[error("decode {stage} (line {line}, col {column}): {message}")]
    Decode {
        stage: String,
        line: usize,
        column: usize,
        message: String,
    },

    /// Operator returned a non-2xx status the library can't recover from.
    /// Carries the HTTP status and (optionally) a short reason from the body.
    #[error("operator status {status}: {reason}")]
    Operator { status: u16, reason: String },
}

impl Error {
    pub fn auth(status: u16, reason: impl Into<String>) -> Self {
        Self::Auth {
            status,
            reason: reason.into(),
        }
    }

    /// Build a decode error from a `serde_json::Error`, preserving the
    /// failing line/column so callers don't have to re-parse the message.
    /// `stage` is the call site label — typically the URL path.
    pub fn decode(stage: impl Into<String>, err: &serde_json::Error) -> Self {
        Self::Decode {
            stage: stage.into(),
            line: err.line(),
            column: err.column(),
            message: format!("{err}"),
        }
    }

    /// Decode error without an underlying serde error — used when we wrap
    /// a non-deserialization failure (e.g. a serializer error during
    /// request construction). Line/column are zero.
    pub fn decode_msg(stage: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Decode {
            stage: stage.into(),
            line: 0,
            column: 0,
            message: message.into(),
        }
    }

    pub fn operator(status: u16, reason: impl Into<String>) -> Self {
        Self::Operator {
            status,
            reason: reason.into(),
        }
    }
}

/// Render a response body for an error string: UTF-8 or `<binary>`, truncated
/// to at most [`SHORT_BODY_LIMIT`] bytes on a char boundary (operators return
/// whole HTML maintenance pages on 5xx — echoing them verbatim buries the
/// status line and can bloat logs).
///
/// Only backend decode paths call this, so it goes dead (and trips
/// `-D dead-code`) when the crate is built with no operator features —
/// e.g. the workspace-wide `--no-default-features` lint arm.
#[cfg_attr(not(any(feature = "orange", feature = "play24")), allow(dead_code))]
pub(crate) fn short_body(body: &[u8]) -> String {
    const SHORT_BODY_LIMIT: usize = 200;
    let s = core::str::from_utf8(body).unwrap_or("<binary>");
    if s.len() <= SHORT_BODY_LIMIT {
        return s.into();
    }
    // floor_char_boundary(LIMIT): the largest index <= LIMIT that doesn't
    // split a multi-byte char, so non-ASCII error pages (Polish/Czech/...)
    // don't panic on `&s[..LIMIT]` and the cut keeps every char that fully
    // fits within the limit.
    let mut cut = SHORT_BODY_LIMIT;
    while !s.is_char_boundary(cut) {
        cut -= 1;
    }
    let mut out = String::with_capacity(cut + 3);
    out.push_str(&s[..cut]);
    out.push_str("...");
    out
}

#[cfg(test)]
mod tests {
    use super::short_body;

    #[test]
    fn short_body_passes_small_bodies_through() {
        assert_eq!(short_body(b"tiny"), "tiny");
        // Exactly at the limit: no ellipsis.
        let exact = "a".repeat(200);
        assert_eq!(short_body(exact.as_bytes()), exact);
    }

    #[test]
    fn short_body_truncates_ascii_to_exactly_the_limit() {
        let long = "x".repeat(250);
        let got = short_body(long.as_bytes());
        assert_eq!(got.len(), 203, "200 bytes kept + \"...\"");
        assert_eq!(&got[..200], &long[..200]);
        assert!(got.ends_with("..."));
    }

    #[test]
    fn short_body_backs_off_a_char_straddling_the_limit() {
        // 199 ASCII bytes, then a 2-byte char straddling bytes 199..201:
        // byte 200 is not a char boundary, so the cut must land on 199.
        let mut s = "y".repeat(199);
        s.push('ł');
        s.push_str(&"z".repeat(60));
        let got = short_body(s.as_bytes());
        assert_eq!(got, alloc::format!("{}...", "y".repeat(199)));
    }

    #[test]
    fn short_body_flags_binary() {
        assert_eq!(short_body(&[0xFF, 0xFE, 0x00]), "<binary>");
    }
}
