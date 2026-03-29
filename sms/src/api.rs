//! High-level orchestration. Pure logic over `&dyn Storage` and
//! `&mut dyn ModemBus`. The bin crate calls these with concrete impls.

use alloc::format;
use alloc::string::ToString;
use alloc::vec::Vec;
use core::time::Duration;

use at_codec::pdu::deliver::SmsDeliver;
use at_codec::pdu::status::SmsStatus;
use at_codec::pdu::{hex_encode, PduErr};

use crate::encode::{build_submits_with, OutgoingPdu};
use crate::error::SmsErr;
use crate::metrics::Telemetry;
use crate::model::{
    Direction, Filter, LogKind, Message, MessageId, MessageRecord, Status, UssdResponse,
};
use crate::modem::ModemBus;
use crate::storage::Storage;
use crate::wait::WaitStrategy;

pub fn inbox(store: &dyn Storage, filter: &Filter) -> Result<Vec<Message>, SmsErr> {
    store.scan(LogKind::Inbox, filter)
}

pub fn read(store: &dyn Storage, id: MessageId) -> Result<Message, SmsErr> {
    store.read(LogKind::Inbox, id)
}

/// Send `body` to `to`. May result in multiple PDUs (one per UDH-concat
/// segment); each segment is appended as a Pending outbox record up
/// front, then completed (or failed) per segment as the modem responds.
/// Returns the **first** segment's MessageId for human-friendly tracking;
/// concat segments share the TP-MR-derived id chain in tags.
pub fn send(
    store: &dyn Storage,
    modem: &mut dyn ModemBus,
    telem: &dyn Telemetry,
    now_ms: u64,
    concat_ref: u8,
    to: &str,
    body: &str,
) -> Result<MessageId, SmsErr> {
    send_with(store, modem, telem, now_ms, concat_ref, to, body, false)
}

/// Like `send`, but lets callers force UCS-2 encoding (e.g. the
/// `cellctl sms send --ucs2` debugging knob).
#[allow(clippy::too_many_arguments)]
pub fn send_with(
    store: &dyn Storage,
    modem: &mut dyn ModemBus,
    telem: &dyn Telemetry,
    now_ms: u64,
    concat_ref: u8,
    to: &str,
    body: &str,
    force_ucs2: bool,
) -> Result<MessageId, SmsErr> {
    let pdus = build_submits_with(to, body, concat_ref, force_ucs2)?;
    send_built_with(
        store,
        modem,
        telem,
        now_ms,
        Submission {
            to,
            body,
            pdus: &pdus,
        },
    )
}

pub struct Submission<'a> {
    pub to: &'a str,
    pub body: &'a str,
    pub pdus: &'a [OutgoingPdu],
}

/// Submit pre-built PDUs. Splits from `send_with` so callers that
/// pre-validate (e.g. to decide whether to bump a concat reference)
/// don't build twice.
pub fn send_built_with(
    store: &dyn Storage,
    modem: &mut dyn ModemBus,
    telem: &dyn Telemetry,
    now_ms: u64,
    submission: Submission<'_>,
) -> Result<MessageId, SmsErr> {
    let Submission { to, body, pdus } = submission;
    let mut first_id: Option<MessageId> = None;
    for (i, p) in pdus.iter().enumerate() {
        let pending = MessageRecord::new(Message {
            id: MessageId(0),
            ts_unix_ms: now_ms,
            direction: Direction::Out,
            peer: to.to_string(),
            body: body.to_string(),
            raw_pdu_hex: hex_encode(&p.bytes),
            dcs: p.dcs,
            status: Status::Pending,
            modem_index: None,
            concat: None,
            tags: alloc::vec![format!("seg={}/{}", i + 1, pdus.len())],
        });
        let id = store.append(LogKind::Outbox, &pending)?;
        if first_id.is_none() {
            first_id = Some(id);
        }
        match modem.submit(&p.bytes, p.tpdu_len) {
            Ok(mr) => {
                let mut sent = pending.clone();
                sent.msg.id = id;
                sent.msg.status = Status::Sent;
                sent.msg.tags.push(format!("mr={mr}"));
                store.append(LogKind::Outbox, &sent)?;
                telem.counter("cellctl.sms.send.ok", 1, &[]);
            }
            Err(e) => {
                let mut failed = pending.clone();
                failed.msg.id = id;
                let reason = format!("{e}");
                failed.msg.status = Status::Failed {
                    reason: reason.clone(),
                };
                store.append(LogKind::Outbox, &failed)?;
                telem.counter("cellctl.sms.send.err", 1, &[("reason", reason.as_str())]);
                return Err(e);
            }
        }
    }
    first_id.ok_or(SmsErr::BadArg("send_built_with: empty pdus slice"))
}

