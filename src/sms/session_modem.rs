//! `ModemBus` impl wrapping a `Session<TtyTransport>`. Maps `DispatchErr`
//! to `SmsErr` and runs the configure/list/read/submit/delete/ussd round
//! trips through the engine.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::time::Duration;

use at_codec::command::PreconditionMask;
use at_codec::commands::cmgd::CmgdSet;
use at_codec::commands::cmgf::{CmgfQuery, CmgfSet};
use at_codec::commands::cmgl::CmglSet;
use at_codec::commands::cmgr::CmgrRead;
use at_codec::commands::cmgs::CmgsSubmit;
use at_codec::commands::cnmi::{CnmiQuery, CnmiSet};
use at_codec::commands::cpin::{CpinQuery, CpinStatus};
use at_codec::commands::cpms::{CpmsQuery, CpmsSet};
use at_codec::commands::cusd::CusdSet;
use at_codec::pdu::{gsm7, hex_decode, ucs2};
use at_codec::urc::Urc;
use at_engine::session::{DispatchErr, Session};
use at_engine::transport::Transport;

use sms::error::SmsErr;
use sms::metrics::Telemetry;
use sms::model::UssdResponse;
use sms::modem::{CmglEntry, ModemBus};

use crate::sms::telemetry_adapter::OBSERVE_SMS_TELEMETRY;
use crate::sms::urc_queue;

/// Synthetic DCS for bare `+CUSD: <m>` success URCs. 27.007 §7.15 makes
/// `<str>,<dcs>` optional; when the modem sends no DCS, use 23.038's CBS
/// language-table value 15 ("language unspecified") rather than pretending
/// the wire said 0 ("German").
pub(crate) const BARE_CUSD_FABRICATED_DCS: u8 = 15;

pub struct SessionModemBus<T: Transport> {
    session: Session<T>,
}

impl<T: Transport> SessionModemBus<T> {
    pub fn new(session: Session<T>) -> Self {
        Self { session }
    }

    /// Direct session access. Callers must not re-install URC
    /// handlers, swap the dump sink, or otherwise mutate engine
    /// configuration (would desync the SMS URC queue). Read-only
    /// dispatch (`session.dispatch(&AtCommand)`) — including the
    /// collector sweep's CSQ/CEREG/COPS/etc. — is fine because
    /// AT request/response framing is linear over the same
    /// transport.
    pub fn session_mut(&mut self) -> &mut Session<T> {
        &mut self.session
    }

    /// Replace the underlying session with a freshly-built one.
    ///
    /// Used by the daemon's transport-failure recovery arm: when the
    /// TTY wedges, the daemon re-opens it and hands a new
    /// `Session<TtyTransport>` here so the role keeps its cached
    /// `ServingCell` / `PdpContext` while the AT bus rebinds. Caller
    /// is responsible for ensuring the new session was constructed
    /// via `cellctl_session(...)` so URC handlers are installed.
    pub fn replace_session(&mut self, new: Session<T>) {
        self.session = new;
    }

    /// Read transport bytes for `slice` with no command in flight,
    /// dispatching URCs into `urc_queue`. Used by the daemon role
    /// between queue drains and by the USSD waiter while it polls
    /// the queue for `+CUSD:`.
    pub fn passive_drain(&mut self, slice: Duration) -> Result<(), SmsErr> {
        self.session.passive_drain(slice).map_err(map)
    }
}

impl<T: Transport> ModemBus for SessionModemBus<T> {
    fn reconcile(&mut self) -> Result<(), SmsErr> {
        // Probe the SIM first: every downstream command (CMGF/CPMS/CNMI
        // and the SMS round-trips) needs a usable SIM, and the modem's
        // own `+CME ERROR: 310` is less informative than naming the
        // actual `+CPIN?` status (e.g. `SIM PIN`, `EMPTY_EUICC`).
        let cpin = self.session.dispatch(&CpinQuery).map_err(map)?;
        match cpin {
            CpinStatus::Ready => {
                // Mirror into the engine's bitfield so any future
                // precondition gate sees the modem as ready without an
                // extra round-trip.
                self.session.state().set(PreconditionMask::SIM_READY);
            }
            other => {
                return Err(SmsErr::SimNotReady {
                    status: format!("{other:?}"),
                });
            }
        }
        // Query-then-SET-on-drift: each AT round-trip is small but the
        // log line "already configured" vs "applied N changes" is much
        // easier to reason about during a triage than a stream of blind
        // SETs. The wire cost of a successful query is roughly the same
        // as a successful SET, so steady-state cost is unchanged; the
        // win is on a freshly-rebooted modem where reconcile produces a
        // legible "drift detected: cmgf was 1, cnmi was 0,0,0,0,0" trail.
        if !self.session.dispatch(&CmgfQuery).map_err(map)? {
            // Modem is in TEXT mode (CMGF=1) — every PDU command would
            // fail until we flip it. Drift, not steady-state.
            self.session.dispatch(&CmgfSet { pdu: true }).map_err(map)?;
        }
        let cpms = self.session.dispatch(&CpmsQuery).map_err(map)?;
        if !cpms.all_stores_match("ME") {
            self.session
                .dispatch(&CpmsSet {
                    mem1: "ME",
                    mem2: "ME",
                    mem3: "ME",
                })
                .map_err(map)?;
        }
        let cnmi = self.session.dispatch(&CnmiQuery).map_err(map)?;
        if cnmi != CnmiSet::default() {
            self.session.dispatch(&CnmiSet::default()).map_err(map)?;
        }
        Ok(())
    }

