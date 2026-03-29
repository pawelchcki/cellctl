use alloc::string::String;
use alloc::vec::Vec;

pub use at_codec::pdu::udh::ConcatRef;

/// Distinct log files persisted by `Storage` impls.
#[derive(Copy, Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogKind {
    Inbox,
    Outbox,
    Ussd,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, serde::Serialize, serde::Deserialize)]
pub struct MessageId(pub u64);

impl core::fmt::Display for MessageId {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    In,
    Out,
    Query,
    Response,
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Status {
    Received,
    Sent,
    Failed { reason: String },
    Pending,
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Message {
    pub id: MessageId,
    pub ts_unix_ms: u64,
    pub direction: Direction,
    pub peer: String,
    pub body: String,
    pub raw_pdu_hex: String,
    pub dcs: u8,
    pub status: Status,
    pub modem_index: Option<u16>,
    pub concat: Option<ConcatRef>,
    pub tags: Vec<String>,
}

/// On-disk record. `v` is the forward-compat hatch — readers must skip
/// records with unknown `v`. Storage impls are encouraged to surface the
/// skip via telemetry when their seam supports it (the JSONL impl in v1
/// has no `Telemetry` reference and silently drops; future impls may
/// emit `sms.store.skipped_unknown_version`).
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MessageRecord {
    pub v: u32,
    /// Tombstone marker; construct via `tombstone_for`.
    #[serde(default, skip_serializing_if = "core::ops::Not::not")]
    deleted: bool,
    #[serde(flatten)]
    pub msg: Message,
}

impl MessageRecord {
    pub const VERSION: u32 = 1;
    pub fn new(msg: Message) -> Self {
        Self {
            v: Self::VERSION,
            deleted: false,
            msg,
        }
    }
    /// Slim tombstone with only id + timestamp populated; body/PDU
    /// dominate live-record size, so dropping them keeps the log
    /// compact.
    pub fn tombstone_for(id: MessageId, ts_unix_ms: u64) -> Self {
        Self {
            v: Self::VERSION,
            deleted: true,
            msg: Message {
                id,
                ts_unix_ms,
                direction: Direction::In,
                peer: String::new(),
                body: String::new(),
                raw_pdu_hex: String::new(),
                dcs: 0,
                status: Status::Received,
                modem_index: None,
                concat: None,
                tags: Vec::new(),
            },
        }
    }
    pub fn is_deleted(&self) -> bool {
        self.deleted
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Filter {
    pub from: Option<String>,
    pub from_prefix: Option<String>,
    pub body_contains: Option<String>,
    pub since_ms: Option<u64>,
    pub unread_only: bool,
}

impl Filter {
    pub fn matches(&self, m: &Message) -> bool {
        if let Some(ref from) = self.from {
            if &m.peer != from {
                return false;
            }
        }
        if let Some(ref pfx) = self.from_prefix {
            if !m.peer.starts_with(pfx) {
                return false;
            }
        }
        if let Some(ref needle) = self.body_contains {
            if !m.body.contains(needle.as_str()) {
                return false;
            }
        }
        if let Some(since) = self.since_ms {
            if m.ts_unix_ms < since {
                return false;
            }
        }
        if self.unread_only {
            // "unread" = received and no `read` tag yet. Tags are advisory;
            // higher layers may persist a `read` tag when the user reads.
            if !matches!(m.direction, Direction::In) {
                return false;
            }
            if m.tags.iter().any(|t| t == "read") {
                return false;
            }
        }
        true
    }
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct UssdResponse {
    /// 0=no further action, 1=further action required, 2=session terminated.
    pub stat: u8,
    pub text: String,
    pub dcs: u8,
}
