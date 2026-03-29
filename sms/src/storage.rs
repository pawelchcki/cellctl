use alloc::vec::Vec;

use crate::error::SmsErr;
use crate::model::{Filter, LogKind, Message, MessageId, MessageRecord};

/// Opaque tail-watch token. The concrete `Storage` impl chooses the
/// representation (inotify wd + last_seen id, or a poll cursor). Fields
/// are private so external callers can't mutate the cursor; impls
/// construct via `new` and update via `set`.
#[derive(Clone, Debug)]
pub struct TailToken {
    last_id: MessageId,
    opaque: u64,
    last_offset: u64,
}

impl TailToken {
    pub fn new(last_id: MessageId, opaque: u64, last_offset: u64) -> Self {
        Self {
            last_id,
            opaque,
            last_offset,
        }
    }
    pub fn last_id(&self) -> MessageId {
        self.last_id
    }
    pub fn opaque(&self) -> u64 {
        self.opaque
    }
    pub fn last_offset(&self) -> u64 {
        self.last_offset
    }
    pub fn set(&mut self, last_id: MessageId, opaque: u64, last_offset: u64) {
        self.last_id = last_id;
        self.opaque = opaque;
        self.last_offset = last_offset;
    }
}

pub trait Storage: Send + Sync {
    fn append(&self, log: LogKind, rec: &MessageRecord) -> Result<MessageId, SmsErr>;
    fn scan(&self, log: LogKind, filter: &Filter) -> Result<Vec<Message>, SmsErr>;
    fn read(&self, log: LogKind, id: MessageId) -> Result<Message, SmsErr>;
    fn watch_tail(&self, log: LogKind) -> Result<TailToken, SmsErr>;
    fn poll_tail(&self, tok: &mut TailToken) -> Result<Vec<Message>, SmsErr>;

    /// Soft-delete: append a `MessageRecord::deleted = true` tombstone.
    /// Tombstoned-record format is the durable contract; implementations
    /// that compact the log out-of-band MAY drop the underlying records
    /// on rotation.
    ///
    /// Post-delete contract:
    /// - `read(id)` returns `Err(NotFound)`.
    /// - `scan(...)` does not include the message.
    /// - `poll_tail` does not yield the message but MUST advance its
    ///   cursor past the tombstone, so a tombstone-only batch is not
    ///   re-emitted on the next call.
    /// - A second `delete(id)` after a successful first MUST return
    ///   `Ok(())` (idempotent).
    /// - `delete(id)` of a never-existed id returns `Err(NotFound)`.
    fn delete(&self, log: LogKind, id: MessageId) -> Result<(), SmsErr>;
}
