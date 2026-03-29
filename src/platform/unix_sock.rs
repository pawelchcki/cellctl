//! Daemon-side unix-socket transport for the UBUS control surface.

use alloc::format;
use alloc::vec::Vec;

use core::time::Duration;

use rustix::fd::{AsFd, OwnedFd};
use rustix::io::Errno;
use rustix::net::{RecvFlags, SendFlags, SocketAddrUnix};
// `WAIT_RECV_PARK` below is consumed by `rustix::event::poll`, which
// takes `Option<&Timespec>`, so it stays as a `Timespec`. The 1 ms
// EAGAIN retry nap goes through `nolibc_rt::time::sleep(Duration)`.
use rustix::thread::Timespec;

use ubus::error::UbusError;
use ubus::transport::Transport;
use ubus::wire::{Codec, Frame, MAX_MSG_LEN};

pub struct UnixUbusTransport {
    fd: OwnedFd,
    rx_buf: Vec<u8>,
}

const SEND_BUDGET_NS: u64 = 5 * 1_000_000_000;

// Park for ~50 ms between non-blocking recv polls. Long enough that the
// session loop yields the core, short enough that response latency is
// dominated by the broker, not by us.
const WAIT_RECV_PARK: Timespec = Timespec {
    tv_sec: 0,
    tv_nsec: 50_000_000,
};

impl UnixUbusTransport {
    pub fn connect(path: &str) -> Result<Self, UbusError> {
        let fd = nolibc_rt::net::unix_stream_socket().map_err(|e| io_err("socket", e))?;
        let addr = SocketAddrUnix::new(path).map_err(|e| io_err("addr", e))?;
        rustix::net::connect(&fd, &addr).map_err(|e| io_err("connect", e))?;
        Ok(Self {
            fd,
            rx_buf: Vec::with_capacity(1024),
        })
    }

    fn fill_rx(&mut self) -> Result<(), UbusError> {
        // Stream cap, not per-frame: two valid back-to-back frames near
        // `MAX_MSG_LEN` can legitimately leave more than `MAX_MSG_LEN`
        // buffered between decode passes. `Codec::read_frame` enforces
        // the per-frame ceiling; this cap exists only to bound a hostile
        // peer that dribbles bytes faster than the caller can drain.
        const RX_BUF_CAP: usize = MAX_MSG_LEN * 2;
        let mut tmp = [0u8; 2048];
        loop {
            match rustix::net::recv(&self.fd, &mut tmp, RecvFlags::empty()) {
                Ok((0, _)) => return Err(UbusError::Closed),
                Ok((n, _)) => {
                    if TRACE.load(core::sync::atomic::Ordering::Relaxed) {
                        hex_dump("ubus rx", &tmp[..n]);
                    }
                    // Pre-check before extend: a hostile peer that
                    // streams faster than we drain shouldn't be able to
                    // force a `Vec` reallocation past the cap before we
                    // notice and bail.
                    if self.rx_buf.len().saturating_add(n) > RX_BUF_CAP {
                        return Err(UbusError::Malformed("rx buffer exceeded cap"));
                    }
                    self.rx_buf.extend_from_slice(&tmp[..n]);
                }
                Err(e) if e == Errno::AGAIN || e == Errno::WOULDBLOCK => return Ok(()),
                Err(Errno::INTR) => continue,
                Err(e) => return Err(io_err("recv", e)),
            }
        }
    }
}

impl Transport for UnixUbusTransport {
    fn send(&mut self, frame: &Frame) -> Result<(), UbusError> {
        self.send_with_budget(frame, SEND_BUDGET_NS)
    }

    fn recv(&mut self) -> Result<Option<Frame>, UbusError> {
        // Drain the kernel before decoding. `Closed` is the only fill
        // error allowed to coexist with a decoded frame: when the peer
        // closes *after* writing a complete frame, we surface that
        // frame before `Closed` so buffered bytes aren't lost. Other
        // errors (cap exceeded, EIO, ...) must surface immediately so
        // a hostile peer can't keep getting stale frames serviced
        // while the rx buffer stays poisoned.
        let fill_closed = match self.fill_rx() {
            Ok(()) => false,
            Err(UbusError::Closed) => true,
            Err(e) => {
                self.rx_buf.clear();
                return Err(e);
            }
        };
        match Codec::read_frame(&self.rx_buf) {
            Ok((frame, n)) => {
                self.rx_buf.drain(..n);
                Ok(Some(frame))
            }
            Err(UbusError::Short { .. }) => {
                if fill_closed {
                    Err(UbusError::Closed)
                } else {
                    Ok(None)
                }
            }
            Err(e) => {
                // Don't strand bad bytes in the buffer — the next
                // `recv()` would loop on the same poison-pill error
                // forever with no way for the caller to recover.
                self.rx_buf.clear();
                Err(e)
            }
        }
    }

