//! AT+CGCONTRDP — read dynamic PDP context parameters.
//!
//! The orchestrator runs this once a context is `+CGACT`-active to pull
//! the address / gateway / DNS the carrier handed back to the modem.
//! RNDIS modems carry no DHCP server; without `+CGCONTRDP` the host
//! has no way to learn the gateway and resolver IPs the radio link
//! actually negotiated.
//!
//! Wire shape per 3GPP TS 27.007 §10.1.23:
//!
//! ```text
//! +CGCONTRDP: <cid>,<bearer_id>,<apn>,
//!     <local_addr_subnet>,<gw_addr>,
//!     <dns_prim>,<dns_sec>,
//!     <p_cscf_prim>,<p_cscf_sec>,
//!     <im_cn_signalling_flag>,<lipa_indication>,
//!     <ipv4_mtu>,<wlan_offload>,<local_addr_ind>,
//!     <non_ip_mtu>,<serving_plmn_rate_control_value>
//! ```
//!
//! IPv4 addresses + subnet masks are packed into a single dotted string:
//! `"a1.a2.a3.a4.m1.m2.m3.m4"`.
//!
//! IPv6 follows the same expansion convention but with 32 octets total
//! — 16 for the address, 16 for the prefix mask.  Polish mobile carriers
//! (Orange, Play, T-Mobile) all dual-stack today so the codec MUST
//! handle both rows; the FM350 emits one `+CGCONTRDP:` line per address
//! family before the trailing `OK`.

use core::time::Duration;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::encode::{u8_decimal_len, write_u8_decimal};
use crate::parser::{bytes_to_string, parse_quoted, parse_u16, parse_u8, trim_ascii, CsvFields};

pub struct CgcontrdpQuery {
    pub cid: u8,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub enum IpFamily {
    V4,
    V6,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Serialize)]
pub struct CgcontrdpRow {
    pub cid: u8,
    pub bearer_id: Option<u8>,
    pub apn: Option<String>,
    /// As-emitted address-plus-mask string — `<addr>.<mask>` with 8
    /// dotted octets for IPv4 or 32 dotted octets for IPv6. Empty when
    /// the modem reports the field as `""`.
    pub local_addr_subnet: String,
    /// Gateway address, plain dotted-quad (IPv4) or 16-octet dotted
    /// expanded form (IPv6). Kept verbatim — the netifd applier
    /// canonicalises before push.
    pub gateway: Option<String>,
    pub dns_prim: Option<String>,
    pub dns_sec: Option<String>,
    pub mtu: Option<u16>,
}

impl CgcontrdpRow {
    /// Address family inferred from the field-count of
    /// `local_addr_subnet`. Returns `None` for empty / malformed.
    pub fn family(&self) -> Option<IpFamily> {
        match self.local_addr_subnet.split('.').count() {
            8 => Some(IpFamily::V4),
            32 => Some(IpFamily::V6),
            _ => None,
        }
    }

    /// Split the packed `<addr>.<mask>` IPv4 string into `("a.b.c.d",
    /// "m.m.m.m")`. Returns `None` if the row isn't IPv4 or any octet
    /// fails to parse.
    pub fn ipv4_addr_and_mask(&self) -> Option<(String, String)> {
        if !matches!(self.family(), Some(IpFamily::V4)) {
            return None;
        }
        let parts: Vec<&str> = self.local_addr_subnet.split('.').collect();
        for p in parts.iter() {
            if p.parse::<u8>().is_err() {
                return None;
            }
        }
        Some((parts[..4].join("."), parts[4..].join(".")))
    }

    /// Convert the 32-octet IPv6 packed form into `("2001:db8::1",
    /// prefix_len)`. Returns `None` if the row isn't IPv6 or any octet
    /// fails to parse. The prefix length is derived by counting set
    /// bits in the 16-octet mask half.
    pub fn ipv6_addr_and_prefix(&self) -> Option<(String, u8)> {
        if !matches!(self.family(), Some(IpFamily::V6)) {
            return None;
        }
        let parts: Vec<&str> = self.local_addr_subnet.split('.').collect();
        let mut bytes = [0u8; 32];
        for (i, p) in parts.iter().enumerate() {
            bytes[i] = p.parse::<u8>().ok()?;
        }
        let addr = format_ipv6_octets(&bytes[..16]);
        let prefix = popcount_u8s(&bytes[16..]);
        Some((addr, prefix))
    }

