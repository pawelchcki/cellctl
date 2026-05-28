//! Verifies that `cli_dispatch_json` produces well-formed JSON for the
//! parity-set commands. Drives the dispatcher with a `CannedTransport`
//! pre-loaded with realistic AT responses; the goal is "the JSON shape
//! that ops scripts will parse stays stable".

#![cfg(feature = "testing")]

extern crate alloc;

use alloc::collections::VecDeque;
use alloc::vec::Vec;

use cellctl::at::commands::cli_dispatch_json;
use cellctl::engine::session::Session;
use cellctl::engine::transport::{Transport, TransportError};

struct CannedTransport(VecDeque<Vec<u8>>);

impl CannedTransport {
    fn new(canned: &[&[u8]]) -> Self {
        Self(canned.iter().map(|b| b.to_vec()).collect())
    }
}

impl Transport for CannedTransport {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, TransportError> {
        let next = self.0.front_mut().ok_or(TransportError::WouldBlock)?;
        let n = core::cmp::min(buf.len(), next.len());
        buf[..n].copy_from_slice(&next[..n]);
        next.drain(..n);
        if next.is_empty() {
            self.0.pop_front();
        }
        Ok(n)
    }
    fn write_all(&mut self, _buf: &[u8]) -> Result<(), TransportError> {
        Ok(())
    }
}

fn dispatch(name: &str, canned: &[&[u8]]) -> Result<alloc::string::String, alloc::string::String> {
    let mut session = Session::new(CannedTransport::new(canned));
    cli_dispatch_json(name, &mut session)
}

#[test]
fn csq_returns_compact_json() {
    let json = dispatch("+CSQ", &[b"\r\n+CSQ: 23,99\r\nOK\r\n"]).unwrap();
    assert_eq!(json, r#"{"rssi":23,"ber":99}"#);
}

#[test]
fn cesq_emits_nr_fields_when_present() {
    let json = dispatch(
        "+CESQ",
        &[b"\r\n+CESQ: 99,99,255,255,15,80,255,255,255\r\nOK\r\n"],
    )
    .unwrap();
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(v["rsrp"], 80);
    assert_eq!(v["rsrq"], 15);
    assert_eq!(v["nr_rsrp"], 255);
}

#[test]
fn cereg_serializes_optional_tac_ci() {
    let json = dispatch(
        "+CEREG?",
        &[b"\r\n+CEREG: 2,1,\"01A4\",\"00B7C901\",7\r\nOK\r\n"],
    )
    .unwrap();
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(v["stat"], 1);
    assert_eq!(v["tac"], 0x01A4);
    assert_eq!(v["cell_id"], 0x00B7C901u64);
    assert_eq!(v["act"], 7);
}

#[test]
fn cgact_renders_rows_array() {
    let json = dispatch("+CGACT?", &[b"\r\n+CGACT: 1,1\r\n+CGACT: 2,0\r\nOK\r\n"]).unwrap();
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    let rows = v["rows"].as_array().expect("rows is an array");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["cid"], 1);
    assert_eq!(rows[0]["state"], 1);
    assert_eq!(rows[1]["cid"], 2);
    assert_eq!(rows[1]["state"], 0);
}

#[test]
fn unknown_command_returns_err() {
    let r = dispatch("+NOPE?", &[]);
    match r {
        Err(msg) => assert!(msg.contains("unknown"), "got: {msg}"),
        Ok(s) => panic!("expected unknown-command error, got Ok({s})"),
    }
}

#[test]
fn cli_commands_table_listed_in_canonical_order() {
    use cellctl::at::commands::CLI_COMMANDS;
    // Sweep order matters for `--all`: dashboard parity commands first,
    // vendor extras after. CSQ being the cheapest read pins position 0.
    assert_eq!(CLI_COMMANDS.first().copied(), Some("+CSQ"));
    assert!(CLI_COMMANDS.contains(&"+CFUN?"));
    let _: Vec<&&str> = CLI_COMMANDS.iter().collect();
}
