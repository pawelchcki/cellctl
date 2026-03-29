//! `Storage` impl over a directory of append-only JSONL files, one per
//! `LogKind`. Reads scan sequentially; writes append + `fsync` so a
//! crash mid-write leaves a truncated trailing line that the reader
//! silently skips (records are never rewritten in place).

use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use rustix::fd::AsFd;
use rustix::fs::{Mode, OFlags};

use sms::error::SmsErr;
use sms::model::{Filter, LogKind, Message, MessageId, MessageRecord};
use sms::storage::{Storage, TailToken};

use crate::platform::io::{read_all_fd, read_path_capped};

const TAIL_FILE: &str = "inbox.tail";

/// 16 MiB cap, well above any realistic SMS log on a router target;
/// bounds OOM risk if a state-dir filesystem or corrupted append
/// concatenates a malicious blob.
const MAX_LOG_BYTES: usize = 16 * 1024 * 1024;

pub struct JsonlStorage {
    root: String,
    inbox: spin::Mutex<()>,
    outbox: spin::Mutex<()>,
    ussd: spin::Mutex<()>,
    next_ids: [AtomicU64; 3],
    tail_counter: AtomicU64,
}

fn storage_err(op: &str, path: &str, e: rustix::io::Errno) -> SmsErr {
    SmsErr::Storage(format!("{op} {path}: {}", e.raw_os_error()))
}