    fn wait_recv(&mut self) {
        use rustix::event::{poll, PollFd, PollFlags};
        let fd = self.fd.as_fd();
        // POLLHUP/POLLERR/POLLNVAL are reported regardless of `events`,
        // so on a dead fd `poll` returns immediately and the next
        // `recv()` surfaces `Closed` without an extra park cycle.
        let mut fds = [PollFd::new(&fd, PollFlags::IN)];
        let _ = poll(&mut fds, Some(&WAIT_RECV_PARK));
    }
}

impl UnixUbusTransport {
    fn send_with_budget(&mut self, frame: &Frame, budget_ns: u64) -> Result<(), UbusError> {
        let bytes = Codec::write_frame(frame);
        if TRACE.load(core::sync::atomic::Ordering::Relaxed) {
            hex_dump("ubus tx", &bytes);
        }
        let start = crate::platform::clock_now_ns();
        let mut sent = 0;
        while sent < bytes.len() {
            match rustix::net::send(&self.fd, &bytes[sent..], SendFlags::empty()) {
                Ok(0) => return Err(UbusError::Closed),
                Ok(n) => sent += n,
                Err(Errno::INTR) => continue,
                Err(e) if e == Errno::AGAIN || e == Errno::WOULDBLOCK => {
                    if crate::platform::clock_now_ns().saturating_sub(start) > budget_ns {
                        return Err(io_err("send", Errno::TIMEDOUT));
                    }
                    let _ = nolibc_rt::time::sleep(Duration::from_millis(1));
                    continue;
                }
                Err(e) => return Err(io_err("send", e)),
            }
        }
        Ok(())
    }
}

fn io_err(op: &'static str, e: Errno) -> UbusError {
    UbusError::Io(format!("{op}: errno {}", e.raw_os_error()))
}

static TRACE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

pub fn set_trace(on: bool) {
    TRACE.store(on, core::sync::atomic::Ordering::Relaxed);
}

