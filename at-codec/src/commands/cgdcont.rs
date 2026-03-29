//! AT+CGDCONT — define a PDP context.
//!
//! Setter form: `AT+CGDCONT=<cid>,"<pdp_type>","<apn>"` per 3GPP TS 27.007
//! §10.1.1. We restrict `pdp_type` to a small enum (`IP`, `IPV6`, `IPV4V6`,
//! `Non-IP`) covering everything the FM350 actually accepts on EPS/5G.

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::encode::{u8_decimal_len, validate_apn, write_u8_decimal};

/// PDP-type token written into the `+CGDCONT` body. Mirrors the strings the
/// modem expects on the wire; constructing the variant is the only way for
/// the caller to choose one, which keeps unsupported tokens out of the API.
///
/// Marked `#[non_exhaustive]` because TS 23.501 §5.6.1 introduces additional
/// PDU session types (Ethernet, Unstructured) that may land here; existing
/// callers should match with a wildcard arm to stay forward-compatible.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
#[non_exhaustive]
pub enum PdpType {
    Ip,
    Ipv6,
    Ipv4V6,
    NonIp,
}

impl PdpType {
    pub const fn as_str(self) -> &'static str {
        match self {
            PdpType::Ip => "IP",
            PdpType::Ipv6 => "IPV6",
            PdpType::Ipv4V6 => "IPV4V6",
            PdpType::NonIp => "Non-IP",
        }
    }

    /// Parse the wire token from a quoted or bare body — used by config
    /// loaders that read `pdp_type = "IPV4V6"` from TOML.
    pub fn parse(s: &str) -> Option<PdpType> {
        match s {
            "IP" | "ip" => Some(PdpType::Ip),
            "IPV6" | "ipv6" => Some(PdpType::Ipv6),
            "IPV4V6" | "ipv4v6" => Some(PdpType::Ipv4V6),
            "Non-IP" | "NON-IP" | "NonIP" | "non-ip" | "NONIP" | "nonip" => Some(PdpType::NonIp),
            _ => None,
        }
    }

    /// Numeric encoding used by `+EIAAPN` (initial-attach APN hint). The
    /// integer table is defined by 3GPP TS 24.008 §10.5.6.4 ("Packet data
    /// protocol address"); `+CGDCONT` and `+EIAAPN` agree on it.
    pub const fn as_eiaapn_num(self) -> u8 {
        match self {
            PdpType::Ip => 1,
            PdpType::Ipv6 => 2,
            PdpType::Ipv4V6 => 3,
            PdpType::NonIp => 4,
        }
    }
}

pub struct CgdcontSet<'a> {
    pub cid: u8,
    pub pdp_type: PdpType,
    pub apn: &'a str,
}

impl<'a> AtCommand for CgdcontSet<'a> {
    const META: CommandMeta = CommandMeta::new(
        "+CGDCONT",
        Exclusivity::Sequential,
        Duration::from_secs(2),
        None,
        PreconditionMask::SIM_READY,
    );
    type Response = ();

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        if self.cid == 0 {
            // CIDs are 1-based per 27.007 §10.1.1; reject 0 here so a caller
            // bug surfaces at encode rather than as a CME from the modem.
            return Err(EncodeErr::BadArgument);
        }
        // Reject embedded quotes / control bytes in APN — the wire grammar
        // doesn't escape them and a `"` mid-APN would terminate the field.
        validate_apn(self.apn)?;
        let pdp = self.pdp_type.as_str();
        let prefix = b"AT+CGDCONT=";
        // <prefix><cid>,"<pdp>","<apn>"
        let cid_len = u8_decimal_len(self.cid);
        let need = prefix.len()
            + cid_len
            + 1                          // ,
            + 1 + pdp.len() + 1          // "PDP"
            + 1                          // ,
            + 1 + self.apn.len() + 1; // "APN"
        if out.len() < need {
            return Err(EncodeErr::BufferTooSmall {
                need,
                have: out.len(),
            });
        }
        let mut i = 0;
        out[i..i + prefix.len()].copy_from_slice(prefix);
        i += prefix.len();
        i += write_u8_decimal(self.cid, &mut out[i..]);
        out[i] = b',';
        i += 1;
        out[i] = b'"';
        i += 1;
        out[i..i + pdp.len()].copy_from_slice(pdp.as_bytes());
        i += pdp.len();
        out[i] = b'"';
        i += 1;
        out[i] = b',';
        i += 1;
        out[i] = b'"';
        i += 1;
        out[i..i + self.apn.len()].copy_from_slice(self.apn.as_bytes());
        i += self.apn.len();
        out[i] = b'"';
        i += 1;
        Ok(i)
    }

    fn decode(_: &[u8]) -> Result<(), DecodeErr> {
        // `AT+CGDCONT=` returns bare OK; URC interleaving is tolerated by
        // the framing layer above. Nothing to extract.
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_ipv4v6() {
        let mut buf = [0u8; 64];
        let n = CgdcontSet {
            cid: 1,
            pdp_type: PdpType::Ipv4V6,
            apn: "internet",
        }
        .encode(&mut buf)
        .unwrap();
        assert_eq!(&buf[..n], b"AT+CGDCONT=1,\"IPV4V6\",\"internet\"");
    }

    #[test]
    fn encode_ip_only() {
        let mut buf = [0u8; 64];
        let n = CgdcontSet {
            cid: 2,
            pdp_type: PdpType::Ip,
            apn: "fast.t-mobile.com",
        }
        .encode(&mut buf)
        .unwrap();
        assert_eq!(&buf[..n], b"AT+CGDCONT=2,\"IP\",\"fast.t-mobile.com\"");
    }

    #[test]
    fn encode_rejects_cid_zero() {
        let mut buf = [0u8; 64];
        assert!(matches!(
            CgdcontSet {
                cid: 0,
                pdp_type: PdpType::Ip,
                apn: "x"
            }
            .encode(&mut buf),
            Err(EncodeErr::BadArgument)
        ));
    }

    #[test]
    fn encode_rejects_embedded_quote_in_apn() {
        let mut buf = [0u8; 64];
        assert!(matches!(
            CgdcontSet {
                cid: 1,
                pdp_type: PdpType::Ip,
                apn: "bad\"apn"
            }
            .encode(&mut buf),
            Err(EncodeErr::BadArgument)
        ));
    }

    #[test]
    fn encode_buffer_too_small() {
        let mut buf = [0u8; 4];
        let err = CgdcontSet {
            cid: 1,
            pdp_type: PdpType::Ipv4V6,
            apn: "internet",
        }
        .encode(&mut buf)
        .unwrap_err();
        assert!(matches!(err, EncodeErr::BufferTooSmall { .. }));
    }

    #[test]
    fn pdp_type_parse_table() {
        assert_eq!(PdpType::parse("IPV4V6"), Some(PdpType::Ipv4V6));
        assert_eq!(PdpType::parse("ipv4v6"), Some(PdpType::Ipv4V6));
        assert_eq!(PdpType::parse("IP"), Some(PdpType::Ip));
        assert_eq!(PdpType::parse("Non-IP"), Some(PdpType::NonIp));
        assert_eq!(PdpType::parse("garbage"), None);
    }

    #[test]
    fn decode_ok_is_unit() {
        assert!(CgdcontSet::decode(b"\r\nOK\r\n").is_ok());
    }
}
