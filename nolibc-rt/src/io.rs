//! Stdout/Stderr writers via `rustix`.
//!
//! Two responsibilities `println!`/`eprintln!` would handle for us if
//! we were std-hosted:
//!
//! 1. **Partial writes.** A `write(2)` against a pipe may transfer
//!    fewer bytes than requested; without retrying we silently
//!    truncate output.
//! 2. **EPIPE on stdout.** Once the reader of `cellctl at … | head`
//!    closes its end, every further write returns EPIPE. We latch a
//!    flag so the rest of the run becomes a no-op instead of looping
//!    through the remaining output after the consumer is gone.

use core::fmt;
use core::sync::atomic::{AtomicBool, Ordering};

use rustix::io::{write, Errno};
use rustix::stdio::{stderr, stdout};

static STDOUT_BROKEN: AtomicBool = AtomicBool::new(false);

pub struct Stdout;
pub struct Stderr;

fn write_all(fd: rustix::fd::BorrowedFd<'_>, mut bytes: &[u8]) -> Result<(), Errno> {
    while !bytes.is_empty() {
        match write(fd, bytes) {
            Ok(0) => return Err(Errno::IO),
            Ok(n) => bytes = &bytes[n..],
            Err(Errno::INTR) => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

impl fmt::Write for Stdout {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if STDOUT_BROKEN.load(Ordering::Relaxed) {
            return Ok(());
        }
        // SAFETY: the stdout fd is set up by the runtime before main.
        let fd = unsafe { stdout() };
        if let Err(e) = write_all(fd, s.as_bytes()) {
            if e == Errno::PIPE {
                STDOUT_BROKEN.store(true, Ordering::Relaxed);
            }
            return Err(fmt::Error);
        }
        Ok(())
    }
}

impl fmt::Write for Stderr {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        // SAFETY: the stderr fd is set up by the runtime before main.
        let fd = unsafe { stderr() };
        write_all(fd, s.as_bytes()).map_err(|_| fmt::Error)
    }
}

/// True once a write to stdout has hit `EPIPE`. Subcommands looping
/// over large outputs (peek, dumpbrom, sweep --all) should check this
/// between iterations to bail early.
pub fn stdout_broken() -> bool {
    STDOUT_BROKEN.load(Ordering::Relaxed)
}