/// Drain the modem's stored inbox via `CMGL=4` and persist each entry to
/// the JSONL inbox. Optionally deletes successfully-persisted messages.
///
/// A bad PDU on one entry must NOT abort the whole sweep: this is the
/// cold-start path, and a single corrupt slot would otherwise brick the
/// daemon's boot. Parse errors bump `sms.recv.parse_err{reason}` and the
/// loop continues; modem and storage errors still abort.
///
/// When `delete_after` is set, parse-failed slots are also purged from
/// modem storage with `sms.recv.parse_err_purged`. A permanently corrupt
/// slot (firmware glitch, hardware-flipped bit, status report we cannot
/// decode) would otherwise be re-listed every cold start and eventually
/// fill the inbox.
pub fn move_from_modem(
    store: &dyn Storage,
    modem: &mut dyn ModemBus,
    telem: &dyn Telemetry,
    now_ms: u64,
    delete_after: bool,
) -> Result<usize, SmsErr> {
    let entries = modem.list(4)?;
    let mut moved = 0usize;
    for entry in &entries {
        let m = match decode_inbound(now_ms, Some(entry.index), &entry.pdu) {
            Ok(m) => m,
            Err(e) => {
                telem.counter(
                    "cellctl.sms.recv.parse_err",
                    1,
                    &[("stage", "deliver_decode"), ("reason", e.reason_tag())],
                );
                if delete_after {
                    if let Err(de) = modem.delete(entry.index, None) {
                        telem.counter(
                            "cellctl.sms.recv.delete_err",
                            1,
                            &[("stage", "purge"), ("reason", de.reason_tag())],
                        );
                    } else {
                        telem.counter("cellctl.sms.recv.parse_err_purged", 1, &[]);
                    }
                }
                continue;
            }
        };
        store.append(LogKind::Inbox, &MessageRecord::new(m))?;
        telem.counter("cellctl.sms.recv.ok", 1, &[]);
        moved += 1;
        if delete_after {
            if let Err(e) = modem.delete(entry.index, None) {
                telem.counter(
                    "cellctl.sms.recv.delete_err",
                    1,
                    &[("stage", "after_persist"), ("reason", e.reason_tag())],
                );
            }
        }
    }
    Ok(moved)
}

/// Wait for a message matching `filter`. `WaitStrategy::TailWatch` polls
/// the storage tail; `WaitStrategy::Poll` drives `ModemBus::list(4)` on
/// the supplied modem (must be `Some`).
#[allow(clippy::too_many_arguments)]
pub fn wait_for(
    store: &dyn Storage,
    modem: Option<&mut dyn ModemBus>,
    telem: &dyn Telemetry,
    now_ms: u64,
    filter: &Filter,
    strategy: WaitStrategy,
    timeout: Duration,
    sleep: &dyn Fn(Duration),
    now_fn: &dyn Fn() -> u64,
) -> Result<Message, SmsErr> {
    let deadline_ms = now_ms.saturating_add(timeout.as_millis() as u64);
    match strategy {
        WaitStrategy::TailWatch => {
            // Initial scan for messages that already match.
            if let Some(m) = store.scan(LogKind::Inbox, filter)?.into_iter().next() {
                return Ok(m);
            }
            let mut tok = store.watch_tail(LogKind::Inbox)?;
            while now_fn() < deadline_ms {
                let new = store.poll_tail(&mut tok)?;
                for m in new {
                    if filter.matches(&m) {
                        return Ok(m);
                    }
                }
                sleep(Duration::from_millis(250));
            }
            Err(SmsErr::Timeout {
                ms: timeout.as_millis() as u32,
            })
        }
        WaitStrategy::Poll { interval } => {
            let modem = modem.ok_or(SmsErr::BadArg("Poll strategy needs a modem"))?;
            // Initial scan of the persisted inbox first — a previous CLI
            // invocation might have already moved the SMS.
            if let Some(m) = store.scan(LogKind::Inbox, filter)?.into_iter().next() {
                return Ok(m);
            }
            // Track modem-side indices we have already persisted in this
            // wait. Without this, every re-issue of `CMGL=4` re-appends the
            // same SMS to `inbox.jsonl` until a match shows up — bloating
            // storage and returning duplicates.
            let mut seen: alloc::vec::Vec<u16> = alloc::vec::Vec::new();
            while now_fn() < deadline_ms {
                let entries = modem.list(4)?;
                for e in entries {
                    if seen.contains(&e.index) {
                        continue;
                    }
                    seen.push(e.index);
                    let m = decode_inbound(now_fn(), Some(e.index), &e.pdu)?;
                    store.append(LogKind::Inbox, &MessageRecord::new(m.clone()))?;
                    telem.counter("cellctl.sms.recv.ok", 1, &[]);
                    if filter.matches(&m) {
                        return Ok(m);
                    }
                }
                sleep(interval);
            }
            Err(SmsErr::Timeout {
                ms: timeout.as_millis() as u32,
            })
        }
    }
}

