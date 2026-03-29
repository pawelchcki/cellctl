//! Bounded ring of recently-observed cells, fed passively from the
//! `+CEREG` URC trickle (the modem fires one on every cell reselection
//! when `+CEREG=2` is set) plus the periodic sweep's `+CEREG?` query.
//!
//! Single-modem for v1: the URC handler is `fn(&[u8])` (no captures, no
//! `dyn`) so all state lives in a `spin::Mutex<CellHistory>` static.
//! Multi-modem will need a per-modem ring with a key threaded through
//! the handler, but that's out of scope until we actually run two
//! modems on the same daemon.

use alloc::vec::Vec;

use at_codec::commands::cereg::parse_cereg_urc_body;
use at_codec::parser::trim_ascii;
use at_codec::plmn::Plmn;
use at_engine::session::Session;
use at_engine::transport::Transport;
use at_engine::urc::UrcPrefix;

const CEREG_URC: UrcPrefix = UrcPrefix::new(b"+CEREG:");
const DEFAULT_CAP: usize = 32;

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct CellSighting {
    pub tac: u32,
    pub cell_id: u32,
    pub act: Option<u8>,
    pub plmn: Option<Plmn>,
    pub first_seen_ms: u64,
    pub last_seen_ms: u64,
    pub count: u32,
}

#[derive(Debug)]
pub struct CellHistory {
    cells: Vec<CellSighting>,
    cap: usize,
}

impl CellHistory {
    pub const fn new(cap: usize) -> Self {
        Self {
            cells: Vec::new(),
            cap,
        }
    }

    /// Record a sighting. Existing entry with matching `(tac, cell_id)`
    /// gets `last_seen_ms` + `count` bumped; `plmn` is filled in only
    /// when the new observation carries one (URC doesn't, sweep does).
    /// New entries evict the oldest `last_seen_ms` when the ring is
    /// full so a long-running daemon converges on the most-recent cap.
    pub fn observe(
        &mut self,
        tac: u32,
        cell_id: u32,
        act: Option<u8>,
        plmn: Option<Plmn>,
        now_ms: u64,
    ) {
        if let Some(existing) = self
            .cells
            .iter_mut()
            .find(|c| c.tac == tac && c.cell_id == cell_id)
        {
            existing.last_seen_ms = now_ms;
            existing.count = existing.count.saturating_add(1);
            if act.is_some() {
                existing.act = act;
            }
            if plmn.is_some() {
                existing.plmn = plmn;
            }
            return;
        }
        if self.cells.len() >= self.cap {
            // Evict the oldest by `last_seen_ms`. With cap=32 the linear
            // scan is cheap enough that a heap isn't worth the code.
            if let Some((idx, _)) = self
                .cells
                .iter()
                .enumerate()
                .min_by_key(|(_, c)| c.last_seen_ms)
            {
                self.cells.swap_remove(idx);
            }
        }
        self.cells.push(CellSighting {
            tac,
            cell_id,
            act,
            plmn,
            first_seen_ms: now_ms,
            last_seen_ms: now_ms,
            count: 1,
        });
    }

    /// Snapshot sorted by `last_seen_ms` descending — most recent first.
    pub fn snapshot(&self) -> Vec<CellSighting> {
        let mut v = self.cells.clone();
        v.sort_by_key(|c| core::cmp::Reverse(c.last_seen_ms));
        v
    }

    pub fn len(&self) -> usize {
        self.cells.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cells.is_empty()
    }
}

static GLOBAL: spin::Mutex<CellHistory> = spin::Mutex::new(CellHistory::new(DEFAULT_CAP));

/// External-observation entry point used by the sweep path (which has
/// access to the live PLMN from `ServingCell`). The URC path enters
/// through the registered handler below.
pub fn observe(tac: u32, cell_id: u32, act: Option<u8>, plmn: Option<Plmn>, now_ms: u64) {
    GLOBAL.lock().observe(tac, cell_id, act, plmn, now_ms);
}

pub fn snapshot() -> Vec<CellSighting> {
    GLOBAL.lock().snapshot()
}

/// Install the `+CEREG:` URC handler on `session`. Idempotency mirrors
/// `urc_handlers::install`: a second call against the same `Session`
/// panics because `register_urc` rejects duplicate prefixes.
pub fn install<T: Transport>(session: &mut Session<T>) {
    session.register_urc(CEREG_URC, cereg_urc_handler);
}

fn cereg_urc_handler(body: &[u8]) {
    let info = match parse_cereg_urc_body(trim_ascii(body)) {
        Ok(i) => i,
        Err(_) => {
            crate::observe::emit_counter("cellctl.modem.network.cereg_urc.parse_err", 1, &[]);
            return;
        }
    };
    if !info.registered() {
        return;
    }
    let (Some(tac), Some(cell_id)) = (info.tac, info.cell_id) else {
        // Short-form URC: no cell info to record.
        return;
    };
    let now_ms = crate::platform::clock_now_unix_ms();
    GLOBAL.lock().observe(tac, cell_id, info.act, None, now_ms);
    crate::observe::emit_counter("cellctl.modem.network.cereg_urc.observed", 1, &[]);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plmn(mcc: u16, mnc: u16) -> Plmn {
        Plmn {
            mcc,
            mnc,
            mnc_three_digit: false,
        }
    }

    #[test]
    fn observe_inserts_new() {
        let mut h = CellHistory::new(8);
        h.observe(0x01A4, 0x00B7C901, Some(7), Some(plmn(260, 3)), 1000);
        assert_eq!(h.len(), 1);
        let snap = h.snapshot();
        assert_eq!(snap[0].count, 1);
        assert_eq!(snap[0].first_seen_ms, 1000);
        assert_eq!(snap[0].last_seen_ms, 1000);
    }

    #[test]
    fn observe_dedupes_same_cell_bumps_count() {
        let mut h = CellHistory::new(8);
        h.observe(0x01A4, 0x00B7C901, Some(7), None, 1000);
        h.observe(0x01A4, 0x00B7C901, Some(7), Some(plmn(260, 3)), 2000);
        assert_eq!(h.len(), 1);
        let snap = h.snapshot();
        assert_eq!(snap[0].count, 2);
        assert_eq!(snap[0].first_seen_ms, 1000);
        assert_eq!(snap[0].last_seen_ms, 2000);
        // PLMN was None on first observation, filled in by second.
        assert_eq!(snap[0].plmn.map(|p| (p.mcc, p.mnc)), Some((260, 3)));
    }

    #[test]
    fn snapshot_orders_by_last_seen_desc() {
        let mut h = CellHistory::new(8);
        h.observe(1, 1, None, None, 1000);
        h.observe(2, 2, None, None, 3000);
        h.observe(3, 3, None, None, 2000);
        let snap = h.snapshot();
        assert_eq!(
            snap.iter().map(|c| c.cell_id).collect::<Vec<_>>(),
            alloc::vec![2, 3, 1]
        );
    }

    #[test]
    fn evicts_oldest_when_full() {
        let mut h = CellHistory::new(2);
        h.observe(1, 1, None, None, 1000);
        h.observe(2, 2, None, None, 2000);
        h.observe(3, 3, None, None, 3000);
        assert_eq!(h.len(), 2);
        let snap = h.snapshot();
        let ids: Vec<u32> = snap.iter().map(|c| c.cell_id).collect();
        assert!(ids.contains(&2));
        assert!(ids.contains(&3));
        assert!(!ids.contains(&1));
    }
}
