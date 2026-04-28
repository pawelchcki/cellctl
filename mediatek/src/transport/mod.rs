//! Transport abstraction for the BROM protocol.
//!
//! The `Transport` trait is a sans-io contract: bytes in, bytes out, no
//! knowledge of USB or any framing. The Linux usbfs implementation lives
//! in `usbfs.rs`, gated behind `linux-usbfs`.

use core::fmt;

pub mod descriptors;
pub mod enumerate;

#[cfg(feature = "linux-usbfs")]
pub mod usbfs;

pub trait Transport {
    type Error: fmt::Debug;
    fn read_exact(&mut self, buf: &mut [u8]) -> Result<(), Self::Error>;
    fn write_all(&mut self, buf: &[u8]) -> Result<(), Self::Error>;
}

/// CDC-ACM open-dance constants, kept transport-agnostic so the M2
/// usbmon-replay harness can assert these without depending on
/// `linux-usbfs`. `CDC_LINE_CODING_*` is the 7-byte payload of a
/// `SET_LINE_CODING` (CDC class request 0x20): little-endian dwDTERate,
/// bCharFormat (1 stop bit), bParityType (none), bDataBits (8).
pub const CDC_LINE_CODING_9600: [u8; 7] = [0x80, 0x25, 0x00, 0x00, 0x00, 0x00, 0x08];
pub const CDC_LINE_CODING_921600: [u8; 7] = [0x00, 0x10, 0x0e, 0x00, 0x00, 0x00, 0x08];
/// `wValue` of `SET_CONTROL_LINE_STATE` (CDC class req 0x22): bit0=DTR=0,
/// bit1=RTS=1.
pub const CDC_CONTROL_LINE_STATE_VALUE: u16 = 0x0002;
