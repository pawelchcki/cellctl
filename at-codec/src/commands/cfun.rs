//! AT+CFUN — radio functionality control.

use core::time::Duration;

use crate::command::{
    AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask, ScheduleHint,
};
use crate::encode::{u8_decimal_len, write_u8_decimal};
use crate::parser::{first_line_with_prefix, parse_u8, trim_ascii};

pub struct CfunSet {
    pub mode: u8,
}

impl AtCommand for CfunSet {
    const META: CommandMeta = CommandMeta::new(
        "+CFUN",
        Exclusivity::Sequential,
        Duration::from_secs(2),
        None,
        PreconditionMask::NONE,
    );
    type Response = ();

    fn schedule(&self) -> ScheduleHint {
        match self.mode {
            // Modes 0 (off), 4 (airplane), 7 (offline) put the modem in a
            // state where it stops responding to AT until re-probed; per
            // 3GPP TS 27.007 §8.2 these are the radio-off variants.
            0 | 4 | 7 => ScheduleHint::Override(Exclusivity::Disruptive),
            _ => ScheduleHint::Inherit,
        }
    }

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        encode_cfun_set(self.mode, out)
    }

    fn decode(input: &[u8]) -> Result<(), DecodeErr> {
        // AT+CFUN= replies with bare OK and no payload of its own. URC lines
        // (prefix `+`) may be interleaved before the OK; tolerate them. Any
        // other non-empty line is out-of-spec firmware behavior — surface it
        // instead of swallowing.
        for line in input.split(|&b| b == b'\n') {
            let line = trim_ascii(line);
            if line.is_empty() || line.starts_with(b"+") {
                continue;
            }
            return Err(DecodeErr::Malformed);
        }
        Ok(())
    }
}

pub struct CfunQuery;

impl AtCommand for CfunQuery {
    const META: CommandMeta = CommandMeta::new(
        "+CFUN",
        Exclusivity::Concurrent,
        Duration::from_millis(500),
        None,
        PreconditionMask::NONE,
    );
    type Response = u8;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+CFUN?";
        if out.len() < Q.len() {
            return Err(EncodeErr::BufferTooSmall {
                need: Q.len(),
                have: out.len(),
            });
        }
        out[..Q.len()].copy_from_slice(Q);
        Ok(Q.len())
    }

    fn decode(input: &[u8]) -> Result<u8, DecodeErr> {
        // 3GPP TS 27.007 §8.2 specifies "+CFUN: <fun>[,<rst>]". Some firmware
        // emits the optional `<rst>` field, some doesn't — accept both.
        let line = first_line_with_prefix(input, b"+CFUN:").ok_or(DecodeErr::WrongPrefix)?;
        let rest = trim_ascii(&line[b"+CFUN:".len()..]);
        let fun = match rest.iter().position(|&b| b == b',') {
            Some(comma) => &rest[..comma],
            None => rest,
        };
        parse_u8(fun)
    }
}

fn encode_cfun_set(mode: u8, out: &mut [u8]) -> Result<usize, EncodeErr> {
    const PREFIX: &[u8] = b"AT+CFUN=";
    let need = PREFIX.len() + u8_decimal_len(mode);
    if out.len() < need {
        return Err(EncodeErr::BufferTooSmall {
            need,
            have: out.len(),
        });
    }
    out[..PREFIX.len()].copy_from_slice(PREFIX);
    let n = write_u8_decimal(mode, &mut out[PREFIX.len()..]);
    Ok(PREFIX.len() + n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_cfun_set_4() {
        let mut buf = [0u8; 16];
        let n = CfunSet { mode: 4 }.encode(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"AT+CFUN=4");
    }

    #[test]
    fn encode_cfun_set_buffer_too_small() {
        let mut buf = [0u8; 4];
        let err = CfunSet { mode: 1 }.encode(&mut buf).unwrap_err();
        match err {
            EncodeErr::BufferTooSmall { need, have } => {
                assert_eq!(need, 9);
                assert_eq!(have, 4);
            }
            other => panic!("expected BufferTooSmall, got {other:?}"),
        }
    }

    #[test]
    fn schedule_disruptive_modes() {
        for m in [0u8, 4, 7] {
            assert!(matches!(
                CfunSet { mode: m }.schedule(),
                ScheduleHint::Override(Exclusivity::Disruptive)
            ));
        }
        for m in [1u8, 6] {
            assert!(matches!(
                CfunSet { mode: m }.schedule(),
                ScheduleHint::Inherit
            ));
        }
    }

    #[test]
    fn cfun_set_decode_tolerates_urc_lines() {
        assert!(CfunSet::decode(b"").is_ok());
        assert!(CfunSet::decode(b"\r\n").is_ok());
        // URC interleaving (e.g. +CREG: 1 between the request and OK) must
        // not turn a successful CFUN write into a Malformed decode.
        assert!(CfunSet::decode(b"\r\n+CREG: 1\r\n").is_ok());
        assert!(CfunSet::decode(b"+CGREG: 5\r\n+VENDOR: x\r\n").is_ok());
        // Non-URC content is still out-of-spec.
        assert!(matches!(
            CfunSet::decode(b"BUSY\r\n"),
            Err(DecodeErr::Malformed)
        ));
        assert!(matches!(
            CfunSet::decode(b"+CREG: 1\r\nBUSY\r\n"),
            Err(DecodeErr::Malformed)
        ));
    }

    #[test]
    fn encode_cfun_query() {
        let mut buf = [0u8; 16];
        let n = CfunQuery.encode(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"AT+CFUN?");
    }

    #[test]
    fn decode_cfun_query() {
        assert_eq!(CfunQuery::decode(b"+CFUN: 1\r\nOK\r\n").unwrap(), 1);
        assert_eq!(CfunQuery::decode(b"\r\n+CFUN: 4\r\n").unwrap(), 4);
    }

    #[test]
    fn decode_cfun_query_accepts_optional_rst() {
        assert_eq!(CfunQuery::decode(b"+CFUN: 1,0\r\n").unwrap(), 1);
        assert_eq!(CfunQuery::decode(b"+CFUN: 4,1\r\nOK\r\n").unwrap(), 4);
    }

    #[test]
    fn decode_cfun_query_bad() {
        assert!(matches!(
            CfunQuery::decode(b"OK\r\n"),
            Err(DecodeErr::WrongPrefix)
        ));
        assert!(matches!(
            CfunQuery::decode(b"+CFUN: oops\r\n"),
            Err(DecodeErr::BadNumber)
        ));
    }
}