    fn list(&mut self, status: u8) -> Result<Vec<CmglEntry>, SmsErr> {
        self.session.dispatch(&CmglSet { status }).map_err(map)
    }

    fn read_idx(&mut self, idx: u16) -> Result<(u8, Vec<u8>), SmsErr> {
        let r = self
            .session
            .dispatch(&CmgrRead { index: idx })
            .map_err(map)?;
        Ok((r.stat, r.pdu))
    }

    fn submit(&mut self, pdu: &[u8], tpdu_len: usize) -> Result<u8, SmsErr> {
        let cmd = CmgsSubmit {
            pdu: pdu.to_vec(),
            tpdu_len,
        };
        let r = self.session.dispatch_two_phase(&cmd).map_err(map)?;
        Ok(r.mr)
    }

    fn delete(&mut self, idx: u16, flag: Option<u8>) -> Result<(), SmsErr> {
        self.session
            .dispatch(&CmgdSet { index: idx, flag })
            .map_err(map)
    }

    fn ussd(&mut self, code: &str, timeout: Duration) -> Result<UssdResponse, SmsErr> {
        // Flush stale `+CUSD:` from an earlier round-trip — without this
        // the `wait_for` below would pop the previous response.
        let stale = urc_queue::discard_matching(|u| matches!(u, Urc::Cusd { .. }));
        if stale > 0 {
            OBSERVE_SMS_TELEMETRY.counter("ussd.urc.stale_discarded", stale as i64, &[]);
        }

        // The SET's OK is not the response; the modem returns the body as
        // a `+CUSD:` URC after the network replies.
        self.session
            .dispatch(&CusdSet {
                n: 1,
                code,
                dcs: 15,
            })
            .map_err(map)?;

        let now_fn = || crate::platform::clock_now_ns() / 1_000_000;
        let deadline_ms = now_fn().saturating_add(timeout.as_millis() as u64);
        let session = &mut self.session;
        let mut drain =
            |slice: Duration| -> Result<(), SmsErr> { session.passive_drain(slice).map_err(map) };
        let urc = urc_queue::wait_for(
            |u| matches!(u, Urc::Cusd { .. }),
            deadline_ms,
            &now_fn,
            &mut drain,
        )?;
        match urc {
            Some(Urc::Cusd { m, ussd_string }) => match ussd_string {
                Some(s) => {
                    let text = decode_ussd_text(&s.resp_hex, s.dcs)?;
                    Ok(UssdResponse {
                        stat: m,
                        text,
                        dcs: s.dcs,
                    })
                }
                // Bare `+CUSD: <m>`: `<m>` ≤ 1 is a textless success
                // (dialogue done / further action wanted); no `<dcs>`
                // was on the wire, so report 15 ("language unspecified").
                None if m <= 1 => Ok(UssdResponse {
                    stat: m,
                    text: String::new(),
                    dcs: BARE_CUSD_FABRICATED_DCS,
                }),
                // `<m>` ≥ 2 is a terminal error report per 27.007 §7.15
                // — surface it now instead of pretending it's a reply.
                None => Err(SmsErr::Modem(format!(
                    "USSD failed: +CUSD: {m} ({})",
                    cusd_m_failure_reason(m)
                ))),
            },
            Some(_) => unreachable!("predicate restricts to Urc::Cusd"),
            None => Err(SmsErr::Timeout {
                ms: timeout.as_millis() as u32,
            }),
        }
    }
}

