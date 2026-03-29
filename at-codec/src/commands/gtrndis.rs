//! AT+GTRNDIS — FM350-specific RNDIS data-path toggle.
//!
//! `AT+GTRNDIS=<state>,<cid>` enables or disables the RNDIS netdev binding
//! against an active PDP context. `<state>=1` arms the kernel-side
//! `rndis_host` driver against `<cid>`; `<state>=0` tears it down. The FM350
//! requires the bearer to already be up (`+CGACT=1,<cid>` accepted) before
//! it will accept `+GTRNDIS=1,<cid>` — the orchestrator places this step
//! immediately after `ActivatePdp` and gates dispatch on `PDP_ACTIVE`.
//!
//! Some firmware revisions return bare `ERROR` while still arming the
//! netdev; the recipe arm degrades gracefully on `Error`/`CME` rather than
//! failing the whole bringup.

use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::encode::{u8_decimal_len, write_u8_decimal};

/// Setter form. `state` must be 0 or 1 (the modem documents 0/1 only;
/// other integers vary across firmware and we refuse them here so a typo
/// surfaces as an `EncodeErr` rather than an opaque modem `ERROR`).
pub struct GtrndisSet {
    pub state: u8,
    pub cid: u8,
}

impl AtCommand for GtrndisSet {
    const META: CommandMeta = CommandMeta::new(
        "+GTRNDIS",
        Exclusivity::Sequential,
        Duration::from_secs(5),
        None,
        PreconditionMask::PDP_ACTIVE,
    );
    type Response = ();

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        if self.state > 1 {
            return Err(EncodeErr::BadArgument);
        }
        if self.cid == 0 {
            return Err(EncodeErr::BadArgument);
        }
        let prefix = b"AT+GTRNDIS=";
        let cid_len = u8_decimal_len(self.cid);
        let need = prefix.len() + 1 + 1 + cid_len;
        if out.len() < need {
            return Err(EncodeErr::BufferTooSmall {
                need,
                have: out.len(),
            });
        }
        out[..prefix.len()].copy_from_slice(prefix);
        let mut i = prefix.len();
        out[i] = b'0' + self.state;
        i += 1;
        out[i] = b',';
        i += 1;
        write_u8_decimal(self.cid, &mut out[i..i + cid_len]);
        Ok(need)
    }

    fn decode(_: &[u8]) -> Result<(), DecodeErr> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_enable() {
        let mut buf = [0u8; 32];
        let n = GtrndisSet { state: 1, cid: 1 }.encode(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"AT+GTRNDIS=1,1");
    }

    #[test]
    fn encode_disable() {
        let mut buf = [0u8; 32];
        let n = GtrndisSet { state: 0, cid: 1 }.encode(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"AT+GTRNDIS=0,1");
    }

    #[test]
    fn encode_two_digit_cid() {
        let mut buf = [0u8; 32];
        let n = GtrndisSet { state: 1, cid: 12 }.encode(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"AT+GTRNDIS=1,12");
    }

    #[test]
    fn encode_rejects_state_two() {
        let mut buf = [0u8; 32];
        assert!(matches!(
            GtrndisSet { state: 2, cid: 1 }.encode(&mut buf),
            Err(EncodeErr::BadArgument)
        ));
    }

    #[test]
    fn encode_rejects_cid_zero() {
        let mut buf = [0u8; 32];
        assert!(matches!(
            GtrndisSet { state: 1, cid: 0 }.encode(&mut buf),
            Err(EncodeErr::BadArgument)
        ));
    }

    #[test]
    fn encode_rejects_buffer_too_small() {
        let mut buf = [0u8; 4];
        assert!(matches!(
            GtrndisSet { state: 1, cid: 1 }.encode(&mut buf),
            Err(EncodeErr::BufferTooSmall { .. })
        ));
    }

    #[test]
    fn decode_empty_is_ok() {
        assert!(GtrndisSet::decode(b"").is_ok());
        assert!(GtrndisSet::decode(b"\r\n").is_ok());
    }
}