    /// Re-format an IPv6 gateway / DNS field. The field can come back as
    /// either:
    ///
    ///   * 16 dotted octets (`32.1.13.184.0.0.0.0.0.0.0.0.0.0.0.1` for
    ///     `2001:db8::1`) — what the FM350 emits,
    ///   * canonical colon form (`2001:db8::1`) — some carriers do this
    ///     anyway,
    ///
    /// so the netifd applier needs both shapes coerced to colon form.
    /// Returns `None` for inputs it doesn't recognise.
    pub fn canonicalise_ipv6(s: &str) -> Option<String> {
        if s.contains(':') {
            return Some(s.into());
        }
        let parts: Vec<&str> = s.split('.').collect();
        if parts.len() != 16 {
            return None;
        }
        let mut bytes = [0u8; 16];
        for (i, p) in parts.iter().enumerate() {
            bytes[i] = p.parse::<u8>().ok()?;
        }
        Some(format_ipv6_octets(&bytes))
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Serialize)]
pub struct CgcontrdpInfo {
    pub rows: Vec<CgcontrdpRow>,
}

impl CgcontrdpInfo {
    /// First row matching `cid` whose address parses as IPv4. The
    /// netifd applier reads gateway+DNS+MTU from this row.
    pub fn ipv4_row(&self, cid: u8) -> Option<&CgcontrdpRow> {
        self.rows
            .iter()
            .find(|r| r.cid == cid && matches!(r.family(), Some(IpFamily::V4)))
    }

    /// First row matching `cid` whose address parses as IPv6. PL
    /// mobile carriers dual-stack, so an applier that only consumes
    /// IPv4 leaves working IPv6 connectivity on the floor.
    pub fn ipv6_row(&self, cid: u8) -> Option<&CgcontrdpRow> {
        self.rows
            .iter()
            .find(|r| r.cid == cid && matches!(r.family(), Some(IpFamily::V6)))
    }
}

impl AtCommand for CgcontrdpQuery {
    const META: CommandMeta = CommandMeta::new(
        "+CGCONTRDP",
        Exclusivity::Concurrent,
        Duration::from_secs(2),
        None,
        // PDP_ACTIVE: querying RDP on an inactive context returns either
        // an empty response or an ERROR depending on firmware; the
        // orchestrator gates this behind successful CGACT.
        PreconditionMask::PDP_ACTIVE,
    );
    type Response = CgcontrdpInfo;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        if self.cid == 0 {
            return Err(EncodeErr::BadArgument);
        }
        let prefix = b"AT+CGCONTRDP=";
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
        let mut rows: Vec<CgcontrdpRow> = Vec::new();
        let mut saw_unknown_line = false;
        for raw in input.split(|&b| b == b'\n') {
            let line = trim_ascii(raw);
            if line.is_empty() || line == b"OK" {
                continue;
            }
            let body = match line.strip_prefix(b"+CGCONTRDP:") {
                Some(b) => trim_ascii(b),
                None => {
                    if !line.starts_with(b"+") {
                        saw_unknown_line = true;
                    }
                    continue;
                }
            };
            let mut f = CsvFields::new(body);
            let cid = f.next_u8()?;
            let bearer_id = parse_optional(&mut f, parse_u8)?;
            let apn = parse_optional_quoted(&mut f)?;
            let local_addr_subnet = parse_optional_quoted(&mut f)?.unwrap_or_default();
            let gateway = parse_optional_quoted(&mut f)?;
            let dns_prim = parse_optional_quoted(&mut f)?;
            let dns_sec = parse_optional_quoted(&mut f)?;
            // p_cscf_prim, p_cscf_sec, im_cn_signalling_flag,
            // lipa_indication — skip; we don't use them.
            let _ = parse_optional_quoted(&mut f);
            let _ = parse_optional_quoted(&mut f);
            let _ = parse_optional(&mut f, parse_u8);
            let _ = parse_optional(&mut f, parse_u8);
            let mtu = parse_optional(&mut f, parse_u16)?;
            rows.push(CgcontrdpRow {
                cid,
                bearer_id,
                apn,
                local_addr_subnet,
                gateway,
                dns_prim,
                dns_sec,
                mtu,
            });
        }
        if rows.is_empty() && saw_unknown_line {
            return Err(DecodeErr::WrongPrefix);
        }
        Ok(CgcontrdpInfo { rows })
    }
}

