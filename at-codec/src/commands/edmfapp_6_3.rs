//! AT+EDMFAPP=6,3 — per-cell DL/UL records (Mediatek Fibocom carrier-info).
//!
//! Live response is a flat list of cell records, alternating 9-field DL
//! records and 7-field UL records, optionally followed by a 2-field
//! trailing sentinel pair:
//!
//! ```text
//! +EDMFAPP: 6,3, <DL>(9), <UL>(7), [<DL>(9), <UL>(7),] [<sentinel>(2)]
//! ```
//!
//! Observed shapes: 32 fields (LTE+NR-NSA, 4 records, no sentinel) and
//! 18 fields (LTE-only, 2 records + 2-field trailing zero sentinel).
//!
//! Per `docs/probe-results.md` the per-record fields are:
//!
//! - DL (9): cell_idx, secondary, state, band, bw_class, mcs, modulation, pci, arfcn
//! - UL (7): cell_idx, secondary, state, band, bw_class,                       pci, arfcn
//!
//! Direction is inferred from the field count; we don't trust a magic byte
//! that varies between firmwares. We greedily peel `(DL,UL)` pairs; once
//! fewer than 7 fields remain (or fewer than 9 at a DL boundary), the rest
//! becomes `trailing`.

use alloc::vec::Vec;
use core::time::Duration;

use crate::command::{AtCommand, CommandMeta, DecodeErr, EncodeErr, Exclusivity, PreconditionMask};
use crate::parser::{body_after, CsvFields};

