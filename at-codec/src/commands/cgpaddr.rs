//! AT+CGPADDR — show PDP IP addresses.
//!
//! `AT+CGPADDR=<cid>` returns `+CGPADDR: <cid>,"<addr1>"[,"<addr2>"]`.
//! `<addr1>` is the IPv4 address (or the IPv6 address when the context is
//! IPv6-only); on dual-stack contexts `<addr2>` carries the IPv6 address.
//! Some firmwares emit IPv6 in dotted-decimal expanded form (16 groups
//! separated by `.`); we keep the wire string as-is and let callers
//! re-parse if they want a typed `IpAddr`.

use core::time::Duration;

use alloc::string::String;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::encode::{u8_decimal_len, write_u8_decimal};
use crate::parser::{bytes_to_string, first_line_with_prefix, parse_quoted, parse_u8, trim_ascii};

pub struct CgpaddrQuery {
    pub cid: u8,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Serialize)]
pub struct PdpAddresses {
    pub cid: u8,
    /// First address (typically IPv4 for dual-stack, IPv6 for v6-only).
    /// Empty string when the context isn't activated yet.
    pub addr1: String,
    /// Second address — Some only when the modem returned a second field
    /// (dual-stack). Empty string is reported as `Some("")` so callers can
    /// tell "field present but empty" from "no field".
    pub addr2: Option<String>,
}

impl AtCommand for CgpaddrQuery {
    const META: CommandMeta = CommandMeta::new(
        "+CGPADDR",
        Exclusivity::Concurrent,
        Duration::from_secs(2),
        None,
        // PDP_ACTIVE — running CGPADDR on an inactive context is a wasted
        // round-trip; the orchestrator gates this behind the activation
        // step.
        PreconditionMask::PDP_ACTIVE,
    );
    type Response = PdpAddresses;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        if self.cid == 0 {
            return Err(EncodeErr::BadArgument);
        }
        let prefix = b"AT+CGPADDR=";
        let cid_len = u8_decimal_len(self.cid);
        let need = prefix.len() + cid_len;
        if out.len() < need {
            return Err(EncodeErr::BufferTooSmall {
                need,
                have: out.len(),
            });
        }
        out[..prefix.len()].copy_from_slice(prefix);
        write_u8_decimal(self.cid, &mut out[prefix.len()..]);
        Ok(need)
    }

    fn decode(input: &[u8]) -> Result<Self::Response, DecodeErr> {
        let line = first_line_with_prefix(input, b"+CGPADDR:").ok_or(DecodeErr::WrongPrefix)?;
        let body = trim_ascii(&line[b"+CGPADDR:".len()..]);
        let mut parts = body.split(|&b| b == b',');
        let cid_field = parts.next().ok_or(DecodeErr::Malformed)?;
        let cid = parse_u8(trim_ascii(cid_field))?;
        let addr1 = match parts.next() {
            Some(f) => bytes_to_string(parse_quoted(trim_ascii(f)))?,
            // FM350 sometimes drops the address field entirely on an
            // inactive context — surface as empty rather than Malformed so
            // the orchestrator's "did the address come back?" check has a
            // single shape to test.
            None => String::new(),
        };
        let addr2 = match parts.next() {
            Some(f) => Some(bytes_to_string(parse_quoted(trim_ascii(f)))?),
            None => None,
        };
        if parts.next().is_some() {
            return Err(DecodeErr::Malformed);
        }
        Ok(PdpAddresses { cid, addr1, addr2 })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_query() {
        let mut buf = [0u8; 16];
        let n = CgpaddrQuery { cid: 1 }.encode(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"AT+CGPADDR=1");
    }

    #[test]
    fn encode_rejects_cid_zero() {
        let mut buf = [0u8; 16];
        assert!(matches!(
            CgpaddrQuery { cid: 0 }.encode(&mut buf),
            Err(EncodeErr::BadArgument)
        ));
    }

    #[test]
    fn decode_ipv4_only() {
        let r = CgpaddrQuery::decode(b"+CGPADDR: 1,\"10.0.0.5\"\r\nOK\r\n").unwrap();
        assert_eq!(r.cid, 1);
        assert_eq!(r.addr1, "10.0.0.5");
        assert!(r.addr2.is_none());
    }

    #[test]
    fn decode_dual_stack() {
        let r =
            CgpaddrQuery::decode(b"+CGPADDR: 1,\"10.0.0.5\",\"2001:db8::1\"\r\nOK\r\n").unwrap();
        assert_eq!(r.addr1, "10.0.0.5");
        assert_eq!(r.addr2.as_deref(), Some("2001:db8::1"));
    }

    #[test]
    fn decode_inactive_context_empty_addr() {
        let r = CgpaddrQuery::decode(b"+CGPADDR: 1\r\n").unwrap();
        assert_eq!(r.cid, 1);
        assert!(r.addr1.is_empty());
        assert!(r.addr2.is_none());
    }

    #[test]
    fn decode_extra_field_is_malformed() {
        assert!(matches!(
            CgpaddrQuery::decode(b"+CGPADDR: 1,\"a\",\"b\",\"c\"\r\n"),
            Err(DecodeErr::Malformed)
        ));
    }

    #[test]
    fn decode_missing_prefix() {
        assert!(matches!(
            CgpaddrQuery::decode(b"OK\r\n"),
            Err(DecodeErr::WrongPrefix)
        ));
    }
}
