//! Serial TTY transport — opens a `/dev/tty*` device, configures it for
//! raw I/O at a chosen baud rate, and exposes it as a [`Transport`] so the
//! engine's `Session` can drive a real modem from the CLI.

use alloc::format;
use alloc::string::{String, ToString};

use core::time::Duration;

use rustix::fd::{AsFd, OwnedFd};
use rustix::fs::{flock, FlockOperation, Mode, OFlags};
use rustix::io::{Errno, IoSlice, IoSliceMut};

use crate::engine::transport::{Transport, TransportError};

/// Errors surfaced when opening or configuring a tty.
#[derive(Debug)]
pub enum OpenError {
    /// `open(2)` failed (path missing, permission denied, …).
    Open(Errno),
    /// `tcgetattr` / `tcsetattr` / `tcflush` failed (not a terminal, etc.).
    Termios(Errno),
    /// Read or write on the freshly-opened fd failed (the post-open
    /// `ATE0` write or the trailing-payload drain). Distinct from
    /// `Termios` so the operator's error message names the right
    /// subsystem.
    Io(Errno),
    /// Another process holds an exclusive `flock` on this TTY — almost
    /// certainly a running `cellctl daemon` (or a sibling one-shot CLI
    /// that hasn't released yet). Distinguished from `Open` so the
    /// operator gets a directly-actionable hint instead of a bare errno.
    Busy,
}

impl OpenError {
    pub fn message(&self) -> String {
        match self {
            OpenError::Open(e) => format!("open: errno {}", e.raw_os_error()),
            OpenError::Termios(e) => format!("termios: errno {}", e.raw_os_error()),
            OpenError::Io(e) => format!("io: errno {}", e.raw_os_error()),
            OpenError::Busy => {
                "modem busy: another cellctl process is holding the TTY (stop the daemon or use a different TTY)"
                    .to_string()
            }
        }
    }
}

/// A blocking-with-deadline serial port. The session polls `read` repeatedly
/// against a deadline; we use `O_NONBLOCK` so a stalled modem returns
/// `WouldBlock` rather than hanging the read.
pub struct TtyTransport {
    fd: OwnedFd,
}