/// Stable snake_case tag for a terminal `+CUSD: <m>` (m ≥ 2) received
/// without a `<str>` body — names per 27.007 §7.15's `<m>` table.
/// Shared by the sync round-trip above and the async session path in
/// [`crate::sms::daemon_role`].
pub(crate) fn cusd_m_failure_reason(m: u8) -> &'static str {
    match m {
        2 => "ussd_terminated_by_network",
        3 => "ussd_other_local_client_responded",
        4 => "ussd_operation_not_supported",
        5 => "ussd_network_time_out",
        _ => "ussd_no_string",
    }
}

pub(crate) fn decode_ussd_text(resp_hex: &[u8], dcs: u8) -> Result<String, SmsErr> {
    let bytes = hex_decode(resp_hex).map_err(|_| SmsErr::Codec("bad ussd hex"))?;
    // USSD `<dcs>` is a 23.038 CBS data coding scheme octet (27.007 §7.15).
    match dcs {
        // Coding group 0000 (0x00..0x0F): GSM-7 default alphabet, low
        // nibble is a 23.038 language code (15 = "language unspecified").
        // Modems commonly emit 0 or 15 for USSD without distinction.
        0x00..=0x0F => decode_gsm7_packed(&bytes),
        // 0x11: coding group 0001, UCS-2 "message preceded by language
        // indication" — decoded as plain UCS-2 (observed without the
        // language prefix on the FM350).
        0x11 => ucs2::decode(&bytes).map_err(|_| SmsErr::Codec("bad ussd ucs2")),
        // General data coding group (bits 7..4 = 0100..0111): TS 23.038 §5
        // uses bit 5 as the 23.042 compression flag and bits 3..2 as the
        // charset — 00 GSM-7, 01 8-bit data, 10 UCS-2. DCS 72 (0x48, UCS-2)
        // is what carriers commonly use for non-ASCII USSD responses (e.g.
        // Polish diacritics). Compressed text must not be fed through the
        // uncompressed decoders: that silently returns mojibake.
        0x40..=0x7F => {
            if dcs & 0x20 != 0 {
                return Err(SmsErr::Codec("compressed ussd dcs unsupported"));
            }
            match (dcs >> 2) & 0b11 {
                0b00 => decode_gsm7_packed(&bytes),
                0b10 => ucs2::decode(&bytes).map_err(|_| SmsErr::Codec("bad ussd ucs2")),
                // 8-bit data (01) and the reserved value (11) stay errors:
                // a silent lossy passthrough would render the payload as
                // garbage with no signal that we couldn't decode.
                _ => Err(SmsErr::Codec("unsupported ussd dcs")),
            }
        }
        // Unknown DCS: surface a real error so the CLI exits non-zero
        // and the operator can investigate.
        _ => Err(SmsErr::Codec("unsupported ussd dcs")),
    }
}

/// GSM-7 packed USSD body. 27.007 omits the septet count for `+CUSD:`;
/// derive it from the packed length. The expression `bytes.len() * 8 / 7`
/// returns ⌊8B/7⌋ — the maximum number of septets that fit. When the
/// modem packed an exact multiple of 7 bits, the last septet is real
/// data; otherwise it's zero-padding bits that decode to '@'. Strip a
/// single trailing '@' in that case so callers don't see a stray null
/// character.
fn decode_gsm7_packed(bytes: &[u8]) -> Result<String, SmsErr> {
    let count = bytes.len().saturating_mul(8) / 7;
    let mut s = gsm7::unpack(bytes, count, 0).map_err(|_| SmsErr::Codec("bad ussd gsm7"))?;
    if !(bytes.len() * 8).is_multiple_of(7) && s.ends_with('@') {
        s.pop();
    }
    Ok(s)
}

fn map(e: DispatchErr) -> SmsErr {
    SmsErr::Modem(format!("{e}"))
}

#[cfg(test)]
mod tests {
    use super::decode_ussd_text;
    use sms::error::SmsErr;

    #[test]
    fn decode_ussd_text_dcs15_default_alphabet() {
        // GSM-7 packed encoding of "hello": precomputed via the codec's
        // own encoder so the test stays in sync with `gsm7::pack`.
        let (packed, _) = at_codec::pdu::gsm7::encode("hello", 0).unwrap();
        let hex = at_codec::pdu::hex_encode(&packed);
        let s = decode_ussd_text(hex.as_bytes(), 15).unwrap();
        assert_eq!(s, "hello");
    }

    #[test]
    fn decode_ussd_text_dcs0_treated_as_gsm7() {
        let (packed, _) = at_codec::pdu::gsm7::encode("OK", 0).unwrap();
        let hex = at_codec::pdu::hex_encode(&packed);
        let s = decode_ussd_text(hex.as_bytes(), 0).unwrap();
        assert_eq!(s, "OK");
    }

