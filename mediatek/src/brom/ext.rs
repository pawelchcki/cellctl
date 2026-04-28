//! Read-only opcodes the upstream `mediatek-brom` crate doesn't expose.
//!
//! Each function assumes the handshake has already been driven. Wire format
//! per opcode is taken from bkerler/mtkclient's `Port.py` / `mtk_main.py`.

use super::framing::{recv_be_u16, recv_be_u32, recv_status, send_echoed, send_echoed_byte};
use super::{Error, HwSwVer, TargetConfig};
use crate::transport::Transport;
use alloc::vec::Vec;
use arrayvec::ArrayVec;

const CMD_GET_HW_SW_VER: u8 = 0xFC;
const CMD_GET_BL_VER: u8 = 0xFE;
const CMD_GET_VERSION: u8 = 0xFF;
const CMD_GET_ME_ID: u8 = 0xE1;
const CMD_GET_SOC_ID: u8 = 0xE7;
const CMD_GET_TARGET_CONFIG: u8 = 0xD8;
const CMD_READ16: u8 = 0xD0;
const CMD_READ32: u8 = 0xD4;

/// `0xFC` — hardware sub code, hardware version, software version (each
/// be u16), followed by a be-u16 status (`0x0000` = OK). The trailing
/// status MUST be drained even when zero — leaving it queued desyncs
/// the next opcode (its echo verify will read the stale status word).
pub fn hw_sw_ver<T: Transport>(t: &mut T) -> Result<HwSwVer, Error<T::Error>> {
    send_echoed_byte(t, CMD_GET_HW_SW_VER)?;
    let hw_sub = recv_be_u16(t)?;
    let hw_ver = recv_be_u16(t)?;
    let sw_ver = recv_be_u16(t)?;
    recv_status(t)?;
    Ok(HwSwVer {
        hw_sub,
        hw_ver,
        sw_ver,
    })
}

/// `0xFE` — bootloader version. Per mtkclient's `get_brom_version`:
/// send the cmd, read **one** byte. There is **no** separate echo phase
/// for this opcode. If the byte equals the cmd byte itself the device
/// is signalling "not supported", surfaced as `Ok(None)`.
pub fn bl_ver<T: Transport>(t: &mut T) -> Result<Option<u8>, Error<T::Error>> {
    t.write_all(&[CMD_GET_BL_VER]).map_err(Error::Transport)?;
    let mut b = [0u8; 1];
    t.read_exact(&mut b).map_err(Error::Transport)?;
    Ok(if b[0] == CMD_GET_BL_VER {
        None
    } else {
        Some(b[0])
    })
}

/// `0xFF` — protocol version. Same shape as `bl_ver`: no echo, single
/// byte returned. `0xFF` back means "not supported" (`Ok(None)`).
pub fn version<T: Transport>(t: &mut T) -> Result<Option<u8>, Error<T::Error>> {
    t.write_all(&[CMD_GET_VERSION]).map_err(Error::Transport)?;
    let mut b = [0u8; 1];
    t.read_exact(&mut b).map_err(Error::Transport)?;
    Ok(if b[0] == CMD_GET_VERSION {
        None
    } else {
        Some(b[0])
    })
}

fn read_id_blob<T: Transport, const N: usize>(
    t: &mut T,
    cmd: u8,
) -> Result<ArrayVec<u8, N>, Error<T::Error>> {
    send_echoed_byte(t, cmd)?;
    let len_raw = recv_be_u32(t)?;
    // The BROM advertises its own payload length; trusting an arbitrary
    // value would either silently truncate (caller gets a "valid"
    // identity that doesn't match the device) or read up to 4 GiB from
    // the wire. The opcode's documented max is `N`; reject anything
    // larger as a protocol error.
    if len_raw as usize > N {
        return Err(Error::BadLen {
            got: len_raw,
            max: N as u32,
        });
    }
    let len = len_raw as usize;
    let mut out = ArrayVec::<u8, N>::new();
    if len > 0 {
        let mut buf = [0u8; N];
        t.read_exact(&mut buf[..len]).map_err(Error::Transport)?;
        out.try_extend_from_slice(&buf[..len])
            .expect("len <= N checked above");
    }
    recv_status(t)?;
    Ok(out)
}

pub fn me_id<T: Transport>(t: &mut T) -> Result<ArrayVec<u8, 16>, Error<T::Error>> {
    read_id_blob::<T, 16>(t, CMD_GET_ME_ID)
}

/// SoC ID (`0xE7`) is longer than ME ID and is only present on newer parts.
pub fn soc_id<T: Transport>(t: &mut T) -> Result<ArrayVec<u8, 32>, Error<T::Error>> {
    read_id_blob::<T, 32>(t, CMD_GET_SOC_ID)
}

/// `0xD8` — target config: 4-byte flags + 2-byte status. Per
/// mtkclient's `Preloader.get_target_config`.
pub fn target_config<T: Transport>(t: &mut T) -> Result<TargetConfig, Error<T::Error>> {
    send_echoed_byte(t, CMD_GET_TARGET_CONFIG)?;
    let flags = recv_be_u32(t)?;
    recv_status(t)?;
    // `from_bits_retain` keeps unknown bits the BROM may set in the
    // future; we still surface DAA/SLA/SBC via the typed API but don't
    // discard the rest.
    Ok(TargetConfig::from_bits_retain(flags))
}

pub fn read16<T: Transport>(t: &mut T, addr: u32, count: u32) -> Result<Vec<u16>, Error<T::Error>> {
    send_echoed_byte(t, CMD_READ16)?;
    send_echoed(t, &addr.to_be_bytes())?;
    send_echoed(t, &count.to_be_bytes())?;
    recv_status(t)?;
    let mut out = Vec::with_capacity(count as usize);
    for _ in 0..count {
        out.push(recv_be_u16(t)?);
    }
    recv_status(t)?;
    Ok(out)
}

pub fn read32<T: Transport>(t: &mut T, addr: u32, count: u32) -> Result<Vec<u32>, Error<T::Error>> {
    send_echoed_byte(t, CMD_READ32)?;
    send_echoed(t, &addr.to_be_bytes())?;
    send_echoed(t, &count.to_be_bytes())?;
    recv_status(t)?;
    let mut out = Vec::with_capacity(count as usize);
    for _ in 0..count {
        out.push(recv_be_u32(t)?);
    }
    recv_status(t)?;
    Ok(out)
}
