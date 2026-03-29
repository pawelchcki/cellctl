//! UDH concat reassembly across stored messages.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

use crate::model::{ConcatRef, Message};

/// Reassemble messages by concat ref. Singletons pass through unchanged.
/// Incomplete sets (missing segments) or sets with disagreeing `total`
/// values are passed through as-is so the caller still sees what arrived.
pub fn reassemble(messages: &[Message]) -> Vec<Message> {
    // Concat ref_id is an 8-bit (or 16-bit) counter scoped per sender, not
    // globally unique. Keying by ref_id alone would mix segments from
    // different peers that happen to share a counter — use (peer, ref_id)
    // so a collision across senders stays separate.
    let mut groups: BTreeMap<(String, u16), Vec<&Message>> = BTreeMap::new();
    let mut singletons: Vec<Message> = Vec::new();
    for m in messages {
        if let Some(c) = m.concat {
            groups
                .entry((m.peer.clone(), c.ref_id))
                .or_default()
                .push(m);
        } else {
            singletons.push(m.clone());
        }
    }
    let mut out = singletons;
    for (_, mut segs) in groups {
        let total = segs[0].concat.unwrap().total;
        // Some senders mistakenly recycle a ref_id with a different total
        // count. Treat that as "incomplete" and pass segments through
        // rather than glue mismatched halves together.
        let totals_agree = segs.iter().all(|m| m.concat.unwrap().total == total);
        if !totals_agree || segs.len() as u8 != total {
            for s in segs {
                out.push(s.clone());
            }
            continue;
        }
        segs.sort_by_key(|m| m.concat.unwrap().seq);
        let mut body = String::new();
        for s in &segs {
            body.push_str(&s.body);
        }
        let mut joined = segs[0].clone();
        joined.body = body;
        joined.concat = Some(ConcatRef {
            ref_id: segs[0].concat.unwrap().ref_id,
            total,
            seq: 1,
        });
        out.push(joined);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Direction, MessageId, Status};
    use alloc::string::ToString;
    use alloc::vec;

    fn seg(ref_id: u16, seq: u8, total: u8, body: &str) -> Message {
        Message {
            id: MessageId(ref_id as u64 * 10 + seq as u64),
            ts_unix_ms: 0,
            direction: Direction::In,
            peer: "+48".to_string(),
            body: body.to_string(),
            raw_pdu_hex: String::new(),
            dcs: 0,
            status: Status::Received,
            modem_index: None,
            concat: Some(ConcatRef { ref_id, seq, total }),
            tags: vec![],
        }
    }

    #[test]
    fn reassembles_two_segment_message() {
        let in_ = vec![seg(7, 2, 2, "world"), seg(7, 1, 2, "hello ")];
        let out = reassemble(&in_);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].body, "hello world");
    }

    #[test]
    fn singleton_passes_through() {
        let mut m = seg(0, 1, 1, "x");
        m.concat = None;
        let out = reassemble(&[m.clone()]);
        assert_eq!(out, vec![m]);
    }
}