impl JsonlStorage {
    pub fn open(state_dir: &str) -> Result<Arc<Self>, SmsErr> {
        let root = format!("{state_dir}/sms");
        ensure_dir(&root)?;
        let s = Arc::new(Self {
            root,
            inbox: spin::Mutex::new(()),
            outbox: spin::Mutex::new(()),
            ussd: spin::Mutex::new(()),
            next_ids: [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)],
            tail_counter: AtomicU64::new(0),
        });
        for log in [LogKind::Inbox, LogKind::Outbox, LogKind::Ussd] {
            let last = s.last_id(log)?;
            s.next_ids[log as usize].store(last, Ordering::Relaxed);
        }
        s.tail_counter
            .store(s.read_tail_counter()?, Ordering::Relaxed);
        s.repair_short_tail()?;
        Ok(s)
    }

    /// A `<16`-byte tail file (writer crashed mid-`bump_tail`) would
    /// short-circuit `poll_tail` on `counter == 0`; rebuild from the
    /// JSONL high-water id.
    fn repair_short_tail(&self) -> Result<(), SmsErr> {
        let path = format!("{}/{}", self.root, TAIL_FILE);
        match rustix::fs::stat(path.as_str()) {
            Ok(st) if (st.st_size as u64) >= 16 => Ok(()),
            Ok(_) => {
                crate::metric_counter!("cellctl.sms.store.tail_repaired", 1i64);
                let last = self.next_ids[LogKind::Inbox as usize].load(Ordering::Relaxed);
                self.bump_tail(last)
            }
            Err(rustix::io::Errno::NOENT) => Ok(()),
            Err(e) => Err(storage_err("stat", &path, e)),
        }
    }

    fn path(&self, log: LogKind) -> String {
        match log {
            LogKind::Inbox => format!("{}/inbox.jsonl", self.root),
            LogKind::Outbox => format!("{}/outbox.jsonl", self.root),
            LogKind::Ussd => format!("{}/ussd.jsonl", self.root),
        }
    }

    fn lock_for(&self, log: LogKind) -> &spin::Mutex<()> {
        match log {
            LogKind::Inbox => &self.inbox,
            LogKind::Outbox => &self.outbox,
            LogKind::Ussd => &self.ussd,
        }
    }

    fn read_all(&self, log: LogKind) -> Result<Vec<u8>, SmsErr> {
        let path = self.path(log);
        match read_path_capped(&path, MAX_LOG_BYTES) {
            Ok(Some(b)) => Ok(b),
            Ok(None) => Ok(Vec::new()),
            Err(e) => Err(storage_err("read", &path, e)),
        }
    }

    /// Tail-only read of `inbox.jsonl` from `offset`. Returns bytes up
    /// to and including the last `\n`, plus the byte position past that
    /// terminator. A trailing partial line is excluded — advancing past
    /// it would mint a duplicate id once the writer completes the line.
    fn read_inbox_tail(&self, offset: u64) -> Result<(Vec<u8>, u64), SmsErr> {
        let path = self.path(LogKind::Inbox);
        let fd = match rustix::fs::open(
            path.as_str(),
            OFlags::RDONLY | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => fd,
            Err(rustix::io::Errno::NOENT) => return Ok((Vec::new(), 0)),
            Err(e) => return Err(storage_err("open", &path, e)),
        };
        let size = rustix::fs::fstat(fd.as_fd())
            .map_err(|e| storage_err("fstat", &path, e))?
            .st_size as u64;
        if size <= offset {
            return Ok((Vec::new(), offset));
        }
        rustix::fs::seek(fd.as_fd(), rustix::fs::SeekFrom::Start(offset))
            .map_err(|e| storage_err("seek", &path, e))?;
        let bytes = read_all_fd(fd, MAX_LOG_BYTES).map_err(|e| storage_err("read", &path, e))?;
        match bytes.iter().rposition(|&b| b == b'\n') {
            Some(idx) => {
                let new_offset = offset + idx as u64 + 1;
                let mut out = bytes;
                out.truncate(idx + 1);
                Ok((out, new_offset))
            }
            None => Ok((Vec::new(), offset)),
        }
    }

    /// Stream-decode the JSONL bytes, calling `f` for each well-formed
    /// record. Trailing partial lines (no terminator) are silently
    /// tolerated; mid-stream parse failures bump `parse_err` so a
    /// corruption surfaces before `last_id` undercounts and mints a
    /// duplicate.
    fn for_each_record(bytes: &[u8], mut f: impl FnMut(MessageRecord)) {
        let mut iter = bytes.split(|&b| b == b'\n').peekable();
        while let Some(raw) = iter.next() {
            if raw.is_empty() {
                continue;
            }
            match serde_json::from_slice::<MessageRecord>(raw) {
                Ok(r) if r.v == MessageRecord::VERSION => f(r),
                Ok(r) => {
                    crate::metric_counter!(
                        "cellctl.sms.store.skipped_unknown_version", 1i64;
                        v = r.v.to_string()
                    );
                }
                Err(_) => {
                    if iter.peek().is_some() {
                        crate::metric_counter!("cellctl.sms.store.parse_err", 1i64);
                    }
                }
            }
        }
    }

    fn last_id(&self, log: LogKind) -> Result<u64, SmsErr> {
        let bytes = self.read_all(log)?;
        let mut last = 0u64;
        Self::for_each_record(&bytes, |r| {
            if r.msg.id.0 > last {
                last = r.msg.id.0;
            }
        });
        Ok(last)
    }

    fn append_raw(&self, log: LogKind, line: &[u8]) -> Result<(), SmsErr> {
        let path = self.path(log);
        let fd = rustix::fs::open(
            path.as_str(),
            OFlags::WRONLY | OFlags::APPEND | OFlags::CREATE | OFlags::CLOEXEC,
            Mode::from_bits_truncate(0o644),
        )
        .map_err(|e| storage_err("open", &path, e))?;
        crate::platform::io::write_all_fd(fd.as_fd(), line)
            .map_err(|e| storage_err("write", &path, e))?;
        crate::platform::io::write_all_fd(fd.as_fd(), b"\n")
            .map_err(|e| storage_err("write", &path, e))?;
        rustix::fs::fsync(fd.as_fd()).map_err(|e| storage_err("fsync", &path, e))?;
        Ok(())
    }

    /// 16-byte counter sidecar: `generation_le_u64 ++ nanos_le_u64`.
    /// The generation is monotonic — a tombstone reusing a low id still
    /// advances it, unblocking waiting `poll_tail`s.
    fn bump_tail(&self, last_id: u64) -> Result<(), SmsErr> {
        let prev = self.tail_counter.load(Ordering::Relaxed);
        let next = core::cmp::max(prev.saturating_add(1), last_id);
        let path = format!("{}/{}", self.root, TAIL_FILE);
        let fd = rustix::fs::open(
            path.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::TRUNC | OFlags::CLOEXEC,
            Mode::from_bits_truncate(0o644),
        )
        .map_err(|e| storage_err("open", &path, e))?;
        let mut buf = [0u8; 16];
        buf[..8].copy_from_slice(&next.to_le_bytes());
        buf[8..].copy_from_slice(&crate::platform::clock_now_ns().to_le_bytes());
        crate::platform::io::write_all_fd(fd.as_fd(), &buf)
            .map_err(|e| storage_err("write", &path, e))?;
        rustix::fs::fsync(fd.as_fd()).map_err(|e| storage_err("fsync", &path, e))?;
        self.tail_counter.store(next, Ordering::Relaxed);
        Ok(())
    }

    fn read_tail_counter(&self) -> Result<u64, SmsErr> {
        let path = format!("{}/{}", self.root, TAIL_FILE);
        let bytes = match read_path_capped(&path, 16) {
            Ok(Some(b)) => b,
            Ok(None) => return Ok(0),
            Err(e) => return Err(storage_err("read", &path, e)),
        };
        if bytes.len() < 8 {
            return Ok(0);
        }
        Ok(u64::from_le_bytes(bytes[..8].try_into().unwrap_or([0; 8])))
    }
}

