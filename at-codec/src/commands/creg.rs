//! AT+CREG — CS-domain network registration status.
//!
//! Per 3GPP TS 27.007 §7.2. `+CREG?` reports whether the UE has a
//! circuit-switched-domain attach in addition to the packet-switched
//! attach reported by `+CGREG`/`+CEREG`. The values 6/7 ("SMS only,
//! home/roaming") are the load-bearing case for the cellctl daemon:
//! they indicate the network granted a *partial* CS attach over SGs
//! (enough for SMS-over-NAS / `+CMTI`) but **not enough for USSD**.
//! `ussd_dispatch_async` consults this to fast-fail before burning the
//! 15 s timeout window on a request the network will silently drop.
//!
//! Response shape (n=0): `+CREG: <n>,<stat>`
//! Response shape (n=2): `+CREG: <n>,<stat>[,"<lac>","<ci>"[,<AcT>]]`
//!
//! v1 cellctl only consumes `<stat>` so we tolerate but ignore the
//! optional `<lac>` / `<ci>` / `<AcT>` tail — keeping the codec small.

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, CsvFields};

pub struct CregQuery;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct CregInfo {
    /// URC presentation level mirrored back from the modem.
    pub n: u8,
    /// CS-domain registration status. Per TS 27.007:
    /// 0=not registered, 1=registered home, 2=searching,
    /// 3=denied, 4=unknown, 5=registered roaming,
    /// **6=SMS-only home**, **7=SMS-only roaming**,
    /// 8=emergency only, 9=CSFB-not-preferred home,
    /// 10=CSFB-not-preferred roaming.
    pub stat: u8,
}

impl CregInfo {
    /// `true` when the UE has a full CS attach (USSD + SMS + voice).
    /// 6/7 ("SMS only") and 8 ("emergency only") deliberately return
    /// `false` — they look "registered" but USSD won't work.
    pub fn registered_full_cs(&self) -> bool {
        matches!(self.stat, 1 | 5)
    }

    /// `true` when the network granted only SMS-over-SGs and not the
    /// full CS bearer USSD needs. Hot signal for the USSD pre-flight
    /// check: on `sms_only()` the daemon fast-fails the USSD send
    /// rather than waiting for the network to silently drop it.
    pub fn sms_only(&self) -> bool {
        matches!(self.stat, 6 | 7)
    }
}

impl AtCommand for CregQuery {
    const META: CommandMeta = CommandMeta::new(
        "+CREG",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = CregInfo;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+CREG?";
        if out.len() < Q.len() {
            return Err(EncodeErr::BufferTooSmall {
                need: Q.len(),
                have: out.len(),
            });
        }
        out[..Q.len()].copy_from_slice(Q);
        Ok(Q.len())
    }

    fn decode(input: &[u8]) -> Result<Self::Response, DecodeErr> {
        let mut fields = CsvFields::new(body_after(input, b"+CREG:")?);
        let n = fields.next_u8()?;
        let stat = fields.next_u8()?;
        // The optional `,"<lac>","<ci>"[,<AcT>]` tail is intentionally
        // ignored — `+CEREG` already gives those for the LTE domain
        // and we don't use the CS-domain coordinates anywhere.
        Ok(CregInfo { n, stat })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_query() {
        let mut buf = [0u8; 16];
        let n = CregQuery.encode(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"AT+CREG?");
    }

    #[test]
    fn decode_full_cs_home() {
        let r = CregQuery::decode(b"+CREG: 0,1\r\nOK\r\n").unwrap();
        assert_eq!(r.stat, 1);
        assert!(r.registered_full_cs());
        assert!(!r.sms_only());
    }

    #[test]
    fn decode_full_cs_roaming() {
        let r = CregQuery::decode(b"+CREG: 0,5\r\nOK\r\n").unwrap();
        assert!(r.registered_full_cs());
        assert!(!r.sms_only());
    }

    /// `+CREG: 0,6` — the load-bearing case discovered on Orange + Play
    /// prepaid LTE SIMs in the FM350-GL. The CS-domain attach is
    /// SMS-only; USSD must fast-fail rather than wait for a network
    /// reply that's never coming.
    #[test]
    fn decode_sms_only_home_is_not_full_cs() {
        let r = CregQuery::decode(b"+CREG: 0,6\r\nOK\r\n").unwrap();
        assert_eq!(r.stat, 6);
        assert!(!r.registered_full_cs());
        assert!(r.sms_only());
    }

    #[test]
    fn decode_sms_only_roaming_is_not_full_cs() {
        let r = CregQuery::decode(b"+CREG: 0,7\r\nOK\r\n").unwrap();
        assert!(!r.registered_full_cs());
        assert!(r.sms_only());
    }

    #[test]
    fn decode_with_optional_tail_ignored() {
        // n=2 enriched form — modem includes <lac>/<ci>/<AcT>. We
        // ignore the tail; stat is still read correctly.
        let r = CregQuery::decode(b"+CREG: 2,1,\"00A1\",\"01234567\",7\r\nOK\r\n").unwrap();
        assert_eq!(r.stat, 1);
    }

    #[test]
    fn decode_missing_prefix_errors() {
        assert!(matches!(
            CregQuery::decode(b"OK\r\n"),
            Err(DecodeErr::WrongPrefix)
        ));
    }

    #[test]
    fn decode_missing_stat_errors() {
        assert!(matches!(
            CregQuery::decode(b"+CREG: 0\r\nOK\r\n"),
            Err(DecodeErr::Malformed)
        ));
    }
}