/// Format 16 raw bytes into the canonical RFC 5952 zero-compressed
/// IPv6 form. We do the colon-pair rendering ourselves rather than
/// pulling a dependency: this is the only place in the codebase that
/// produces an IPv6 string, and the input is always a fixed-length
/// 16-byte slice.
fn format_ipv6_octets(b: &[u8]) -> String {
    debug_assert_eq!(b.len(), 16);
    let groups: [u16; 8] = [
        u16::from_be_bytes([b[0], b[1]]),
        u16::from_be_bytes([b[2], b[3]]),
        u16::from_be_bytes([b[4], b[5]]),
        u16::from_be_bytes([b[6], b[7]]),
        u16::from_be_bytes([b[8], b[9]]),
        u16::from_be_bytes([b[10], b[11]]),
        u16::from_be_bytes([b[12], b[13]]),
        u16::from_be_bytes([b[14], b[15]]),
    ];
    // Find the longest run of zero groups for `::` compression. Per
    // RFC 5952 §4.2.3 ties go to the first run; matching that here so
    // round-trip output is stable.
    let (mut best_start, mut best_len) = (0usize, 0usize);
    let mut cur_start = 0usize;
    let mut cur_len = 0usize;
    for (i, g) in groups.iter().enumerate() {
        if *g == 0 {
            if cur_len == 0 {
                cur_start = i;
            }
            cur_len += 1;
            if cur_len > best_len {
                best_start = cur_start;
                best_len = cur_len;
            }
        } else {
            cur_len = 0;
        }
    }
    // Per RFC 5952 §4.2.2 the shorthand only collapses runs of two or more.
    let collapse = best_len >= 2;
    let mut out = String::with_capacity(40);
    let mut i = 0;
    while i < 8 {
        if collapse && i == best_start {
            out.push_str("::");
            i += best_len;
            continue;
        }
        if i > 0 && !out.ends_with(':') {
            out.push(':');
        }
        out.push_str(&format!("{:x}", groups[i]));
        i += 1;
    }
    if out.is_empty() {
        out.push_str("::");
    }
    out
}

fn popcount_u8s(b: &[u8]) -> u8 {
    b.iter().map(|x| x.count_ones() as u8).sum()
}

/// Parse an optional numeric field where both a missing field and an empty
/// field (`,,`) mean "absent". Differs from `CsvFields::opt_u8`, which treats
/// an empty field as a parse error rather than `None`.
fn parse_optional<T>(
    f: &mut CsvFields<'_>,
    parse: impl FnOnce(&[u8]) -> Result<T, DecodeErr>,
) -> Result<Option<T>, DecodeErr> {
    match f.optional() {
        Some(s) if !s.is_empty() => Ok(Some(parse(s)?)),
        _ => Ok(None),
    }
}