impl TtyTransport {
    /// Open `path` (e.g. `/dev/ttyUSB2`), put it in raw mode at `baud` baud
    /// (typical: 115200), and disable the kernel's controlling-terminal and
    /// canonical-input behaviour.
    pub fn open(path: &str, baud: u32) -> Result<Self, OpenError> {
        let fd = rustix::fs::open(
            path,
            OFlags::RDWR | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(OpenError::Open)?;

        try_lock_exclusive(fd.as_fd())?;

        let mut t = rustix::termios::tcgetattr(fd.as_fd()).map_err(OpenError::Termios)?;
        t.make_raw();
        t.set_speed(baud).map_err(OpenError::Termios)?;
        rustix::termios::tcsetattr(fd.as_fd(), rustix::termios::OptionalActions::Now, &t)
            .map_err(OpenError::Termios)?;

        // Drain anything the kernel buffered before we got here. URCs
        // from a previous consumer would otherwise look like the next
        // command's response (`Decode(WrongPrefix)` on the first
        // dispatch). `tcflush(TCIFLUSH)` discards pending input without
        // affecting output. Failure here means the fd is structurally
        // broken (EBADF/ENOTTY) — bubble out so the operator sees the
        // real cause rather than a confusing first-command failure.
        rustix::termios::tcflush(fd.as_fd(), rustix::termios::QueueSelector::IFlush)
            .map_err(OpenError::Termios)?;

        // Silence command echo. Without ATE0, setter-style decoders see
        // the echoed `AT+...` line in their response body and surface it
        // as `Decode(Malformed)`. ATE0 is idempotent — a modem already
        // in ATE0 just answers OK. The fd is O_NONBLOCK so EAGAIN /
        // EINTR / partial writes are real possibilities; retry until
        // the whole 5-byte line is out, with a short bounded deadline so
        // a wedged modem can't stall open forever.
        write_all_bounded(fd.as_fd(), b"ATE0\r", core::time::Duration::from_secs(1))?;

        // tcflush only clears what the kernel has already dequeued from
        // the USB endpoint. The previous AT consumer typically returns
        // as soon as it sees `OK`, leaving trailing payload (URCs,
        // in-flight multi-line responses) in the modem itself; those
        // bytes arrive a few ms after open and would poison the first
        // response. Short read-and-discard sweep to absorb them.
        drain_for(fd.as_fd(), core::time::Duration::from_millis(200))?;

        Ok(Self { fd })
    }
}

/// Take an exclusive advisory lock on `fd` (cellctl-wide TTY mutex).
/// Released on FD close, so no stale-lock cleanup is needed even if a
/// previous holder SIGKILL'd. NFS-mounted /dev has different flock
/// semantics — documented, not supported.
fn try_lock_exclusive(fd: rustix::fd::BorrowedFd<'_>) -> Result<(), OpenError> {
    match flock(fd, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(()),
        Err(e) if e == Errno::WOULDBLOCK || e == Errno::AGAIN => Err(OpenError::Busy),
        Err(e) => Err(OpenError::Io(e)),
    }
}

// 1ms yield between non-blocking retries throughout this module —
// caps the session's busy-loop at ~1kHz while still letting the
// caller observe its own deadline. Inlined at each callsite below.

/// Write `buf` in full, retrying on EAGAIN/EINTR + partial writes within
/// `budget`. Used at open-time for the one-shot `ATE0` line — we can't
/// just drop it on the floor (silent EAGAIN would leave echo on, which
/// breaks every setter-style decoder downstream).
fn write_all_bounded(
    fd: rustix::fd::BorrowedFd<'_>,
    mut buf: &[u8],
    budget: core::time::Duration,
) -> Result<(), OpenError> {
    // `as_nanos()` is u128; clamp before truncating to u64 so a long
    // budget can't wrap into a near-zero deadline.
    let budget_ns = u64::try_from(budget.as_nanos()).unwrap_or(u64::MAX);
    let deadline_ns = crate::platform::clock_now_ns().saturating_add(budget_ns);
    while !buf.is_empty() {
        let iov = [IoSlice::new(buf)];
        match rustix::io::writev(fd, &iov) {
            Ok(0) => return Err(OpenError::Io(Errno::IO)),
            Ok(n) => buf = &buf[n..],
            Err(e) if e == Errno::AGAIN || e == Errno::WOULDBLOCK || e == Errno::INTR => {
                if crate::platform::clock_now_ns() >= deadline_ns {
                    return Err(OpenError::Io(Errno::TIMEDOUT));
                }
                let _ = nolibc_rt::time::sleep(Duration::from_millis(1));
            }
            Err(e) => return Err(OpenError::Io(e)),
        }
    }
    Ok(())
}

/// Read-and-discard everything that arrives within `budget`. Used at
/// open-time to absorb trailing payload from whatever AT consumer last
/// touched this fd. Returns early on the first `EAGAIN` after at least
/// one chunk was drained — a quiet modem then doesn't pay the full
/// budget. Surfaces a real read error (anything other than EAGAIN/INTR)
/// so a broken fd doesn't sit silently for 200 ms.
fn drain_for(
    fd: rustix::fd::BorrowedFd<'_>,
    budget: core::time::Duration,
) -> Result<(), OpenError> {
    let budget_ns = u64::try_from(budget.as_nanos()).unwrap_or(u64::MAX);
    let deadline_ns = crate::platform::clock_now_ns().saturating_add(budget_ns);
    let mut buf = [0u8; 256];
    let mut drained_any = false;
    loop {
        if crate::platform::clock_now_ns() >= deadline_ns {
            return Ok(());
        }
        let mut iov = [IoSliceMut::new(&mut buf)];
        match rustix::io::readv(fd, &mut iov) {
            Ok(0) => return Err(OpenError::Io(Errno::IO)),
            Ok(_n) => drained_any = true,
            Err(e) if e == Errno::AGAIN || e == Errno::WOULDBLOCK || e == Errno::INTR => {
                if drained_any {
                    return Ok(());
                }
                let _ = nolibc_rt::time::sleep(Duration::from_millis(10));
            }
            Err(e) => return Err(OpenError::Io(e)),
        }
    }
}

impl Transport for TtyTransport {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, TransportError> {
        let mut iov = [IoSliceMut::new(buf)];
        match rustix::io::readv(self.fd.as_fd(), &mut iov) {
            Ok(0) => Err(TransportError::Closed),
            Ok(n) => Ok(n),
            Err(Errno::INTR) => Err(TransportError::WouldBlock),
            Err(e) if e == Errno::AGAIN || e == Errno::WOULDBLOCK => {
                let _ = nolibc_rt::time::sleep(Duration::from_millis(1));
                Err(TransportError::WouldBlock)
            }
            Err(e) => Err(TransportError::Io(e.raw_os_error())),
        }
    }