pub struct Edmfapp63;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub enum CellDirection {
    #[serde(rename = "dl")]
    Dl,
    #[serde(rename = "ul")]
    Ul,
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct CellRecord {
    pub direction: CellDirection,
    pub cell_idx: i32,
    pub secondary: i32,
    pub state: i32,
    pub band: i32,
    pub bw_class: i32,
    /// DL only — modulation/coding scheme. `None` for UL records.
    pub mcs: Option<i32>,
    /// DL only — modulation/RI indicator. `None` for UL records.
    pub modulation: Option<i32>,
    pub pci: i32,
    pub arfcn: i32,
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct Edmfapp63Data {
    pub cells: Vec<CellRecord>,
    /// Leftover ints after the last full `(DL,UL)` pair. Empty for full
    /// LTE+NR-NSA captures; contains the 2-field zero sentinel when only
    /// one carrier (LTE-only) is reported.
    pub trailing: Vec<i32>,
}

impl AtCommand for Edmfapp63 {
    const META: CommandMeta = CommandMeta::new(
        "+EDMFAPP=6,3",
        Exclusivity::Concurrent,
        Duration::from_secs(1),
        None,
        PreconditionMask::NONE,
    );
    type Response = Edmfapp63Data;

    fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeErr> {
        const Q: &[u8] = b"AT+EDMFAPP=6,3";
        if out.len() < Q.len() {
            return Err(EncodeErr::BufferTooSmall {
                need: Q.len(),
                have: out.len(),
            });
        }
        out[..Q.len()].copy_from_slice(Q);
        Ok(Q.len())
    }

    fn decode(input: &[u8]) -> Result<Self::Response, DecodeErr> {
        let mut f = CsvFields::new(body_after(input, b"+EDMFAPP:")?);
        let prefix_a = f.next_i32()?;
        let prefix_b = f.next_i32()?;
        if (prefix_a, prefix_b) != (6, 3) {
            return Err(DecodeErr::Malformed);
        }

        let mut tail: Vec<i32> = Vec::new();
        while let Some(field) = f.optional() {
            tail.push(crate::parser::parse_i32(field)?);
        }

        // Greedy split: peel `(DL=9, UL=7)` pairs while at least 16 fields
        // remain. Only two leftover shapes are observed in real captures:
        // empty (LTE+NR-NSA) or the 2-field zero sentinel (LTE-only). A
        // longer or odd tail (e.g. an orphan 9-field DL record from a
        // truncated firmware reply) would land here invisibly as positional
        // ints, so reject it as Malformed instead of burying half a record.
        let mut cells = Vec::new();
        let mut i = 0usize;
        while tail.len() - i >= 16 {
            cells.push(decode_record(&tail[i..i + 9], 9)?);
            i += 9;
            cells.push(decode_record(&tail[i..i + 7], 7)?);
            i += 7;
        }
        let trailing = tail[i..].to_vec();
        if !matches!(trailing.len(), 0 | 2) {
            return Err(DecodeErr::Malformed);
        }

        Ok(Edmfapp63Data { cells, trailing })
    }
}

fn decode_record(slice: &[i32], arity: usize) -> Result<CellRecord, DecodeErr> {
    match arity {
        9 => Ok(CellRecord {
            direction: CellDirection::Dl,
            cell_idx: slice[0],
            secondary: slice[1],
            state: slice[2],
            band: slice[3],
            bw_class: slice[4],
            mcs: Some(slice[5]),
            modulation: Some(slice[6]),
            pci: slice[7],
            arfcn: slice[8],
        }),
        7 => Ok(CellRecord {
            direction: CellDirection::Ul,
            cell_idx: slice[0],
            secondary: slice[1],
            state: slice[2],
            band: slice[3],
            bw_class: slice[4],
            mcs: None,
            modulation: None,
            pci: slice[5],
            arfcn: slice[6],
        }),
        _ => Err(DecodeErr::Malformed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_lte_nsa_response() {
        // From probe-edmfapp-2-1-1.out: 4 cells = LTE-DL, LTE-UL, NR-DL, NR-UL.
        let r = Edmfapp63::decode(
            b"+EDMFAPP: 6,3,1,0,2,3,4,9,10,327,1725,1,0,2,3,4,327,19725,1,0,2,28,1,11,0,903,153630,1,0,2,28,1,903,141664\r\nOK\r\n",
        ).unwrap();
        assert_eq!(r.cells.len(), 4);

        let lte_dl = &r.cells[0];
        assert_eq!(lte_dl.direction, CellDirection::Dl);
        assert_eq!(lte_dl.band, 3);
        assert_eq!(lte_dl.pci, 327);
        assert_eq!(lte_dl.arfcn, 1725);
        assert_eq!(lte_dl.mcs, Some(9));
        assert_eq!(lte_dl.modulation, Some(10));

        let lte_ul = &r.cells[1];
        assert_eq!(lte_ul.direction, CellDirection::Ul);
        assert_eq!(lte_ul.band, 3);
        assert_eq!(lte_ul.pci, 327);
        assert_eq!(lte_ul.arfcn, 19725);
        assert!(lte_ul.mcs.is_none());

        let nr_dl = &r.cells[2];
        assert_eq!(nr_dl.direction, CellDirection::Dl);
        assert_eq!(nr_dl.band, 28);
        assert_eq!(nr_dl.pci, 903);
        assert_eq!(nr_dl.arfcn, 153630);

        let nr_ul = &r.cells[3];
        assert_eq!(nr_ul.direction, CellDirection::Ul);
        assert_eq!(nr_ul.arfcn, 141664);
        assert!(r.trailing.is_empty());
    }

    #[test]
    fn live_lte_only_response() {
        // FM350 .22.35 LTE-only fresh-boot capture: 2 records + 2 trailing
        // zeros (no NR-NSA active).
        let r = Edmfapp63::decode(
            b"+EDMFAPP: 6,3,1,0,2,3,4,8,10,327,1725,1,0,2,3,4,327,19725,0,0\r\nOK\r\n",
        )
        .unwrap();
        assert_eq!(r.cells.len(), 2);
        assert_eq!(r.cells[0].direction, CellDirection::Dl);
        assert_eq!(r.cells[0].band, 3);
        assert_eq!(r.cells[0].pci, 327);
        assert_eq!(r.cells[0].arfcn, 1725);
        assert_eq!(r.cells[1].direction, CellDirection::Ul);
        assert_eq!(r.cells[1].arfcn, 19725);
        assert_eq!(r.trailing.as_slice(), &[0, 0]);
    }

    #[test]
    fn odd_trailing_field_count_is_malformed() {
        // 16 fields = one full (DL,UL) pair + 1 orphan int.  A truncated
        // half-record must surface as Malformed rather than silently land
        // in `trailing` next to an apparent sentinel.
        let r = Edmfapp63::decode(
            b"+EDMFAPP: 6,3,1,0,2,3,4,9,10,327,1725,1,0,2,3,4,327,19725,9\r\nOK\r\n",
        );
        assert!(matches!(r, Err(DecodeErr::Malformed)));
    }
}
