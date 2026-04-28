//! BROM protocol layer.
//!
//! `mediatek-brom` (the upstream sans-io crate, no_std fork) drives the
//! handshake and `hwcode` opcode through its `Operation` state machine. The
//! remaining read-only opcodes we need (`hw_sw_ver`, `bl_ver`, `version`,
//! `me_id`, `soc_id`, `target_config`, `read16`, `read32`) are not exposed
//! by the upstream crate; `ext.rs` implements them directly on top of a
//! `Transport`, using the same echo-then-status framing.

use crate::transport::Transport;
use alloc::vec::Vec;
use arrayvec::ArrayVec;
use mediatek_brom::{Brom as UpstreamBrom, BromError, HwCode, Io, Operation, Step};

pub mod ext;
pub mod framing;

pub use mediatek_brom::HwCode as UpstreamHwCode;

#[derive(Debug)]
pub enum Error<T> {
    Brom(BromError),
    Transport(T),
    /// Status word returned by an opcode was non-zero.
    Status(u16),
    /// Echo byte didn't match what we sent.
    BadEcho {
        sent: u8,
        got: u8,
    },
    /// BROM-advertised payload length exceeds what the opcode permits.
    /// Continuing would either truncate silently or read an unbounded
    /// number of bytes from the wire.
    BadLen {
        got: u32,
        max: u32,
    },
}

impl<T> From<BromError> for Error<T> {
    fn from(e: BromError) -> Self {
        Self::Brom(e)
    }
}