pub fn ussd_send(
    modem: &mut dyn ModemBus,
    telem: &dyn Telemetry,
    code: &str,
    timeout: Duration,
) -> Result<UssdResponse, SmsErr> {
    match modem.ussd(code, timeout) {
        Ok(r) => {
            telem.counter("ussd.send.ok", 1, &[]);
            // `ussd.recv.ok` belongs to the response path: the v1
            // SessionModemBus stub does not wait for the `+CUSD:` URC, so
            // the body may be empty. Only count receive when a payload is
            // actually present, otherwise the metric exaggerates coverage.
            if !r.text.is_empty() {
                telem.counter("ussd.recv.ok", 1, &[]);
            }
            Ok(r)
        }
        Err(e) => {
            telem.counter("ussd.send.err", 1, &[]);
            Err(e)
        }
    }
}

/// Decode a CMGL/CMGR/CMT raw PDU into a Message ready for storage.
///
/// `modem_index` is `Some(slot)` when the PDU came from modem storage
/// (CMGL / CMGR), `None` when it was delivered unsolicited via `+CMT:`.
/// The two are not interchangeable: a synthetic zero would conflate
/// "delivered to TE, never stored" with "fetched from slot 0", and a
/// downstream consumer keying off `modem_index` (e.g. a future delete
/// pass) would address the wrong record.
pub fn decode_inbound(
    now_ms: u64,
    modem_index: Option<u16>,
    pdu: &[u8],
) -> Result<Message, SmsErr> {
    let d = SmsDeliver::decode_with_smsc(pdu).map_err(map_pdu_err)?;
    Ok(Message {
        id: MessageId(0),
        ts_unix_ms: now_ms,
        direction: Direction::In,
        peer: d.originator.to_msisdn(),
        body: d.body.clone(),
        raw_pdu_hex: hex_encode(pdu),
        dcs: d.dcs.raw,
        status: Status::Received,
        modem_index,
        concat: d.concat,
        tags: Vec::new(),
    })
}

/// Decode a CDS PDU and return its TP-MR for outbox correlation.
pub fn decode_status_report(pdu: &[u8]) -> Result<u8, SmsErr> {
    let s = SmsStatus::decode_with_smsc(pdu).map_err(map_pdu_err)?;
    Ok(s.mr)
}

fn map_pdu_err(e: PduErr) -> SmsErr {
    match e {
        PduErr::Truncated => SmsErr::Codec("pdu truncated"),
        PduErr::BadHex => SmsErr::Codec("bad pdu hex"),
        PduErr::BadAddress => SmsErr::Codec("bad address"),
        PduErr::BadDcs => SmsErr::Codec("bad dcs"),
        PduErr::BadUdh => SmsErr::Codec("bad udh"),
        PduErr::BadGsm7 => SmsErr::Codec("bad gsm7"),
        PduErr::BadUcs2 => SmsErr::Codec("bad ucs2"),
        PduErr::BadVp => SmsErr::Codec("bad vp"),
        PduErr::BufferTooSmall => SmsErr::Codec("buffer too small"),
        PduErr::OutOfRange => SmsErr::Codec("out of range"),
    }
}
