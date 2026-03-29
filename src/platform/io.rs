//! Shared file-I/O primitives: open + drain + EINTR retry, with a
//! byte ceiling so a misconfigured symlink (`/dev/zero`, a runaway
//! pipe) can't OOM the daemon.

use alloc::vec::Vec;

use rustix::fd::{AsFd, BorrowedFd};
use rustix::fs::{Mode, OFlags};
use rustix::io::Errno;

/// Read up to `max_bytes` from `fd`, transparently retrying on
/// `EINTR`. Returns `Errno::FBIG` if the file's contents exceed the
/// cap so callers can render a meaningful error rather than triggering
/// the kernel's OOM killer.
pub fn read_all_fd(fd: impl AsFd, max_bytes: usize) -> Result<Vec<u8>, Errno> {
    let fd = fd.as_fd();
    let mut out = Vec::with_capacity(512);
    let mut tmp = [0u8; 4096];
    loop {
        match rustix::io::read(fd, &mut tmp) {
            Ok(0) => break,
            Ok(n) => {
                if out.len() + n > max_bytes {
                    return Err(Errno::FBIG);
                }
                out.extend_from_slice(&tmp[..n]);
            }
            Err(Errno::INTR) => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(out)
}

/// Open `path` read-only and read the full contents up to `max_bytes`.
/// `NOENT` collapses to `Ok(None)` so callers can treat absent files as
/// the empty case without separate stat+open dancing.
pub fn read_path_capped(path: &str, max_bytes: usize) -> Result<Option<Vec<u8>>, Errno> {
    match rustix::fs::open(path, OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty()) {
        Ok(fd) => read_all_fd(fd, max_bytes).map(Some),
        Err(Errno::NOENT) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Loop `write(2)` until `bytes` is fully written, retrying `EINTR`. Other
/// errnos surface so the caller can decide whether to abort.
pub fn write_all_fd(fd: BorrowedFd<'_>, mut bytes: &[u8]) -> Result<(), Errno> {
    while !bytes.is_empty() {
        match rustix::io::write(fd, bytes) {
            Ok(0) => return Err(Errno::IO),
            Ok(n) => bytes = &bytes[n..],
            Err(Errno::INTR) => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}