fn parse_optional_quoted(f: &mut CsvFields<'_>) -> Result<Option<String>, DecodeErr> {
    let Some(s) = f.optional() else {
        return Ok(None);
    };
    if s.is_empty() {
        return Ok(None);
    }
    let inner = parse_quoted(s);
    if inner.is_empty() {
        Ok(None)
    } else {
        Ok(Some(bytes_to_string(inner)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_query() {
        let mut buf = [0u8; 32];
        let n = CgcontrdpQuery { cid: 1 }.encode(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"AT+CGCONTRDP=1");
    }

    #[test]
    fn encode_rejects_cid_zero() {
        let mut buf = [0u8; 32];
        assert!(matches!(
            CgcontrdpQuery { cid: 0 }.encode(&mut buf),
            Err(EncodeErr::BadArgument)
        ));
    }

    #[test]
    fn decode_full_ipv4_row() {
        // Typical FM350 response on Orange PL: addr/30, dotted-quad
        // gateway, two DNS entries, MTU.
        let r = CgcontrdpQuery::decode(
            b"+CGCONTRDP: 1,5,\"internet\",\"10.179.10.249.255.255.255.252\",\
              \"10.179.10.250\",\"8.8.8.8\",\"8.8.4.4\",,,,,1500\r\nOK\r\n",
        )
        .unwrap();
        assert_eq!(r.rows.len(), 1);
        let row = &r.rows[0];
        assert_eq!(row.cid, 1);
        assert_eq!(row.bearer_id, Some(5));
        assert_eq!(row.apn.as_deref(), Some("internet"));
        assert_eq!(row.local_addr_subnet, "10.179.10.249.255.255.255.252");
        assert_eq!(row.gateway.as_deref(), Some("10.179.10.250"));
        assert_eq!(row.dns_prim.as_deref(), Some("8.8.8.8"));
        assert_eq!(row.dns_sec.as_deref(), Some("8.8.4.4"));
        assert_eq!(row.mtu, Some(1500));
        assert!(matches!(row.family(), Some(IpFamily::V4)));

        let (a, m) = row.ipv4_addr_and_mask().unwrap();
        assert_eq!(a, "10.179.10.249");
        assert_eq!(m, "255.255.255.252");
    }

    #[test]
    fn decode_dual_stack_two_rows_pl() {
        // Polish dual-stack: one IPv4 row + one IPv6 row, exactly the
        // shape Orange / Play hand back today.
        // IPv6 = 2001:db8::1 / 64
        let input = b"+CGCONTRDP: 1,5,\"internet\",\"10.179.10.249.255.255.255.252\",\"10.179.10.250\",\"8.8.8.8\",\"8.8.4.4\"\r\n\
                      +CGCONTRDP: 1,5,\"internet\",\"32.1.13.184.0.0.0.0.0.0.0.0.0.0.0.1.255.255.255.255.255.255.255.255.0.0.0.0.0.0.0.0\",\"32.1.13.184.0.0.0.0.0.0.0.0.0.0.0.254\",\"32.1.4.134.0.0.0.0.0.0.0.0.0.0.136.136\"\r\nOK\r\n";
        let r = CgcontrdpQuery::decode(input).unwrap();
        assert_eq!(r.rows.len(), 2);

        let v4 = r.ipv4_row(1).unwrap();
        assert_eq!(v4.gateway.as_deref(), Some("10.179.10.250"));

        let v6 = r.ipv6_row(1).unwrap();
        let (addr, prefix) = v6.ipv6_addr_and_prefix().unwrap();
        assert_eq!(addr, "2001:db8::1");
        assert_eq!(prefix, 64);
        // Gateway is the 16-octet form; canonicalise must collapse to colon form.
        let gw_canon = CgcontrdpRow::canonicalise_ipv6(v6.gateway.as_deref().unwrap()).unwrap();
        assert_eq!(gw_canon, "2001:db8::fe");
        // DNS in dotted form too.
        let dns_canon = CgcontrdpRow::canonicalise_ipv6(v6.dns_prim.as_deref().unwrap()).unwrap();
        assert_eq!(dns_canon, "2001:486::8888");
    }

    #[test]
    fn decode_no_optional_fields() {
        let r = CgcontrdpQuery::decode(
            b"+CGCONTRDP: 1,5,\"internet\",\"10.0.0.5.255.255.255.0\",\"10.0.0.1\"\r\nOK\r\n",
        )
        .unwrap();
        assert_eq!(r.rows.len(), 1);
        let row = &r.rows[0];
        assert_eq!(row.gateway.as_deref(), Some("10.0.0.1"));
        assert!(row.dns_prim.is_none());
        assert!(row.dns_sec.is_none());
    }

    #[test]
    fn canonicalise_ipv6_passes_colon_form_through() {
        assert_eq!(
            CgcontrdpRow::canonicalise_ipv6("2001:db8::1").as_deref(),
            Some("2001:db8::1")
        );
    }

    #[test]
    fn canonicalise_ipv6_rejects_bad_input() {
        assert!(CgcontrdpRow::canonicalise_ipv6("not.an.address").is_none());
        // 15 octets — short for IPv6.
        assert!(CgcontrdpRow::canonicalise_ipv6("0.0.0.0.0.0.0.0.0.0.0.0.0.0.0").is_none());
    }

    #[test]
    fn ipv6_prefix_popcount_handles_unaligned_masks() {
        // 0xFFFFFFFFC0000000…0 = /34 (32 + 2 set bits in the 5th byte)
        let row = CgcontrdpRow {
            cid: 1,
            local_addr_subnet:
                "32.1.13.184.0.0.0.1.0.0.0.0.0.0.0.0.255.255.255.255.192.0.0.0.0.0.0.0.0.0.0.0"
                    .into(),
            ..Default::default()
        };
        let (_, prefix) = row.ipv6_addr_and_prefix().unwrap();
        assert_eq!(prefix, 34);
    }

    #[test]
    fn ipv4_packed_form_round_trips() {
        let row = CgcontrdpRow {
            cid: 1,
            local_addr_subnet: "192.168.1.5.255.255.255.0".into(),
            ..Default::default()
        };
        let (a, m) = row.ipv4_addr_and_mask().unwrap();
        assert_eq!(a, "192.168.1.5");
        assert_eq!(m, "255.255.255.0");
    }

    #[test]
    fn family_classification() {
        let v4 = CgcontrdpRow {
            local_addr_subnet: "10.0.0.1.255.255.255.0".into(),
            ..Default::default()
        };
        assert!(matches!(v4.family(), Some(IpFamily::V4)));

        let v6 = CgcontrdpRow {
            local_addr_subnet:
                "32.1.13.184.0.0.0.0.0.0.0.0.0.0.0.1.255.255.255.255.255.255.255.255.0.0.0.0.0.0.0.0"
                    .into(),
            ..Default::default()
        };
        assert!(matches!(v6.family(), Some(IpFamily::V6)));

        let bad = CgcontrdpRow {
            local_addr_subnet: "10.0.0.1".into(),
            ..Default::default()
        };
        assert!(bad.family().is_none());
    }

    #[test]
    fn decode_no_rows_with_ok() {
        let r = CgcontrdpQuery::decode(b"OK\r\n").unwrap();
        assert!(r.rows.is_empty());
        assert!(r.ipv4_row(1).is_none());
        assert!(r.ipv6_row(1).is_none());
    }

    #[test]
    fn decode_garbage_without_cgcontrdp_is_wrong_prefix() {
        assert!(matches!(
            CgcontrdpQuery::decode(b"GARBAGE\r\nOK\r\n"),
            Err(DecodeErr::WrongPrefix)
        ));
    }
}
