//! `fn`-typed URC handlers + sink that bridge the AT engine's URC
//! reactor into `crate::sms::urc_queue`.
//!
//! Handlers are `fn(&[u8])` and the sink is `fn(&Urc)` — no captures,
//! no `dyn`, all state lives in the static queue.

use at_codec::parser::trim_ascii;
use at_codec::urc::{parse_cmti, parse_cusd, Urc, UrcParseErr};
use at_engine::session::Session;
use at_engine::transport::Transport;
use at_engine::urc::UrcPrefix;

use crate::sms::urc_queue;

const CMTI: UrcPrefix = UrcPrefix::new(b"+CMTI:");
const CUSD: UrcPrefix = UrcPrefix::new(b"+CUSD:");

/// Install SMS URC routing on `session`. Panics on a second call against
/// the same `Session` because the underlying `UrcRegistry::register`
/// rejects duplicate prefixes.
pub fn install<T: Transport>(session: &mut Session<T>) {
    session.register_urc(CMTI, cmti_handler);
    session.register_urc(CUSD, cusd_handler);
    session.set_urc_sink(urc_sink);
}

fn cmti_handler(body: &[u8]) {
    match parse_cmti(trim_ascii(body)) {
        Ok(urc) => enqueue(urc),
        Err(e) => bump_parse_err("cmti", e),
    }
}

fn cusd_handler(body: &[u8]) {
    match parse_cusd(trim_ascii(body)) {
        Ok(urc) => enqueue(urc),
        Err(e) => bump_parse_err("cusd", e),
    }
}

fn urc_sink(urc: &Urc) {
    match urc {
        Urc::Cmt { .. } | Urc::Cds { .. } => enqueue(urc.clone()),
        // CMTI / CUSD are routed via the prefix-handler table above; they
        // should never reach the sink. If a future wiring change does
        // route them here, the counter surfaces it on the first event so
        // we don't silently double-persist.
        Urc::Cmti { .. } => record("cellctl.sms.urc.unexpected_sink_route", &[("kind", "cmti")]),
        Urc::Cusd { .. } => record("cellctl.sms.urc.unexpected_sink_route", &[("kind", "cusd")]),
    }
}

fn enqueue(urc: Urc) {
    let kind: &'static str = match &urc {
        Urc::Cmti { .. } => "cellctl.sms.urc.cmti",
        Urc::Cusd { .. } => "cellctl.sms.urc.cusd",
        Urc::Cmt { .. } => "cellctl.sms.urc.cmt",
        Urc::Cds { .. } => "cellctl.sms.urc.cds",
    };
    let pushed = urc_queue::try_push(urc);
    record(kind, &[]);
    if !pushed {
        record("cellctl.sms.urc.dropped", &[]);
    }
}

fn bump_parse_err(kind: &'static str, e: UrcParseErr) {
    let reason = match e {
        UrcParseErr::Malformed => "malformed",
        UrcParseErr::BadNumber => "bad_number",
        UrcParseErr::BadHex => "bad_hex",
    };
    record(
        "cellctl.sms.urc.parse_err",
        &[("kind", kind), ("reason", reason)],
    );
}

fn record(name: &'static str, tags: &[(&'static str, &str)]) {
    crate::observe::emit_counter(name, 1, tags);
}
