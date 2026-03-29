//! `Transport` decorator that tees both directions into a `DumpSink`.
//!
//! Wrap any inner `Transport` to capture a session's traffic without
//! touching the engine. The decorator preserves `WouldBlock` semantics —
//! a no-data read is not recorded.

use crate::dump::{Direction, DumpSink};
use crate::transport::{Transport, TransportError};

pub struct RecordingTransport<T: Transport, S: DumpSink> {
    inner: T,
    sink: S,
}

impl<T: Transport, S: DumpSink> RecordingTransport<T, S> {
    pub fn new(inner: T, sink: S) -> Self {
        Self { inner, sink }
    }

    pub fn into_inner(self) -> (T, S) {
        (self.inner, self.sink)
    }

    pub fn sink(&self) -> &S {
        &self.sink
    }
}

impl<T: Transport, S: DumpSink> Transport for RecordingTransport<T, S> {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, TransportError> {
        match self.inner.read(buf) {
            Ok(n) if n > 0 => {
                self.sink.record(Direction::Rx, &buf[..n]);
                Ok(n)
            }
            other => other,
        }
    }

    fn write_all(&mut self, buf: &[u8]) -> Result<(), TransportError> {
        // Record before write so a transport that fails partway still has
        // the intended bytes captured. Hosts post-process by aligning on
        // the next OK/+CME ERROR if needed.
        self.sink.record(Direction::Tx, buf);
        self.inner.write_all(buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dump::{ErrCtx, OwnedFrame};
    use alloc::vec;
    use alloc::vec::Vec;
    use core::cell::RefCell;

    /// Minimal in-memory transport that hands out canned bytes on read.
    struct MockTransport {
        rx: Vec<u8>,
        tx: Vec<u8>,
    }

    impl Transport for MockTransport {
        fn read(&mut self, buf: &mut [u8]) -> Result<usize, TransportError> {
            if self.rx.is_empty() {
                return Err(TransportError::Closed);
            }
            let n = core::cmp::min(buf.len(), self.rx.len());
            buf[..n].copy_from_slice(&self.rx[..n]);
            self.rx.drain(..n);
            Ok(n)
        }
        fn write_all(&mut self, buf: &[u8]) -> Result<(), TransportError> {
            self.tx.extend_from_slice(buf);
            Ok(())
        }
    }

    /// Owning sink that captures every recorded frame for assertion.
    struct CapturingSink {
        frames: RefCell<Vec<OwnedFrame>>,
    }

    impl CapturingSink {
        fn new() -> Self {
            Self {
                frames: RefCell::new(Vec::new()),
            }
        }
    }

    impl DumpSink for CapturingSink {
        fn record(&self, dir: Direction, bytes: &[u8]) {
            self.frames.borrow_mut().push(OwnedFrame {
                dir,
                bytes: bytes.to_vec(),
            });
        }
        fn snapshot_on_error(&self, _ctx: ErrCtx<'_>) {}
    }

    #[test]
    fn tees_both_directions() {
        let inner = MockTransport {
            rx: b"\r\n+CSQ: 1,2\r\nOK\r\n".to_vec(),
            tx: Vec::new(),
        };
        let sink = CapturingSink::new();
        let mut rec = RecordingTransport::new(inner, sink);

        rec.write_all(b"AT+CSQ\r").expect("write");
        let mut buf = [0u8; 64];
        let n = rec.read(&mut buf).expect("read");
        assert!(n > 0);

        let frames = rec.sink().frames.borrow().clone();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].dir, Direction::Tx);
        assert_eq!(frames[0].bytes, b"AT+CSQ\r");
        assert_eq!(frames[1].dir, Direction::Rx);
        assert_eq!(frames[1].bytes, b"\r\n+CSQ: 1,2\r\nOK\r\n");
    }

    #[test]
    fn would_block_is_not_recorded() {
        struct WouldBlockTransport;
        impl Transport for WouldBlockTransport {
            fn read(&mut self, _buf: &mut [u8]) -> Result<usize, TransportError> {
                Err(TransportError::WouldBlock)
            }
            fn write_all(&mut self, _buf: &[u8]) -> Result<(), TransportError> {
                Ok(())
            }
        }
        let sink = CapturingSink::new();
        let mut rec = RecordingTransport::new(WouldBlockTransport, sink);
        let mut buf = [0u8; 16];
        assert!(matches!(
            rec.read(&mut buf),
            Err(TransportError::WouldBlock)
        ));
        assert!(rec.sink().frames.borrow().is_empty());
    }

    #[test]
    fn frames_record_in_order() {
        // A multi-chunk read + interleaved write produces frames in
        // call order.
        let inner = MockTransport {
            rx: b"first".to_vec(),
            tx: Vec::new(),
        };
        let sink = CapturingSink::new();
        let mut rec = RecordingTransport::new(inner, sink);

        let mut buf = [0u8; 8];
        let _ = rec.read(&mut buf).expect("read 1");
        rec.write_all(b"AT").expect("write");

        let frames = rec.sink().frames.borrow().clone();
        let dirs: Vec<Direction> = frames.iter().map(|f| f.dir).collect();
        assert_eq!(dirs, vec![Direction::Rx, Direction::Tx]);
    }
}