impl JsonlStorage {
    /// Body of `append` minus the lock acquisition, so `delete` can
    /// hold the per-log lock across its read+decide+append without
    /// re-entering it here.
    fn append_locked(&self, log: LogKind, rec: &MessageRecord) -> Result<MessageId, SmsErr> {
        let mut rec = rec.clone();
        let next_id = &self.next_ids[log as usize];
        if rec.msg.id.0 == 0 {
            // Holding the per-log mutex makes the load/store pair race-free.
            let assigned = next_id.load(Ordering::Relaxed) + 1;
            rec.msg.id = MessageId(assigned);
        }
        let id = rec.msg.id;
        let line =
            serde_json::to_vec(&rec).map_err(|e| SmsErr::Storage(format!("serialize: {e}")))?;
        self.append_raw(log, &line)?;
        let cur = next_id.load(Ordering::Relaxed);
        if id.0 > cur {
            next_id.store(id.0, Ordering::Relaxed);
        }
        if matches!(log, LogKind::Inbox) {
            self.bump_tail(id.0)?;
        }
        Ok(id)
    }

    /// Last record observed for `id` in JSONL append-order — a
    /// tombstone written after a live record wins.
    fn latest_record(bytes: &[u8], id: MessageId) -> Option<MessageRecord> {
        let mut found: Option<MessageRecord> = None;
        Self::for_each_record(bytes, |r| {
            if r.msg.id == id {
                found = Some(r);
            }
        });
        found
    }
}

impl Storage for JsonlStorage {
    fn append(&self, log: LogKind, rec: &MessageRecord) -> Result<MessageId, SmsErr> {
        let _g = self.lock_for(log).lock();
        self.append_locked(log, rec)
    }

    fn scan(&self, log: LogKind, filter: &Filter) -> Result<Vec<Message>, SmsErr> {
        let bytes = self.read_all(log)?;
        let mut latest: alloc::collections::BTreeMap<u64, MessageRecord> =
            alloc::collections::BTreeMap::new();
        Self::for_each_record(&bytes, |r| {
            latest.insert(r.msg.id.0, r);
        });
        Ok(latest
            .into_values()
            .filter(|r| !r.is_deleted())
            .map(|r| r.msg)
            .filter(|m| filter.matches(m))
            .collect())
    }

    fn read(&self, log: LogKind, id: MessageId) -> Result<Message, SmsErr> {
        let bytes = self.read_all(log)?;
        match Self::latest_record(&bytes, id) {
            Some(r) if !r.is_deleted() => Ok(r.msg),
            Some(_) | None => Err(SmsErr::NotFound(id.to_string())),
        }
    }

