//! Sleep helpers over `rustix::thread::nanosleep`.
//!
//! [`sleep`] takes a [`Duration`] and folds the kernel's
//! "interrupted by signal" wakeup into a normal `Ok(())` return.
//! Cellctl's tick loops poll their signal flag (`take_sighup`)
//! separately at the top of each iteration, so a SIGTERM mid-sleep
//! just shortens the nap — the caller doesn't need to distinguish
//! that from a clean expiry. Real kernel errors (the `Errno` variant
//! of `NanosleepRelativeResult`) still surface so the caller can
//! log them.

use core::time::Duration;

use rustix::io::Errno;
use rustix::thread::{nanosleep, NanosleepRelativeResult, Timespec};

/// Sleep for at most `d`. Signal-induced early wakeup returns
/// `Ok(())`; only a kernel-reported error returns `Err`.
///
/// `Duration::as_secs()` is `u64` but `Timespec::tv_sec` is `i64`.
/// Sleeps long enough to overflow `i64` seconds aren't a thing this
/// codebase ever wants — clamp to `i64::MAX` rather than panic.
pub fn sleep(d: Duration) -> Result<(), Errno> {
    let ts = Timespec {
        tv_sec: d.as_secs().min(i64::MAX as u64) as i64,
        tv_nsec: d.subsec_nanos() as _,
    };
    match nanosleep(&ts) {
        NanosleepRelativeResult::Ok | NanosleepRelativeResult::Interrupted(_) => Ok(()),
        NanosleepRelativeResult::Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustix::time::{clock_gettime, ClockId};

    fn now_ns() -> u64 {
        let t = clock_gettime(ClockId::Monotonic);
        (t.tv_sec as u64) * 1_000_000_000 + t.tv_nsec as u64
    }

    #[test]
    fn zero_duration_returns_ok_promptly() {
        // No-op sleep — must not block, must not error.
        sleep(Duration::ZERO).expect("zero sleep");
    }

    #[test]
    fn nonzero_duration_actually_sleeps() {
        // Tight lower bound (5 ms): kernels routinely overshoot nanosleep,
        // so we only check we waited *at least* roughly the asked-for time.
        let want = Duration::from_millis(10);
        let start = now_ns();
        sleep(want).expect("short sleep");
        let elapsed_ns = now_ns().saturating_sub(start);
        assert!(
            elapsed_ns >= 5_000_000,
            "sleep returned far too early: {elapsed_ns} ns"
        );
    }
}
