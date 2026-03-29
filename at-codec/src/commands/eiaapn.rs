//! AT+EIAAPN — FM350-specific "initial attach APN" hint.
//!
//! `AT+EIAAPN="<apn>",<pdp_type_num>` tells the modem which APN to use for
//! initial EPS attach (before the bearer is up). The integer encoding for
//! `<pdp_type_num>` is defined by 3GPP TS 24.008 §10.5.6.4: 1=IP, 2=IPV6,
//! 3=IPV4V6, 4=Non-IP — `PdpType::as_eiaapn_num` is the canonical mapping.
//!
//! The shell script issues `+EIAAPN` after `+CGDCONT` because the FM350
//! short-circuits initial attach if EIAAPN matches; without it, the modem
//! sometimes registers on a default-bearer APN that won't carry user
//! traffic.

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::commands::cgdcont::PdpType;
use crate::encode::validate_apn;

/// Setter form. Reuses [`PdpType`] so the orchestrator passes the same
/// value to `+CGDCONT` and `+EIAAPN`; the wire encoding is the integer
/// form `1`/`2`/`3`/`4` (NonIP).
pub struct EiaapnSet<'a> {
    pub apn: &'a str,
    pub pdp_type: PdpType,
}

impl<'a> AtCommand for EiaapnSet<'a> {
    const META: CommandMeta = CommandMeta::new(
        "+EIAAPN",
        Exclusivity::Sequential,
        Duration::from_secs(2),
        None,
        // Block a misuse: EIAAPN before CPIN=READY is a config bug.
        PreconditionMask::SIM_READY,
    );
    type Response = ();

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        validate_apn(self.apn)?;
        let prefix = b"AT+EIAAPN=";
        let pdp_num = self.pdp_type.as_eiaapn_num();
        let need = prefix.len() + 1 + self.apn.len() + 1 + 1 + 1; // "<apn>",N
        if out.len() < need {
            return Err(EncodeErr::BufferTooSmall {
                need,
                have: out.len(),
            });
        }
        let mut i = 0;
        out[..prefix.len()].copy_from_slice(prefix);
        i += prefix.len();
        out[i] = b'"';
        i += 1;
        out[i..i + self.apn.len()].copy_from_slice(self.apn.as_bytes());
        i += self.apn.len();
        out[i] = b'"';
        i += 1;
        out[i] = b',';
        i += 1;
        out[i] = b'0' + pdp_num;
        i += 1;
        Ok(i)
    }

    fn decode(_: &[u8]) -> Result<(), DecodeErr> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_ipv4v6() {
        let mut buf = [0u8; 64];
        let n = EiaapnSet {
            apn: "internet",
            pdp_type: PdpType::Ipv4V6,
        }
        .encode(&mut buf)
        .unwrap();
        assert_eq!(&buf[..n], b"AT+EIAAPN=\"internet\",3");
    }

    #[test]
    fn encode_ip_only_uses_pdp_num_1() {
        let mut buf = [0u8; 64];
        let n = EiaapnSet {
            apn: "fast.t-mobile.com",
            pdp_type: PdpType::Ip,
        }
        .encode(&mut buf)
        .unwrap();
        assert_eq!(&buf[..n], b"AT+EIAAPN=\"fast.t-mobile.com\",1");
    }

    #[test]
    fn encode_rejects_embedded_quote() {
        let mut buf = [0u8; 64];
        assert!(matches!(
            EiaapnSet {
                apn: "bad\"apn",
                pdp_type: PdpType::Ip,
            }
            .encode(&mut buf),
            Err(EncodeErr::BadArgument)
        ));
    }

    #[test]
    fn pdp_type_num_table() {
        assert_eq!(PdpType::Ip.as_eiaapn_num(), 1);
        assert_eq!(PdpType::Ipv6.as_eiaapn_num(), 2);
        assert_eq!(PdpType::Ipv4V6.as_eiaapn_num(), 3);
        assert_eq!(PdpType::NonIp.as_eiaapn_num(), 4);
    }
}
