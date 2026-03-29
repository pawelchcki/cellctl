//! `Transport` trait — the IO seam between the engine and platform code.

use core::fmt;

#[derive(Debug)]
pub enum TransportError {
    WouldBlock,
    Closed,
    Io(i32),
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TransportError::WouldBlock => f.write_str("would block"),
            TransportError::Closed => f.write_str("transport closed"),
            TransportError::Io(errno) => write!(f, "io errno={errno}"),
        }
    }
}

pub trait Transport {
    /// Read up to `buf.len()` bytes. `Ok(0)` is reserved for "transport
    /// closed" (EOF); implementations that have no data immediately available
    /// must return `Err(WouldBlock)` instead, which the session re-checks
    /// against the per-command deadline.
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, TransportError>;
    fn write_all(&mut self, buf: &[u8]) -> Result<(), TransportError>;
}
