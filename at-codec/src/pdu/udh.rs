//! TS 23.040 §9.2.3.24 User Data Header.
//!
//! Concatenated SMS uses one of two IEs:
//! - `0x00`: 8-bit reference number, 3-octet IE data (ref, total, seq).
//! - `0x08`: 16-bit reference number, 4-octet IE data (ref hi/lo, total, seq).

use alloc::vec::Vec;

use super::PduErr;

#[derive(Copy, Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ConcatRef {
    #[serde(rename = "ref")]
    pub ref_id: u16,
    pub total: u8,
    pub seq: u8,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Udh {
    pub concat: Option<ConcatRef>,
    /// Total UDH length including the leading UDHL byte itself plus 1
    /// (so `body_bit_offset` can be derived without re-walking).
    pub octets: u8,
}

impl Udh {
    /// Number of fill bits (0..6) the GSM-7 body must skip in the first
    /// post-UDH octet so the first body septet lands on a septet boundary.
    /// Matches the `bit_offset` contract of `gsm7::pack` / `gsm7::unpack`.
    pub fn body_bit_offset(&self) -> usize {
        // `octets` already includes the UDHL byte itself, so the bit
        // count is (octets * 8). The body starts at the next septet
        // boundary; `used_septets*7 − bits` is the resulting fill bit
        // count.
        let bits = (self.octets as usize) * 8;
        let used_septets = bits.div_ceil(7);
        used_septets * 7 - bits
    }

    /// Decode a UDH from `buf[0..]` where `buf[0]` is UDHL. Returns the
    /// parsed UDH and the number of bytes consumed (`UDHL + 1`).
    pub fn decode(buf: &[u8]) -> Result<(Udh, usize), PduErr> {
        if buf.is_empty() {
            return Err(PduErr::Truncated);
        }
        let udhl = buf[0] as usize;
        let total = 1 + udhl;
        if buf.len() < total {
            return Err(PduErr::Truncated);
        }
        let mut concat = None;
        let mut i = 1;
        while i < total {
            if total - i < 2 {
                return Err(PduErr::BadUdh);
            }
            let iei = buf[i];
            let iedl = buf[i + 1] as usize;
            i += 2;
            if total - i < iedl {
                return Err(PduErr::BadUdh);
            }
            let data = &buf[i..i + iedl];
            match iei {
                0x00 if iedl == 3 => {
                    concat = Some(ConcatRef {
                        ref_id: data[0] as u16,
                        total: data[1],
                        seq: data[2],
                    });
                }
                0x08 if iedl == 4 => {
                    concat = Some(ConcatRef {
                        ref_id: ((data[0] as u16) << 8) | data[1] as u16,
                        total: data[2],
                        seq: data[3],
                    });
                }
                // Other IEs (port addressing, EMS, etc.) are skipped — we
                // don't act on them but their length is still consumed.
                _ => {}
            }
            i += iedl;
        }
        Ok((
            Udh {
                concat,
                octets: total as u8,
            },
            total,
        ))
    }

    /// Encode an 8-bit-ref concat UDH (always uses IEI 0x00 in v1).
    pub fn encode_concat_8(out: &mut Vec<u8>, c: ConcatRef) -> Result<(), PduErr> {
        if c.ref_id > 0xFF {
            return Err(PduErr::OutOfRange);
        }
        out.push(0x05); // UDHL
        out.push(0x00); // IEI: concat 8-bit
        out.push(0x03); // IEDL
        out.push(c.ref_id as u8);
        out.push(c.total);
        out.push(c.seq);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_concat_8bit() {
        // UDHL=05, IEI=00, IEDL=03, ref=AD, total=02, seq=01
        let buf = [0x05, 0x00, 0x03, 0xAD, 0x02, 0x01];
        let (u, n) = Udh::decode(&buf).unwrap();
        assert_eq!(n, 6);
        assert_eq!(
            u.concat,
            Some(ConcatRef {
                ref_id: 0xAD,
                total: 2,
                seq: 1,
            })
        );
    }

    #[test]
    fn decode_concat_16bit() {
        // UDHL=06, IEI=08, IEDL=04, ref hi/lo, total, seq
        let buf = [0x06, 0x08, 0x04, 0x12, 0x34, 0x03, 0x02];
        let (u, _) = Udh::decode(&buf).unwrap();
        assert_eq!(
            u.concat,
            Some(ConcatRef {
                ref_id: 0x1234,
                total: 3,
                seq: 2,
            })
        );
    }

    #[test]
    fn encode_concat_round_trip() {
        let mut out = Vec::new();
        Udh::encode_concat_8(
            &mut out,
            ConcatRef {
                ref_id: 0x42,
                total: 2,
                seq: 1,
            },
        )
        .unwrap();
        let (u, _) = Udh::decode(&out).unwrap();
        assert_eq!(u.concat.unwrap().ref_id, 0x42);
    }
}