fn hex_dump(label: &str, buf: &[u8]) {
    use core::fmt::Write;
    let mut hex = alloc::string::String::with_capacity(buf.len() * 3 + 16);
    for (i, b) in buf.iter().enumerate() {
        if i > 0 && i % 16 == 0 {
            hex.push('\n');
            hex.push_str("                  ");
        }
        let _ = write!(hex, "{b:02x} ");
    }
    nolibc_rt::eprintln!("{label} [{}]: {hex}", buf.len());
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use std::io::{Read, Write};

    use ubus::envelope::{EnvBuilder, UbusAttr};
    use ubus::wire::{Codec, Frame, Header, MsgType, PROTO_VERSION};

    use ubus_testkit::{broker_matrix, paired_peer_test};

    fn sample_frame(seq: u16, peer: u32) -> Frame {
        let mut env = EnvBuilder::new();
        env.push_str(UbusAttr::Method, "ping");
        env.push_u32(UbusAttr::ObjId, peer);
        Frame {
            hdr: Header {
                version: PROTO_VERSION,
                ty: MsgType::Invoke,
                seq,
                peer,
            },
            payload: env.finish(),
        }
    }

    fn read_at_least(
        peer: &mut std::os::unix::net::UnixStream,
        want: usize,
    ) -> alloc::vec::Vec<u8> {
        let mut buf = alloc::vec::Vec::with_capacity(want.max(64));
        let mut tmp = [0u8; 1024];
        for _ in 0..256 {
            match peer.read(&mut tmp) {
                Ok(0) => break,
                Ok(n) => {
                    buf.extend_from_slice(&tmp[..n]);
                    if buf.len() >= want {
                        return buf;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(core::time::Duration::from_millis(1));
                    continue;
                }
                Err(e) => panic!("peer read: {e:?}"),
            }
        }
        buf
    }

    paired_peer_test!(
        fn send_writes_codec_bytes_to_peer(peer, transport: super::UnixUbusTransport) {
            let frame = sample_frame(0xAABB, 1);
            let expected = Codec::write_frame(&frame);
            transport.send(&frame).unwrap();
            let got = read_at_least(&mut peer, expected.len());
            assert_eq!(got, expected);
        }
    );

    paired_peer_test!(
        fn recv_decodes_frame_written_by_peer(peer, transport: super::UnixUbusTransport) {
            let frame = sample_frame(7, 42);
            let bytes = Codec::write_frame(&frame);
            peer.write_all(&bytes).unwrap();
            let got = loop_recv(&mut transport, 64).expect("frame");
            assert_eq!(got, frame);
        }
    );

    broker_matrix!(
        fn recv_returns_none_when_no_bytes_buffered(_peer, transport: super::UnixUbusTransport) {
            // brokers greet with unsolicited HELLO; drain before asserting quiescence.
            let drained = loop_recv(&mut transport, 64);
            let got = transport.recv().unwrap();
            assert!(
                got.is_none(),
                "expected None after drain (got {got:?}, drained={drained:?})",
            );
        }
    );

    paired_peer_test!(
        fn recv_buffers_partial_frame_then_completes(peer, transport: super::UnixUbusTransport) {
            let frame = sample_frame(3, 9);
            let bytes = Codec::write_frame(&frame);
            // 8B-only would be a legal empty-payload frame; bite into the
            // outer attr's id_len peek to force `Short`.
            let split = ubus::wire::HEADER_SIZE + 2;
            peer.write_all(&bytes[..split]).unwrap();
            for _ in 0..16 {
                match transport.recv() {
                    Ok(None) => {}
                    other => panic!("expected None on partial frame, got {other:?}"),
                }
            }
            peer.write_all(&bytes[split..]).unwrap();
            let got = loop_recv(&mut transport, 64).expect("frame after completion");
            assert_eq!(got, frame);
        }
    );

    paired_peer_test!(
        fn recv_after_peer_close_returns_closed(peer, transport: super::UnixUbusTransport) {
            drop(peer);
            let mut last = None;
            for _ in 0..256 {
                match transport.recv() {
                    Ok(None) => continue,
                    other => {
                        last = Some(other);
                        break;
                    }
                }
            }
            match last {
                Some(Err(UbusError::Closed)) => {}
                other => panic!("expected Closed, got {other:?}"),
            }
        }
    );

    paired_peer_test!(
        fn recv_drains_queued_frame_before_surfacing_close(peer, transport: super::UnixUbusTransport) {
            let frame = sample_frame(11, 22);
            peer.write_all(&Codec::write_frame(&frame)).unwrap();
            drop(peer);

            let got = loop_recv(&mut transport, 64).expect("queued frame must surface before Closed");
            assert_eq!(got, frame);
            // Close shows up only once the buffer is empty.
            let mut saw_closed = false;
            for _ in 0..256 {
                match transport.recv() {
                    Ok(None) => continue,
                    Err(UbusError::Closed) => { saw_closed = true; break; }
                    other => panic!("expected Ok(None) or Closed, got {other:?}"),
                }
            }
            assert!(saw_closed, "transport never surfaced Closed after draining buffer");
        }
    );

    paired_peer_test!(
        fn recv_drops_buffer_on_decode_error(peer, transport: super::UnixUbusTransport) {
            // Bad version byte → Codec::read_frame yields Malformed.
            // After the error, the buffer must be drained so a follow-up
            // recv() can resume rather than loop on the same poison.
            let mut bad = [0u8; ubus::wire::HEADER_SIZE + 4];
            bad[0] = 0xFF;
            bad[1] = ubus::wire::MsgType::Hello as u8;
            peer.write_all(&bad).unwrap();
            let mut surfaced = None;
            for _ in 0..256 {
                match transport.recv() {
                    Ok(None) => continue,
                    other => { surfaced = Some(other); break; }
                }
            }
            match surfaced {
                Some(Err(UbusError::Malformed(_))) => {}
                other => panic!("expected Malformed, got {other:?}"),
            }
            // Now write a clean frame and ensure recv recovers.
            let good = sample_frame(7, 1);
            peer.write_all(&Codec::write_frame(&good)).unwrap();
            let recovered = loop_recv(&mut transport, 64).expect("recv must recover after poison");
            assert_eq!(recovered, good);
        }
    );

    paired_peer_test!(
        fn recv_after_closed_keeps_returning_closed(peer, transport: super::UnixUbusTransport) {
            drop(peer);
            let mut saw_closed = false;
            for _ in 0..256 {
                match transport.recv() {
                    Ok(None) => continue,
                    Err(UbusError::Closed) => {
                        saw_closed = true;
                        break;
                    }
                    other => panic!("expected Closed, got {other:?}"),
                }
            }
            assert!(saw_closed, "transport never surfaced Closed");
            for _ in 0..8 {
                match transport.recv() {
                    Err(UbusError::Closed) | Ok(None) => {}
                    other => panic!("post-close recv leaked: {other:?}"),
                }
            }
        }
    );

    paired_peer_test!(
        fn two_concatenated_frames_decode_in_order(peer, transport: super::UnixUbusTransport) {
            let a = sample_frame(1, 10);
            let b = sample_frame(2, 20);
            let mut both = Codec::write_frame(&a);
            both.extend_from_slice(&Codec::write_frame(&b));
            peer.write_all(&both).unwrap();

            let got_a = loop_recv(&mut transport, 64).expect("first frame");
            assert_eq!(got_a, a);
            let got_b = loop_recv(&mut transport, 64).expect("second frame");
            assert_eq!(got_b, b);
            assert!(matches!(transport.recv(), Ok(None)));
        }
    );

    paired_peer_test!(
        fn wait_recv_returns_promptly_when_peer_closed(peer, transport: super::UnixUbusTransport) {
            // POLLHUP is reported regardless of `events`, so wait_recv on
            // a dead fd must not park out the full timeout.
            drop(peer);
            let start = std::time::Instant::now();
            transport.wait_recv();
            let elapsed = start.elapsed();
            assert!(
                elapsed < core::time::Duration::from_millis(150),
                "wait_recv parked {elapsed:?} on a closed fd; should fast-path on POLLHUP"
            );
        }
    );

    paired_peer_test!(
        fn wait_recv_wakes_when_peer_writes(peer, transport: super::UnixUbusTransport) {
            let frame = sample_frame(33, 44);
            let bytes = Codec::write_frame(&frame);
            std::thread::scope(|s| {
                s.spawn(|| {
                    std::thread::sleep(core::time::Duration::from_millis(5));
                    peer.write_all(&bytes).unwrap();
                });
                let start = std::time::Instant::now();
                transport.wait_recv();
                let elapsed = start.elapsed();
                assert!(
                    elapsed < core::time::Duration::from_millis(150),
                    "wait_recv slept {elapsed:?} despite POLLIN arriving inside park window"
                );
            });
            let got = loop_recv(&mut transport, 64).expect("frame after wake");
            assert_eq!(got, frame);
        }
    );

    paired_peer_test!(
        fn send_to_unread_peer_eventually_times_out(peer, transport: super::UnixUbusTransport) {
            // Intentionally don't drain `peer` — sndbuf must stay full.
            let frame = sample_frame(0xBEEF, 1);
            let budget_ns = 100_000_000; // 100 ms
            let mut last_err = None;
            for _ in 0..(64 * 1024) {
                match transport.send_with_budget(&frame, budget_ns) {
                    Ok(()) => continue,
                    Err(e) => {
                        last_err = Some(e);
                        break;
                    }
                }
            }
            match last_err {
                Some(UbusError::Io(s)) if s.contains("send") => {}
                other => panic!("expected Io send timeout, got {other:?}"),
            }
            let _ = &peer;
        }
    );

    #[test]
    fn connect_to_missing_path_returns_io_error() {
        let pid = rustix::process::getpid().as_raw_nonzero().get();
        let ts = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
        let path = std::env::temp_dir().join(std::format!(
            "cellctl_ubus_does_not_exist_{pid}_{}_{}",
            ts.tv_sec,
            ts.tv_nsec
        ));
        let path = path.to_str().expect("utf-8 tmp path");
        match UnixUbusTransport::connect(path) {
            Err(UbusError::Io(_)) => {}
            Err(e) => panic!("expected Io, got {e:?}"),
            Ok(_) => panic!("expected Io error, got connected transport"),
        }
    }

    fn loop_recv(t: &mut UnixUbusTransport, max_polls: usize) -> Option<Frame> {
        for _ in 0..max_polls {
            match t.recv() {
                Ok(Some(f)) => return Some(f),
                Ok(None) => continue,
                Err(e) => panic!("recv: {e:?}"),
            }
        }
        None
    }
}
