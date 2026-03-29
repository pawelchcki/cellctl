//! Parse /sys/class/net/<dev>/statistics/* counters.
//!
//! Datadog accepts monotonic counters submitted as gauges, so emission is
//! one gauge per counter. This module exposes the path-builder and the
//! ASCII-counter parser; the actual sysfs read lives in `platform::netdev`
//! (stub) and feeds bytes into `parse_counter`.

use alloc::format;
use alloc::string::String;

use crate::at::command::DecodeErr;
use crate::at::parser::trim_ascii;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct NetdevStats {
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub rx_packets: u64,
    pub tx_packets: u64,
    pub rx_errors: u64,
    pub tx_errors: u64,
    pub rx_dropped: u64,
    pub tx_dropped: u64,
}

/// Build the on-disk path for one statistic (e.g. `rx_bytes`).
pub fn stat_path(dev: &str, name: &str) -> String {
    format!("/sys/class/net/{dev}/statistics/{name}")
}

/// Parse a sysfs counter file's contents — typically `"<digits>\n"`.
pub fn parse_counter(buf: &[u8]) -> Result<u64, DecodeErr> {
    let s = trim_ascii(buf);
    if s.is_empty() {
        return Err(DecodeErr::Malformed);
    }
    let mut n: u64 = 0;
    for &b in s {
        if !b.is_ascii_digit() {
            return Err(DecodeErr::BadNumber);
        }
        n = n
            .checked_mul(10)
            .and_then(|v| v.checked_add((b - b'0') as u64))
            .ok_or(DecodeErr::BadNumber)?;
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_counter_strips_trailing_lf() {
        assert_eq!(parse_counter(b"12345\n").unwrap(), 12345);
        assert_eq!(parse_counter(b"0\n").unwrap(), 0);
    }

    #[test]
    fn parse_counter_rejects_non_digit() {
        assert!(matches!(parse_counter(b"abc\n"), Err(DecodeErr::BadNumber)));
        assert!(matches!(parse_counter(b"\n"), Err(DecodeErr::Malformed)));
    }

    #[test]
    fn stat_path_format() {
        assert_eq!(
            stat_path("wwan0", "rx_bytes"),
            "/sys/class/net/wwan0/statistics/rx_bytes"
        );
    }
}
