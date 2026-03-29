//! Shared encoder-side helpers used by per-command codecs.
//!
//! Counterpart to `crate::parser` — kept separate so the encode/decode
//! split stays clear at the module boundary even though both sides hang
//! off the same `AtCommand` impl.

use crate::command::EncodeErr;

/// Decimal byte-width of `n` (1, 2, or 3) — sized so the encoder can
/// reserve the exact slice width before writing.
pub const fn u8_decimal_len(n: u8) -> usize {
    if n >= 100 {
        3
    } else if n >= 10 {
        2
    } else {
        1
    }
}

/// Write `n` as ASCII decimal into the head of `out`. Returns the number
/// of bytes written. `out` MUST be at least `u8_decimal_len(n)` long; the
/// callers compute that ahead of time when they reserve the encode buffer.
pub fn write_u8_decimal(n: u8, out: &mut [u8]) -> usize {
    let len = u8_decimal_len(n);
    let mut v = n;
    for i in (0..len).rev() {
        out[i] = b'0' + (v % 10);
        v /= 10;
    }
    len
}

/// Reject APN bytes that would break the wire grammar: an embedded `"`
/// terminates the field early, and AT control bytes (`< 0x20`, `0x7f`)
/// are not permitted inside a quoted argument. `+CGDCONT` and `+EIAAPN`
/// share this rule, so they share this helper.
pub fn validate_apn(apn: &str) -> Result<(), EncodeErr> {
    for &b in apn.as_bytes() {
        if b == b'"' || b < 0x20 || b == 0x7f {
            return Err(EncodeErr::BadArgument);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimal_widths() {
        assert_eq!(u8_decimal_len(0), 1);
        assert_eq!(u8_decimal_len(9), 1);
        assert_eq!(u8_decimal_len(10), 2);
        assert_eq!(u8_decimal_len(99), 2);
        assert_eq!(u8_decimal_len(100), 3);
        assert_eq!(u8_decimal_len(255), 3);
    }

    #[test]
    fn write_decimal_round_trips() {
        let mut buf = [0u8; 4];
        let n = write_u8_decimal(7, &mut buf);
        assert_eq!(&buf[..n], b"7");
        let n = write_u8_decimal(42, &mut buf);
        assert_eq!(&buf[..n], b"42");
        let n = write_u8_decimal(255, &mut buf);
        assert_eq!(&buf[..n], b"255");
    }

    #[test]
    fn validate_apn_accepts_typical_apns() {
        assert!(validate_apn("internet").is_ok());
        assert!(validate_apn("fast.t-mobile.com").is_ok());
        assert!(validate_apn("").is_ok());
    }

    #[test]
    fn validate_apn_rejects_control_and_quote() {
        assert!(matches!(
            validate_apn("bad\"apn"),
            Err(EncodeErr::BadArgument)
        ));
        assert!(matches!(validate_apn("a\nb"), Err(EncodeErr::BadArgument)));
        assert!(matches!(validate_apn("a\rb"), Err(EncodeErr::BadArgument)));
        assert!(matches!(
            validate_apn("a\x7fb"),
            Err(EncodeErr::BadArgument)
        ));
    }
}
