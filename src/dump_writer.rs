//! Host-side writers for the `cellctl` dump format.
//!
//! The wire format — `<unix_micros>\t<dir>\t<hex_payload>\n` — is shared
//! between `cellctl capture` (which buffers a fixed window in RAM and
//! flushes at exit) and `cellctl bringup --capture=<file>` (which streams
//! frames via `at_engine::recording::RecordingTransport` for the lifetime
//! of the bringup recipe). Both paths must produce byte-identical output
//! so `cellctl dump cut|grep|redact` and the replay machinery treat them
//! as one fixture format.
//!
//! Lives outside `src/platform` and `src/collector` so importing
//! `crate::observe` here doesn't trip the telemetry-boundary guard for
//! those modules; this is a CLI-side utility.

use alloc::format;
use alloc::string::String;
use core::cell::RefCell;

use rustix::fd::{AsFd, OwnedFd};
use rustix::fs::{Mode, OFlags};
use rustix::io::Errno;

use at_engine::dump::{hex_encode, Direction, DumpSink, ErrCtx};

use crate::platform::io::write_all_fd;

/// Render one dump-format line for a single recorded frame.
pub fn render_frame_line(ts_micros: u64, dir: Direction, payload: &[u8]) -> String {
    format!(
        "{}\t{}\t{}\n",
        ts_micros,
        dir.as_char(),
        hex_encode(payload),
    )
}

/// Open `path` for writing as a new dump file. `0600` because dump output
/// may carry IMSI / APN / cell-identity fields — keep it user-only on
/// multi-user hosts. `cellctl dump redact --field=all` is what produces a
/// safe-to-share artefact.
pub fn open_dump_file(path: &str) -> Result<OwnedFd, Errno> {
    rustix::fs::open(
        path,
        OFlags::WRONLY | OFlags::CREATE | OFlags::TRUNC | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )
}

/// Wall-clock micros for the dump's `<unix_micros>` field. Wall clock —
/// not monotonic — because the dump format is documented as UNIX micros
/// for cross-correlation with syslog and other wall-tagged captures.
pub fn wall_now_micros() -> u64 {
    let ts = rustix::time::clock_gettime(rustix::time::ClockId::Realtime);
    (ts.tv_sec as u64)
        .saturating_mul(1_000_000)
        .saturating_add((ts.tv_nsec as u64) / 1_000)
}

/// Streaming `DumpSink` that writes each frame to an `OwnedFd` in the dump
/// format the rest of the toolchain consumes. Used by
/// `cellctl bringup --capture=<file>` to capture the full bringup
/// session without buffering — bringups can run for tens of seconds and
/// emit megabytes of URC traffic, so a buffered model would either bound
/// the recording (losing late URCs) or balloon RSS.
///
/// Concurrency: `DumpSink::record` is `&self`, so the fd is held behind a
/// `RefCell`. cellctl's bringup is single-threaded by construction (the
/// session, the orchestrator, and the AT loop all run on one thread), so
/// re-entrant `record` calls cannot occur. A panic here would mean an
/// engine refactor introduced a parallel path — surface it loudly rather
/// than silently corrupt the recording.
pub struct FileDumpSink {
    fd: RefCell<OwnedFd>,
    // First write error is logged exactly once; subsequent failures are
    // dropped quietly so a wedged disk doesn't spam stderr for every
    // record. The recorded prefix on disk is still useful for triage.
    write_failed: RefCell<bool>,
}

impl FileDumpSink {
    pub fn create(path: &str) -> Result<Self, Errno> {
        let fd = open_dump_file(path)?;
        Ok(Self {
            fd: RefCell::new(fd),
            write_failed: RefCell::new(false),
        })
    }

    fn write_line(&self, line: &str) {
        if *self.write_failed.borrow() {
            return;
        }
        let fd_ref = self.fd.borrow();
        if let Err(e) = write_all_fd(fd_ref.as_fd(), line.as_bytes()) {
            *self.write_failed.borrow_mut() = true;
            nolibc_rt::eprintln!("capture: dump write failed: errno {}", e.raw_os_error());
        }
    }
}

impl DumpSink for FileDumpSink {
    fn record(&self, dir: Direction, bytes: &[u8]) {
        let ts = wall_now_micros();
        let line = render_frame_line(ts, dir, bytes);
        self.write_line(&line);
    }

    fn snapshot_on_error(&self, _ctx: ErrCtx<'_>) {
        // Bringup-capture is wire-only by design — `RecordingTransport`
        // already records every byte the engine read or wrote up to the
        // failure point, which is what fixtures need. The engine's
        // post-error context (kind / decode_err) lands in stderr via the
        // existing failure logging, not in the dump file.
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_matches_capture_format() {
        // Pinned because `cellctl dump` parses this exact shape; an
        // accidental separator change would silently break every fixture
        // produced by either capture or bringup --capture.
        let line = render_frame_line(1_777_249_311_857_260, Direction::Tx, b"ATE0\r");
        assert_eq!(line, "1777249311857260\tT\t415445300d\n");
        let line = render_frame_line(1_777_249_311_858_136, Direction::Rx, b"\r\nOK\r\n");
        assert_eq!(line, "1777249311858136\tR\t0d0a4f4b0d0a\n");
    }
}
