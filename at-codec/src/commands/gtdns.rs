//! AT+GTDNS — FM350-specific PDP DNS query.
//!
//! Vendor extension: `AT+GTDNS=<cid>` returns one or two
//! `+GTDNS: <cid>,"<dns>"` lines (one per resolver). The shell collector
//! greps both lines and takes them in order; we mirror that, keeping the
//! v4 line first when both v4 and v6 are present.
//!
//! No 3GPP-canonical equivalent — TS 27.007 doesn't define a "fetch DNS for
//! the PDN" command, so we sit in the vendor module.

use core::time::Duration;

use alloc::string::String;
use alloc::vec::Vec;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::encode::{u8_decimal_len, write_u8_decimal};
use crate::parser::{bytes_to_string, parse_quoted, parse_u8, trim_ascii};

pub struct GtdnsQuery {
    pub cid: u8,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Serialize)]
pub struct PdpDns {
    pub cid: u8,
    /// One entry per resolver address returned by the modem, in the order
    /// emitted (typically v4 first when dual-stack).
    pub servers: Vec<String>,
}

impl AtCommand for GtdnsQuery {
    const META: CommandMeta = CommandMeta::new(
        "+GTDNS",
        Exclusivity::Concurrent,
        Duration::from_secs(2),
        None,
        PreconditionMask::PDP_ACTIVE,
    );
    type Response = PdpDns;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        if self.cid == 0 {
            return Err(EncodeErr::BadArgument);
        }
        let prefix = b"AT+GTDNS=";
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
        let mut cid_seen: Option<u8> = None;
        let mut servers: Vec<String> = Vec::new();
        for raw in input.split(|&b| b == b'\n') {
            let line = trim_ascii(raw);
            let body = match line.strip_prefix(b"+GTDNS:") {
                Some(b) => trim_ascii(b),
                None => continue,
            };
            let mut parts = body.split(|&b| b == b',');
            let cid_field = parts.next().ok_or(DecodeErr::Malformed)?;
            let cid = parse_u8(trim_ascii(cid_field))?;
            // Multi-line `+GTDNS:` responses must agree on the cid; a
            // mismatch means the modem interleaved a different context's
            // resolvers and merging them would silently corrupt the
            // result.
            match cid_seen {
                Some(seen) if seen != cid => return Err(DecodeErr::Malformed),
                _ => cid_seen = Some(cid),
            }
            for f in parts {
                let inner = parse_quoted(trim_ascii(f));
                if inner.is_empty() {
                    continue;
                }
                servers.push(bytes_to_string(inner)?);
            }
        }
        Ok(PdpDns {
            cid: cid_seen.ok_or(DecodeErr::WrongPrefix)?,
            servers,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_query() {
        let mut buf = [0u8; 16];
        let n = GtdnsQuery { cid: 1 }.encode(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"AT+GTDNS=1");
    }

    #[test]
    fn decode_v4_pair() {
        let r = GtdnsQuery::decode(b"+GTDNS: 1,\"8.8.8.8\",\"8.8.4.4\"\r\nOK\r\n").unwrap();
        assert_eq!(r.cid, 1);
        assert_eq!(r.servers, alloc::vec!["8.8.8.8", "8.8.4.4"]);
    }

    #[test]
    fn decode_dual_stack_two_lines() {
        // Some firmwares emit one line per resolver pair (v4 then v6).
        let r = GtdnsQuery::decode(
            b"+GTDNS: 1,\"8.8.8.8\",\"8.8.4.4\"\r\n+GTDNS: 1,\"2001:4860:4860::8888\",\"2001:4860:4860::8844\"\r\nOK\r\n",
        )
        .unwrap();
        assert_eq!(r.servers.len(), 4);
        assert_eq!(r.servers[0], "8.8.8.8");
        assert_eq!(r.servers[3], "2001:4860:4860::8844");
    }

    #[test]
    fn decode_empty_field_skipped() {
        // Single-resolver firmwares pad the second slot with `""`; treat
        // as "no second server" rather than emitting an empty string.
        let r = GtdnsQuery::decode(b"+GTDNS: 1,\"1.1.1.1\",\"\"\r\nOK\r\n").unwrap();
        assert_eq!(r.servers, alloc::vec!["1.1.1.1"]);
    }

    #[test]
    fn decode_no_gtdns_lines_is_wrong_prefix() {
        // Bare OK without any +GTDNS: line — caller should treat as a
        // hard parse failure rather than "no DNS" so an unexpected
        // firmware response doesn't silently degrade UCI config.
        assert!(matches!(
            GtdnsQuery::decode(b"OK\r\n"),
            Err(DecodeErr::WrongPrefix)
        ));
    }
}