pub fn drive<O, T>(mut op: O, t: &mut T) -> Result<O::Value, Error<T::Error>>
where
    O: Operation,
    T: Transport,
{
    loop {
        match op.step() {
            Step::Io(Io::ReadData(buf)) => {
                t.read_exact(buf).map_err(Error::Transport)?;
            }
            Step::Io(Io::WriteData(buf)) => {
                t.write_all(buf).map_err(Error::Transport)?;
            }
            Step::Done(r) => return r.map_err(Error::Brom),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct HwSwVer {
    pub hw_sub: u16,
    pub hw_ver: u16,
    pub sw_ver: u16,
}

bitflags::bitflags! {
    /// Bit assignments mirror mtkclient's `Preloader.get_target_config`:
    /// bit 0 = DAA, bit 1 = SLA, bit 2 = SBC. Bits beyond bit 2 are
    /// reserved by the BROM and preserved via `from_bits_retain`.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct TargetConfig: u32 {
        const DAA = 0x1;
        const SLA = 0x2;
        const SBC = 0x4;
    }
}

impl TargetConfig {
    pub fn sbc_enabled(&self) -> bool {
        self.contains(Self::SBC)
    }
    pub fn sla_enabled(&self) -> bool {
        self.contains(Self::SLA)
    }
    pub fn daa_enabled(&self) -> bool {
        self.contains(Self::DAA)
    }
}

/// Aggregate identification, populated by [`identify`].
///
/// `bl_ver` and `version` are `None` when the device returns the cmd
/// byte itself — mtkclient's documented "not supported" sentinel.
#[derive(Debug, Clone)]
pub struct Identity {
    pub hw_code: HwCode,
    pub hw_sw_ver: HwSwVer,
    pub bl_ver: Option<u8>,
    pub version: Option<u8>,
    pub me_id: ArrayVec<u8, 16>,
    pub soc_id: ArrayVec<u8, 32>,
}

/// Run the handshake then collect every read-only ID opcode.
///
/// Older BROMs reject `me_id`/`soc_id` with a non-zero status word;
/// only that specific signal is converted to an empty result. Transport
/// failures, echo-mismatch, and protocol-state errors propagate — any
/// of those would mean the wire is desynced and continuing would feed
/// garbage to the next opcode.
pub fn identify<T: Transport>(t: &mut T) -> Result<Identity, Error<T::Error>> {
    let brom = drive(UpstreamBrom::handshake(), t)?;
    let hw_code = drive(brom.hwcode(), t)?;
    let hw_sw_ver = ext::hw_sw_ver(t)?;
    let version = ext::version(t)?;
    let bl_ver = ext::bl_ver(t)?;
    let me_id = match ext::me_id(t) {
        Ok(v) => v,
        Err(Error::Status(_)) => ArrayVec::new(),
        Err(e) => return Err(e),
    };
    let soc_id = match ext::soc_id(t) {
        Ok(v) => v,
        Err(Error::Status(_)) => ArrayVec::new(),
        Err(e) => return Err(e),
    };
    Ok(Identity {
        hw_code,
        hw_sw_ver,
        bl_ver,
        version,
        me_id,
        soc_id,
    })
}

/// Read a contiguous block of 32-bit words from BROM-visible memory.
pub fn read32<T: Transport>(t: &mut T, addr: u32, count: u32) -> Result<Vec<u32>, Error<T::Error>> {
    ext::read32(t, addr, count)
}

/// Drive the handshake, then `read32`. Convenience for one-shot CLI calls
/// where there's no shared transport across opcodes.
pub fn handshake_then_read32<T: Transport>(
    t: &mut T,
    addr: u32,
    count: u32,
) -> Result<Vec<u32>, Error<T::Error>> {
    drive(UpstreamBrom::handshake(), t)?;
    ext::read32(t, addr, count)
}

pub fn handshake_then_read16<T: Transport>(
    t: &mut T,
    addr: u32,
    count: u32,
) -> Result<Vec<u16>, Error<T::Error>> {
    drive(UpstreamBrom::handshake(), t)?;
    ext::read16(t, addr, count)
}

pub fn handshake_then_target_config<T: Transport>(
    t: &mut T,
) -> Result<TargetConfig, Error<T::Error>> {
    drive(UpstreamBrom::handshake(), t)?;
    ext::target_config(t)
}

/// Identity + target config in a single BROM listen window. The FM350
/// preloader closes the window shortly after the first handshake, so any
/// caller that wants both opcodes must bundle them through one transport.
#[derive(Debug, Clone)]
pub struct Info {
    pub identity: Identity,
    pub target: TargetConfig,
}

/// Run the handshake (inside `identify`) then `target_config` against the
/// same transport.
pub fn info<T: Transport>(t: &mut T) -> Result<Info, Error<T::Error>> {
    let identity = identify(t)?;
    let target = ext::target_config(t)?;
    Ok(Info { identity, target })
}

/// Default first-stage BROM region per mtkclient's `brom_config.py`
/// fallback for unknown `hw_code`s. `dumpbrom` reads `[0, len)` as u32
/// words.
pub const DEFAULT_BROM_REGION_LEN: u32 = 0x20000;

/// `0` is always inside the BROM region per `DEFAULT_BROM_REGION_LEN`,
/// so [`selftest`] can use it as a fixed address without pre-querying.
pub const SELFTEST_ADDR: u32 = 0x0;
pub const SELFTEST_COUNT_U32: u32 = 8;

/// Result of a [`selftest`] run.
///
/// `cross_check_ok()` is the headline: if `read32(addr, N)` and
/// `read16(addr, 2N)` decode to identical underlying bytes, both opcodes
/// agree with each other and with the live device.
#[derive(Debug, Clone)]
pub struct SelftestReport {
    pub info: Info,
    pub addr: u32,
    pub words32: Vec<u32>,
    pub words16: Vec<u16>,
}

impl SelftestReport {
    /// Big-endian byte encoding of `read32` words — the stream they
    /// arrived as on the wire. Callers comparing payloads must use this,
    /// not raw `&words32[..]`, since native-endian re-interpretation
    /// silently flips bytes on little-endian hosts.
    pub fn bytes_from_read32(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.words32.len() * 4);
        for w in &self.words32 {
            out.extend_from_slice(&w.to_be_bytes());
        }
        out
    }
    pub fn bytes_from_read16(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.words16.len() * 2);
        for w in &self.words16 {
            out.extend_from_slice(&w.to_be_bytes());
        }
        out
    }
    pub fn cross_check_ok(&self) -> bool {
        self.bytes_from_read32() == self.bytes_from_read16()
    }
}

/// Exercise every read-only opcode the crate supports inside one BROM
/// listen window and cross-check `read32` against `read16` at the same
/// address — both must produce identical underlying bytes.
pub fn selftest<T: Transport>(t: &mut T) -> Result<SelftestReport, Error<T::Error>> {
    let info = info(t)?;
    let words32 = ext::read32(t, SELFTEST_ADDR, SELFTEST_COUNT_U32)?;
    let words16 = ext::read16(t, SELFTEST_ADDR, SELFTEST_COUNT_U32 * 2)?;
    Ok(SelftestReport {
        info,
        addr: SELFTEST_ADDR,
        words32,
        words16,
    })
}