    #[test]
    fn decode_ussd_text_dcs17_ucs2() {
        // UCS-2 BE bytes for "łódź" — modem encodes as UTF-16BE.
        let bytes = at_codec::pdu::ucs2::encode("łódź").unwrap();
        let hex = at_codec::pdu::hex_encode(&bytes);
        let s = decode_ussd_text(hex.as_bytes(), 17).unwrap();
        assert_eq!(s, "łódź");
    }

    /// DCS 72 (0x48): 23.038 general-data-coding group, charset bits
    /// 3..2 = 10 → UCS-2. Real carriers use it for non-ASCII USSD
    /// (e.g. Polish-diacritic balance replies); before the general-group
    /// support this hit the decode-error path and failed the session.
    #[test]
    fn decode_ussd_text_dcs72_general_group_ucs2() {
        let bytes = at_codec::pdu::ucs2::encode("Stan konta: 12,50 zł").unwrap();
        let hex = at_codec::pdu::hex_encode(&bytes);
        let s = decode_ussd_text(hex.as_bytes(), 72).unwrap();
        assert_eq!(s, "Stan konta: 12,50 zł");
    }

    /// General-data-coding group with charset bits 00 → GSM-7 packed
    /// (e.g. DCS 0x40 / 0x50 with no class bits).
    #[test]
    fn decode_ussd_text_general_group_gsm7() {
        let (packed, _) = at_codec::pdu::gsm7::encode("hello", 0).unwrap();
        let hex = at_codec::pdu::hex_encode(&packed);
        for dcs in [0x40u8, 0x50] {
            let s = decode_ussd_text(hex.as_bytes(), dcs).unwrap();
            assert_eq!(s, "hello", "dcs={dcs:#04x}");
        }
    }

    /// General-group 8-bit data (charset bits 01, e.g. 0x44) and the
    /// reserved charset (11, e.g. 0x4C) stay decode errors — no silent
    /// lossy passthrough.
    #[test]
    fn decode_ussd_text_general_group_8bit_and_reserved_error() {
        for dcs in [0x44u8, 0x4C] {
            let r = decode_ussd_text(b"4142", dcs);
            assert!(matches!(r, Err(SmsErr::Codec(_))), "dcs={dcs:#04x}");
        }
    }

    /// TS 23.038 §5 general-data-coding bit 5 marks 23.042-compressed
    /// text. We do not implement decompression, so these must be hard
    /// errors instead of feeding compressed bytes into GSM-7/UCS-2 and
    /// returning mojibake.
    #[test]
    fn decode_ussd_text_general_group_compressed_rejected() {
        for dcs in [0x60u8, 0x68, 0x7F] {
            let r = decode_ussd_text(b"4142", dcs);
            match r {
                Err(SmsErr::Codec(msg)) => {
                    assert!(msg.contains("compressed"), "dcs={dcs:#04x}: {msg}")
                }
                other => panic!("dcs={dcs:#04x}: expected compressed Codec error, got {other:?}"),
            }
        }
    }

    #[test]
    fn decode_ussd_text_unknown_dcs_errors() {
        let r = decode_ussd_text(b"4142", 42);
        assert!(matches!(r, Err(SmsErr::Codec(_))));
    }

    /// 27.007 §7.15 `<m>` ≥ 2 terminal-report vocabulary — pinned so
    /// the reason strings persisted into ussd.jsonl stay stable.
    #[test]
    fn cusd_m_failure_reason_names_27007_m_values() {
        assert_eq!(
            super::cusd_m_failure_reason(2),
            "ussd_terminated_by_network"
        );
        assert_eq!(
            super::cusd_m_failure_reason(4),
            "ussd_operation_not_supported"
        );
        assert_eq!(super::cusd_m_failure_reason(5), "ussd_network_time_out");
        assert_eq!(super::cusd_m_failure_reason(9), "ussd_no_string");
    }

    #[test]
    fn decode_ussd_text_bad_hex_errors() {
        let r = decode_ussd_text(b"NOTHEX", 15);
        assert!(matches!(r, Err(SmsErr::Codec(_))));
    }

    #[test]
    fn decode_ussd_text_strips_trailing_at_padding_septet() {
        // Single byte 0x00 packs into 1 septet's worth of zero bits
        // → unpack yields `count = 8/7 = 1` septets → '@'. Since
        // `(bytes.len() * 8) % 7 != 0`, the trailing '@' must be
        // stripped, leaving an empty string.
        let s = decode_ussd_text(b"00", 15).unwrap();
        assert_eq!(s, "");
    }
}
