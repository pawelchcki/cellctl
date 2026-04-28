//! Echo-verify primitives shared by the extension opcodes in `ext.rs`.
//!
//! mtkclient's bulk wire format: every byte we send is mirrored back by the
//! BROM bitwise-as-sent (NOT inverted, unlike the handshake), payload
//! bytes follow, then a trailing big-endian u16 status word — `0x0000`
//! means OK.

use super::Error;
use crate::transport::Transport;

pub fn send_echoed_byte<T: Transport>(t: &mut T, b: u8) -> Result<(), Error<T::Error>> {
    t.write_all(&[b]).map_err(Error::Transport)?;
    let mut echo = [0u8; 1];
    t.read_exact(&mut echo).map_err(Error::Transport)?;
    if echo[0] != b {
        return Err(Error::BadEcho {
            sent: b,
            got: echo[0],
        });
    }
    Ok(())
}

pub fn send_echoed<T: Transport>(t: &mut T, bytes: &[u8]) -> Result<(), Error<T::Error>> {
    for &b in bytes {
        send_echoed_byte(t, b)?;
    }
    Ok(())
}

pub fn recv_be_u16<T: Transport>(t: &mut T) -> Result<u16, Error<T::Error>> {
    let mut b = [0u8; 2];
    t.read_exact(&mut b).map_err(Error::Transport)?;
    Ok(u16::from_be_bytes(b))
}

pub fn recv_be_u32<T: Transport>(t: &mut T) -> Result<u32, Error<T::Error>> {
    let mut b = [0u8; 4];
    t.read_exact(&mut b).map_err(Error::Transport)?;
    Ok(u32::from_be_bytes(b))
}

pub fn recv_status<T: Transport>(t: &mut T) -> Result<(), Error<T::Error>> {
    let s = recv_be_u16(t)?;
    if s == 0 {
        Ok(())
    } else {
        Err(Error::Status(s))
    }
}
