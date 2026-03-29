//! Pure-Rust integration smoke tests for the `sms` crate's orchestration
//! API. Uses in-memory `Storage` and a scripted `ModemBus` mock.

use std::sync::Mutex;
use std::time::Duration;

use sms::error::SmsErr;
use sms::metrics::NO_TELEMETRY;
use sms::model::{Direction, UssdResponse};
use sms::modem::{CmglEntry, ModemBus};
use sms::{Filter, LogKind, Message, MessageId, MessageRecord, Storage, TailToken};

#[derive(Default)]
struct MemStore {
    inbox: Mutex<Vec<MessageRecord>>,
    outbox: Mutex<Vec<MessageRecord>>,
    ussd: Mutex<Vec<MessageRecord>>,
}

impl MemStore {
    fn pick(&self, kind: LogKind) -> &Mutex<Vec<MessageRecord>> {
        match kind {
            LogKind::Inbox => &self.inbox,
            LogKind::Outbox => &self.outbox,
            LogKind::Ussd => &self.ussd,
        }
    }
}

impl Storage for MemStore {
    fn append(&self, log: LogKind, rec: &MessageRecord) -> Result<MessageId, SmsErr> {
        let mut g = self.pick(log).lock().unwrap();
        let mut rec = rec.clone();
        if rec.msg.id.0 == 0 {
            rec.msg.id = MessageId(g.len() as u64 + 1);
        }
        let id = rec.msg.id;
        g.push(rec);
        Ok(id)
    }
    fn scan(&self, log: LogKind, filter: &Filter) -> Result<Vec<Message>, SmsErr> {
        let g = self.pick(log).lock().unwrap();
        Ok(g.iter()
            .map(|r| r.msg.clone())
            .filter(|m| filter.matches(m))
            .collect())
    }
    fn read(&self, log: LogKind, id: MessageId) -> Result<Message, SmsErr> {
        let g = self.pick(log).lock().unwrap();
        g.iter()
            .map(|r| r.msg.clone())
            .find(|m| m.id == id)
            .ok_or_else(|| SmsErr::NotFound(format!("{id}")))
    }
    fn watch_tail(&self, log: LogKind) -> Result<TailToken, SmsErr> {
        let g = self.pick(log).lock().unwrap();
        Ok(TailToken::new(MessageId(g.len() as u64), 0, 0))
    }
    fn poll_tail(&self, tok: &mut TailToken) -> Result<Vec<Message>, SmsErr> {
        let g = self.pick(LogKind::Inbox).lock().unwrap();
        let prev_last = tok.last_id();
        let new: Vec<Message> = g
            .iter()
            .filter(|r| r.msg.id.0 > prev_last.0)
            .map(|r| r.msg.clone())
            .collect();
        if let Some(last) = g.last() {
            tok.set(last.msg.id, tok.opaque(), 0);
        }
        Ok(new)
    }
    fn delete(&self, _log: LogKind, _id: MessageId) -> Result<(), SmsErr> {
        Err(SmsErr::BadArg("delete not supported by api_smoke fake"))
    }
}

#[derive(Default)]
struct MockBus {
    list_replies: Vec<Vec<CmglEntry>>,
    submit_mr: Vec<u8>,
    deletions: Vec<u16>,
}

impl ModemBus for MockBus {
    fn reconcile(&mut self) -> Result<(), SmsErr> {
        Ok(())
    }
    fn list(&mut self, _status: u8) -> Result<Vec<CmglEntry>, SmsErr> {
        Ok(self.list_replies.pop().unwrap_or_default())
    }
    fn read_idx(&mut self, _idx: u16) -> Result<(u8, Vec<u8>), SmsErr> {
        Err(SmsErr::NotFound("read_idx not stubbed".into()))
    }
    fn submit(&mut self, _pdu: &[u8], _tpdu_len: usize) -> Result<u8, SmsErr> {
        Ok(self.submit_mr.pop().unwrap_or(1))
    }
    fn delete(&mut self, idx: u16, _flag: Option<u8>) -> Result<(), SmsErr> {
        self.deletions.push(idx);
        Ok(())
    }
    fn ussd(&mut self, code: &str, _t: Duration) -> Result<UssdResponse, SmsErr> {
        Ok(UssdResponse {
            stat: 0,
            text: format!("echo: {code}"),
            dcs: 15,
        })
    }
}

#[test]
fn send_writes_pending_then_sent_records() {
    let store = MemStore::default();
    let mut bus = MockBus {
        submit_mr: vec![17],
        ..Default::default()
    };
    let id = sms::api::send(
        &store,
        &mut bus,
        &NO_TELEMETRY,
        1_000_000,
        1,
        "+48555000111",
        "hi",
    )
    .unwrap();
    assert_eq!(id.0, 1);
    let g = store.outbox.lock().unwrap();
    assert_eq!(g.len(), 2); // pending + sent
    assert_eq!(g[0].msg.status, sms::Status::Pending);
    assert!(matches!(g[1].msg.status, sms::Status::Sent));
}

#[test]
fn move_from_modem_persists_inbound_pdu() {
    // Build a real DELIVER PDU from the at-codec helpers so the test
    // exercises the actual decode path.
    let mut pdu: Vec<u8> = Vec::new();
    pdu.push(0x00); // no SMSC
    pdu.push(0x04); // first octet
    let origin = at_codec::pdu::address::Address {
        ton: at_codec::pdu::address::Ton::International,
        npi: 1,
        digits: "48555000111".into(),
    };
    origin.encode(&mut pdu).unwrap();
    pdu.push(0x00); // PID
    pdu.push(0x00); // DCS = GSM7
    pdu.extend_from_slice(&[0; 7]);
    pdu.push(5);
    let (packed, _) = at_codec::pdu::gsm7::encode("hello", 0).unwrap();
    pdu.extend_from_slice(&packed);

    let store = MemStore::default();
    let mut bus = MockBus {
        list_replies: vec![vec![CmglEntry {
            index: 1,
            stat: 0,
            pdu,
        }]],
        ..Default::default()
    };
    let n = sms::api::move_from_modem(&store, &mut bus, &NO_TELEMETRY, 42, true).unwrap();
    assert_eq!(n, 1);
    let g = store.inbox.lock().unwrap();
    assert_eq!(g.len(), 1);
    assert_eq!(g[0].msg.body, "hello");
    assert_eq!(g[0].msg.peer, "+48555000111");
    assert_eq!(bus.deletions, vec![1]);
}

#[test]
fn wait_for_returns_already_persisted_message() {
    let store = MemStore::default();
    store
        .append(
            LogKind::Inbox,
            &MessageRecord::new(Message {
                id: MessageId(0),
                ts_unix_ms: 100,
                direction: Direction::In,
                peer: "+48999".into(),
                body: "Activate code 1234".into(),
                raw_pdu_hex: String::new(),
                dcs: 0,
                status: sms::Status::Received,
                modem_index: None,
                concat: None,
                tags: vec![],
            }),
        )
        .unwrap();
    let f = Filter {
        from_prefix: Some("+48".into()),
        body_contains: Some("Activate".into()),
        ..Default::default()
    };
    let m = sms::api::wait_for(
        &store,
        None,
        &NO_TELEMETRY,
        100,
        &f,
        sms::WaitStrategy::TailWatch,
        Duration::from_secs(1),
        &|_| {},
        &|| 100,
    )
    .unwrap();
    assert_eq!(m.body, "Activate code 1234");
}
