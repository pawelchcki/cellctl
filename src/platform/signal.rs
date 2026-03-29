//! SIGHUP polling for the daemon main loop.
//!
//! Procd issues `procd_send_signal` (default SIGHUP) on UCI commits;
//! we honour it by triggering a clean restart so config changes that
//! affect the tty path or state_dir take effect without the
//! `stop;start` window the init script used to take.
//!
//! The mechanism is signal-handler-free: `block_sighup` adds SIGHUP
//! to the process mask so default disposition (terminate) can't fire,
//! then each tick `take_sighup` drains pending SIGHUPs via
//! `sigtimedwait` with a zero timeout — non-blocking, no
//! async-signal-safe-handler concerns, no `sa_restorer` trampoline
//! to maintain across architectures.
//!
//! Goes through `rustix::runtime::*` directly; no libc symbol is
//! involved, matching the `aarch64-unknown-linux-none` target.

use rustix::process::Signal;
use rustix::runtime::{How, KernelSigSet, Timespec};

/// Block SIGHUP for the calling thread. Idempotent — calling twice
/// leaves the mask in the same state. Subsequent SIGHUPs stay
/// pending (coalesced — standard signals don't queue) until
/// [`take_sighup`] consumes them.
///
/// Linux propagates the calling thread's mask to threads spawned
/// later via `clone`, so calling this on the main thread before any
/// `spawn` is sufficient to cover the whole process. Threads
/// spawned *before* this call inherit the prior (unblocked) mask
/// and would terminate on SIGHUP.
pub fn block_sighup() -> Result<(), rustix::io::Errno> {
    let mut set = KernelSigSet::empty();
    set.insert(Signal::HUP);
    // Safety: we don't share the process with libc (target is
    // `linux-none` + `nolibc-rt`), so the libc-reserved-signals
    // hazard rustix calls out doesn't apply.
    unsafe { rustix::runtime::kernel_sigprocmask(How::BLOCK, Some(&set))? };
    Ok(())
}

/// Outcome of a non-blocking [`take_sighup`] poll.
pub enum SigHupPoll {
    /// A pending SIGHUP was consumed.
    Got,
    /// No SIGHUP was pending (EAGAIN), or another signal raced (EINTR).
    None,
    /// `sigtimedwait` returned an unexpected errno. The caller is
    /// responsible for surfacing this — debounce or escalate as
    /// appropriate; per-tick stderr spam isn't useful.
    Err(rustix::io::Errno),
}

/// Drain one pending SIGHUP if any, non-blocking.
///
/// Must be paired with a prior [`block_sighup`] — otherwise a SIGHUP
/// fires the default action (terminate) before we get a chance to
/// poll for it.
pub fn take_sighup() -> SigHupPoll {
    let mut set = KernelSigSet::empty();
    set.insert(Signal::HUP);
    let zero = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // Safety: as above — no libc in the process; the set contains
    // only SIGHUP; the timeout is well-formed.
    match unsafe { rustix::runtime::kernel_sigtimedwait(&set, Some(&zero)) } {
        Ok(_) => SigHupPoll::Got,
        Err(rustix::io::Errno::AGAIN) | Err(rustix::io::Errno::INTR) => SigHupPoll::None,
        Err(e) => SigHupPoll::Err(e),
    }
}
