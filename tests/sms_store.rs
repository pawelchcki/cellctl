//! Storage smoke: append, scan, tolerate truncated trailing line.

#![cfg(feature = "testing")]

extern crate alloc;

use std::fs;
use std::process;

use cellctl::sms::JsonlStorage;
use sms::error::SmsErr;
use sms::model::{Direction, Message, MessageId, MessageRecord, Status};
use sms::storage::{Storage, TailToken};
use sms::Filter;
use sms::LogKind;

fn unique_dir(label: &str) -> String {
    format!("/tmp/cellctl-sms-test-{}-{}", label, process::id())
}

fn fresh_dir(label: &str) -> String {
    let d = unique_dir(label);
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn record(id: u64, body: &str, peer: &str) -> MessageRecord {
    MessageRecord::new(Message {
        id: MessageId(id),
        ts_unix_ms: 100 + id,
        direction: Direction::In,
        peer: peer.into(),
        body: body.into(),
        raw_pdu_hex: String::new(),
        dcs: 0,
        status: Status::Received,
        modem_index: None,
        concat: None,
        tags: Vec::new(),
    })
}

#[test]
fn append_assigns_monotonic_ids_and_scan_roundtrips() {
    let d = fresh_dir("monotonic");
    let s = JsonlStorage::open(&d).unwrap();
    let id1 = s
        .append(LogKind::Inbox, &record(0, "first", "+48"))
        .unwrap();
    let id2 = s
        .append(LogKind::Inbox, &record(0, "second", "+48"))
        .unwrap();
    assert_eq!(id1.0, 1);
    assert_eq!(id2.0, 2);

    let v = s.scan(LogKind::Inbox, &Filter::default()).unwrap();
    assert_eq!(v.len(), 2);
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn truncated_trailing_line_is_silently_ignored() {
    let d = fresh_dir("truncated");
    let s = JsonlStorage::open(&d).unwrap();
    let _ = s.append(LogKind::Inbox, &record(0, "a", "+48")).unwrap();
    let _ = s.append(LogKind::Inbox, &record(0, "b", "+48")).unwrap();
    // Truncate the file mid-second-line.
    let path = format!("{d}/sms/inbox.jsonl");
    let bytes = fs::read(&path).unwrap();
    fs::write(&path, &bytes[..bytes.len() / 2]).unwrap();
    // After truncation the second record may parse (we cut mid-line);
    // scan must not panic and append must continue assigning fresh ids.
    let s2 = JsonlStorage::open(&d).unwrap();
    let v = s2.scan(LogKind::Inbox, &Filter::default()).unwrap();
    assert!(!v.is_empty());
    let id3 = s2.append(LogKind::Inbox, &record(0, "c", "+48")).unwrap();
    // Whatever the truncation did, the next id is one more than the
    // largest valid id observed in the file.
    let max = v.iter().map(|m| m.id.0).max().unwrap_or(0);
    assert_eq!(id3.0, max + 1);
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn delete_excludes_from_scan_and_read() {
    let d = fresh_dir("delete-scan");
    let s = JsonlStorage::open(&d).unwrap();
    let id1 = s.append(LogKind::Inbox, &record(0, "a", "+48")).unwrap();
    let id2 = s.append(LogKind::Inbox, &record(0, "b", "+48")).unwrap();

    s.delete(LogKind::Inbox, id1).unwrap();

    let v = s.scan(LogKind::Inbox, &Filter::default()).unwrap();
    assert_eq!(v.len(), 1);
    assert_eq!(v[0].id, id2);

    match s.read(LogKind::Inbox, id1) {
        Err(SmsErr::NotFound(_)) => {}
        other => panic!("expected NotFound, got {other:?}"),
    }
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn delete_of_unknown_id_returns_not_found() {
    let d = fresh_dir("delete-unknown");
    let s = JsonlStorage::open(&d).unwrap();
    let _ = s.append(LogKind::Inbox, &record(0, "a", "+48")).unwrap();
    match s.delete(LogKind::Inbox, MessageId(999)) {
        Err(SmsErr::NotFound(_)) => {}
        other => panic!("expected NotFound, got {other:?}"),
    }
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn delete_is_idempotent_no_extra_record_appended() {
    let d = fresh_dir("delete-idem");
    let s = JsonlStorage::open(&d).unwrap();
    let id = s.append(LogKind::Inbox, &record(0, "a", "+48")).unwrap();

    s.delete(LogKind::Inbox, id).unwrap();
    let after_first = fs::read(format!("{d}/sms/inbox.jsonl")).unwrap().len();

    s.delete(LogKind::Inbox, id).unwrap();
    let after_second = fs::read(format!("{d}/sms/inbox.jsonl")).unwrap().len();

    assert_eq!(
        after_first, after_second,
        "second delete must not append a duplicate tombstone"
    );
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn poll_tail_does_not_emit_tombstoned_messages() {
    let d = fresh_dir("delete-tail");
    let s = JsonlStorage::open(&d).unwrap();
    let id_pre = s.append(LogKind::Inbox, &record(0, "pre", "+48")).unwrap();
    let mut tok: TailToken = s.watch_tail(LogKind::Inbox).unwrap();

    let _id_new = s.append(LogKind::Inbox, &record(0, "new", "+48")).unwrap();
    s.delete(LogKind::Inbox, id_pre).unwrap();

    let batch = s.poll_tail(&mut tok).unwrap();
    assert!(
        batch.iter().all(|m| m.body == "new"),
        "tombstone leaked into tail: {batch:?}"
    );
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn poll_tail_after_delete_of_old_still_emits_new() {
    // Regression: `delete` must not roll the tail counter backwards
    // and silently swallow live un-polled records appended between
    // `watch_tail` and `delete`.
    let d = fresh_dir("delete-old-poll-new");
    let s = JsonlStorage::open(&d).unwrap();
    let id_pre = s.append(LogKind::Inbox, &record(0, "pre", "+48")).unwrap();
    let mut tok: TailToken = s.watch_tail(LogKind::Inbox).unwrap();

    let _id_new = s.append(LogKind::Inbox, &record(0, "new", "+48")).unwrap();
    s.delete(LogKind::Inbox, id_pre).unwrap();

    let batch = s.poll_tail(&mut tok).unwrap();
    assert!(
        batch.iter().any(|m| m.body == "new"),
        "live record swallowed by delete-of-older: {batch:?}"
    );
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn delete_persists_across_reopen() {
    let d = fresh_dir("delete-reopen");
    let id = {
        let s = JsonlStorage::open(&d).unwrap();
        let id = s.append(LogKind::Inbox, &record(0, "a", "+48")).unwrap();
        s.delete(LogKind::Inbox, id).unwrap();
        id
    };
    let s2 = JsonlStorage::open(&d).unwrap();
    let v = s2.scan(LogKind::Inbox, &Filter::default()).unwrap();
    assert!(
        v.iter().all(|m| m.id != id),
        "tombstone did not survive reopen: {v:?}"
    );
    match s2.read(LogKind::Inbox, id) {
        Err(SmsErr::NotFound(_)) => {}
        other => panic!("expected NotFound after reopen, got {other:?}"),
    }
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn append_after_delete_does_not_reuse_id() {
    let d = fresh_dir("delete-readd");
    let s = JsonlStorage::open(&d).unwrap();
    let id1 = s.append(LogKind::Inbox, &record(0, "a", "+48")).unwrap();
    s.delete(LogKind::Inbox, id1).unwrap();
    let id2 = s.append(LogKind::Inbox, &record(0, "b", "+48")).unwrap();
    assert!(
        id2.0 > id1.0,
        "next append reused tombstoned id (id1={}, id2={})",
        id1.0,
        id2.0
    );
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn poll_tail_offset_advances_past_each_complete_record() {
    // The watch path must read only bytes appended since the last poll;
    // re-reading the whole inbox on every wakeup would scale linearly
    // with history. Indirect check: if the offset got reset, the second
    // poll would re-emit records seen in the first.
    let d = fresh_dir("tail-offset-advance");
    let s = JsonlStorage::open(&d).unwrap();
    let _ = s.append(LogKind::Inbox, &record(0, "seed", "+48")).unwrap();
    let mut tok = s.watch_tail(LogKind::Inbox).unwrap();

    let _ = s.append(LogKind::Inbox, &record(0, "a", "+48")).unwrap();
    let _ = s.append(LogKind::Inbox, &record(0, "b", "+48")).unwrap();
    let batch1 = s.poll_tail(&mut tok).unwrap();
    assert_eq!(batch1.len(), 2, "first poll: {batch1:?}");

    let _ = s.append(LogKind::Inbox, &record(0, "c", "+48")).unwrap();
    let batch2 = s.poll_tail(&mut tok).unwrap();
    assert_eq!(
        batch2.len(),
        1,
        "second poll re-read history instead of just the new tail: {batch2:?}"
    );
    assert!(batch2.iter().any(|m| m.body == "c"));
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn poll_tail_observes_other_instance_appends() {
    // `cellctl sms wait` and the daemon are separate processes that each
    // open their own JsonlStorage. The watcher must see appends made by
    // a sibling instance — without re-reading the on-disk tail counter,
    // its in-memory atomic stays pinned at startup and `poll_tail` wedges.
    let d = fresh_dir("tail-cross-instance");
    let watcher = JsonlStorage::open(&d).unwrap();
    let mut tok: TailToken = watcher.watch_tail(LogKind::Inbox).unwrap();

    // Sibling instance appends behind the watcher's back.
    let writer = JsonlStorage::open(&d).unwrap();
    let _ = writer
        .append(LogKind::Inbox, &record(0, "from-sibling", "+48"))
        .unwrap();
    drop(writer);

    let batch = watcher.poll_tail(&mut tok).unwrap();
    assert!(
        batch.iter().any(|m| m.body == "from-sibling"),
        "sibling-process append invisible to watcher: {batch:?}"
    );
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn poll_tail_does_not_advance_offset_past_partial_trailing_line() {
    // A writer crashed mid-line leaves bytes without a trailing `\n`.
    // The offset cursor must stop at the last complete newline so the
    // next poll re-reads the partial together with whatever the writer
    // appends to complete it — advancing past the partial would split
    // one logical record across two reads.
    let d = fresh_dir("tail-partial");
    let s = JsonlStorage::open(&d).unwrap();
    let mut tok = s.watch_tail(LogKind::Inbox).unwrap();

    let _ = s.append(LogKind::Inbox, &record(0, "a", "+48")).unwrap();
    let _ = s.append(LogKind::Inbox, &record(0, "b", "+48")).unwrap();

    let path = format!("{d}/sms/inbox.jsonl");
    let size_before_partial = fs::metadata(&path).unwrap().len();
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        f.write_all(br#"{"v":1,"msg":"#).unwrap();
    }

    let batch = s.poll_tail(&mut tok).unwrap();
    let bodies: Vec<_> = batch.iter().map(|m| m.body.as_str()).collect();
    assert!(
        bodies.contains(&"a") && bodies.contains(&"b"),
        "complete records missing from poll: {bodies:?}"
    );
    assert_eq!(
        tok.last_offset(),
        size_before_partial,
        "offset advanced into partial trailing line"
    );
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn short_tail_file_is_repaired_on_open() {
    let d = fresh_dir("short-tail");
    {
        let s = JsonlStorage::open(&d).unwrap();
        let _ = s.append(LogKind::Inbox, &record(0, "a", "+48")).unwrap();
        let _ = s.append(LogKind::Inbox, &record(0, "b", "+48")).unwrap();
    }
    // Truncate the tail file as a writer-crash would.
    let tail_path = format!("{d}/sms/inbox.tail");
    fs::write(&tail_path, [0u8; 4]).unwrap();
    // Reopening must repair the tail; a follow-up watch+poll must
    // observe new records rather than silently short-circuiting.
    let s = JsonlStorage::open(&d).unwrap();
    let mut tok = s.watch_tail(LogKind::Inbox).unwrap();
    let _ = s.append(LogKind::Inbox, &record(0, "c", "+48")).unwrap();
    let batch = s.poll_tail(&mut tok).unwrap();
    assert!(
        batch.iter().any(|m| m.body == "c"),
        "poll_tail wedged after short-tail repair: {batch:?}"
    );
    let _ = fs::remove_dir_all(&d);
}