    fn delete(&self, log: LogKind, id: MessageId) -> Result<(), SmsErr> {
        // Hold the per-log lock across read+decide+append so a
        // concurrent appender can't slip a record between the scan and
        // the tombstone — that would let two deletes both append, or
        // make a delete miss a just-inserted id and return NotFound.
        let _g = self.lock_for(log).lock();
        let bytes = self.read_all(log)?;
        let r = Self::latest_record(&bytes, id).ok_or_else(|| SmsErr::NotFound(id.to_string()))?;
        if r.is_deleted() {
            return Ok(());
        }
        // Tombstones drop the body + hex-encoded PDU; the live record
        // they shadow stays in the log for forensic recovery.
        let ts_ms = crate::platform::clock_now_unix_ms();
        self.append_locked(log, &MessageRecord::tombstone_for(id, ts_ms))?;
        Ok(())
    }

    fn watch_tail(&self, log: LogKind) -> Result<TailToken, SmsErr> {
        if !matches!(log, LogKind::Inbox) {
            return Err(SmsErr::BadArg("tail-watch is supported on inbox only"));
        }
        let last = self.next_ids[LogKind::Inbox as usize].load(Ordering::Relaxed);
        // Seed the byte cursor at the current end of the inbox so the
        // first `poll_tail` sees no historical records, only ones
        // appended after this point.
        let path = self.path(LogKind::Inbox);
        let last_offset = match rustix::fs::stat(path.as_str()) {
            Ok(st) => st.st_size as u64,
            Err(rustix::io::Errno::NOENT) => 0,
            Err(e) => return Err(storage_err("stat", &path, e)),
        };
        Ok(TailToken::new(
            MessageId(last),
            self.tail_counter.load(Ordering::Relaxed),
            last_offset,
        ))
    }

    fn poll_tail(&self, tok: &mut TailToken) -> Result<Vec<Message>, SmsErr> {
        // The in-memory atomic only advances when *this* process calls
        // `bump_tail`. A separate process (e.g. `cellctl sms wait` while
        // the daemon owns the modem) appends via its own JsonlStorage
        // instance and updates only the on-disk sidecar — without re-
        // reading it here, this watcher would wedge forever. Take the
        // max so the same-process fast path still avoids a stale-disk
        // race after our own `bump_tail`.
        let disk = self.read_tail_counter()?;
        let mem = self.tail_counter.load(Ordering::Relaxed);
        let counter = core::cmp::max(mem, disk);
        if counter > mem {
            self.tail_counter.store(counter, Ordering::Relaxed);
        }
        if counter == tok.opaque() {
            return Ok(Vec::new());
        }
        let prev_last = tok.last_id();
        let (bytes, new_offset) = self.read_inbox_tail(tok.last_offset())?;
        let mut new_by_id: alloc::collections::BTreeMap<u64, MessageRecord> =
            alloc::collections::BTreeMap::new();
        Self::for_each_record(&bytes, |r| {
            if r.msg.id.0 > prev_last.0 {
                new_by_id.insert(r.msg.id.0, r);
            }
        });
        // Advance the cursor past every observed id (live or
        // tombstoned) so a tombstone arriving alone still moves the
        // watermark — otherwise the next poll would see it again.
        let next_last = new_by_id
            .keys()
            .next_back()
            .map_or(prev_last, |&id| MessageId(id));
        tok.set(next_last, counter, new_offset);
        Ok(new_by_id
            .into_values()
            .filter(|r| !r.is_deleted())
            .map(|r| r.msg)
            .collect())
    }
}

fn ensure_dir(path: &str) -> Result<(), SmsErr> {
    match rustix::fs::mkdir(path, Mode::from_bits_truncate(0o755)) {
        Ok(_) | Err(rustix::io::Errno::EXIST) => Ok(()),
        Err(e) => Err(storage_err("mkdir", path, e)),
    }
}