    fn write_all(&mut self, mut buf: &[u8]) -> Result<(), TransportError> {
        const WRITE_BUDGET_NS: u64 = 5 * 1_000_000_000;
        let start = crate::platform::clock_now_ns();
        while !buf.is_empty() {
            let iov = [IoSlice::new(buf)];
            match rustix::io::writev(self.fd.as_fd(), &iov) {
                Ok(0) => return Err(TransportError::Closed),
                Ok(n) => buf = &buf[n..],
                Err(Errno::INTR) => continue,
                Err(e) if e == Errno::AGAIN || e == Errno::WOULDBLOCK => {
                    if crate::platform::clock_now_ns().saturating_sub(start) > WRITE_BUDGET_NS {
                        return Err(TransportError::Io(Errno::TIMEDOUT.raw_os_error()));
                    }
                    let _ = nolibc_rt::time::sleep(Duration::from_millis(1));
                    continue;
                }
                Err(e) => return Err(TransportError::Io(e.raw_os_error())),
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use rustix::fd::AsFd;
    use ubus_testkit::unique_socket_path;

    fn open_for_lock(path: &std::path::Path) -> OwnedFd {
        rustix::fs::open(
            path.to_str().expect("utf-8 lock path"),
            OFlags::RDWR | OFlags::CREATE | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o600),
        )
        .expect("open lock test file")
    }

    #[test]
    fn try_lock_exclusive_succeeds_on_fresh_fd() {
        let path = unique_socket_path("tty_lock");
        let fd = open_for_lock(&path);
        try_lock_exclusive(fd.as_fd()).expect("first lock should succeed");
        let _ = std::fs::remove_file(&path);
    }

    /// `flock(LOCK_EX|LOCK_NB)` is per-OFD (open file description) on
    /// Linux — see flock(2). Two distinct `open()` calls on the same
    /// path produce two distinct OFDs that contend for the same
    /// kernel-side lock, which is the same arbitration the kernel
    /// applies to `cellctl daemon` vs. a sibling one-shot CLI. So
    /// this test is the cross-process scenario, modulo the irrelevant
    /// fact that both fds happen to live in the same process here.
    #[test]
    fn second_try_lock_on_same_path_returns_busy() {
        let path = unique_socket_path("tty_lock");
        let first = open_for_lock(&path);
        try_lock_exclusive(first.as_fd()).expect("first lock");

        let second = open_for_lock(&path);
        match try_lock_exclusive(second.as_fd()) {
            Err(OpenError::Busy) => {}
            other => panic!("expected Busy on contested lock, got {other:?}"),
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn lock_released_when_first_fd_closes() {
        let path = unique_socket_path("tty_lock");
        {
            let first = open_for_lock(&path);
            try_lock_exclusive(first.as_fd()).expect("first lock");
        }
        let second = open_for_lock(&path);
        try_lock_exclusive(second.as_fd()).expect("lock after first dropped");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn busy_error_message_points_at_daemon() {
        let msg = OpenError::Busy.message();
        assert!(
            msg.contains("daemon"),
            "Busy message should mention the daemon: {msg}"
        );
    }
}
