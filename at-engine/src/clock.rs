//! Monotonic-clock seam.
//!
//! `Session` reads time through a `Clock` trait so the engine has no
//! direct dependency on a platform call. Production wires a real clock
//! (e.g. `crate::platform::clock_now_ns` in `cellctl`); tests wire a
//! `TestClock` whose advance is observable.
//!
//! `NoClock` (returns 0) is gated behind `cfg(test, feature = "testing")`
//! so a production binary cannot accidentally instantiate a clock that
//! makes deadlines unfireable.

pub trait Clock {
    /// Monotonic nanoseconds since an arbitrary epoch.
    fn now_ns(&self) -> u64;
}

/// Always-zero clock. Tests-only because `now_ns() == 0` makes every
/// deadline check (`now() < deadline`) trivially true and would freeze
/// any real-time loop that depends on it.
#[cfg(any(test, feature = "testing"))]
#[derive(Copy, Clone, Debug, Default)]
pub struct NoClock;

#[cfg(any(test, feature = "testing"))]
impl Clock for NoClock {
    fn now_ns(&self) -> u64 {
        0
    }
}

#[cfg(any(test, feature = "testing"))]
pub static NO_CLOCK: NoClock = NoClock;

#[cfg(any(test, feature = "testing"))]
pub mod test_clock {
    //! Process-global atomic clock for engine tests.
    //!
    //! `TEST_CLOCK_LOCK` serialises tests that share the binary so one
    //! test's `set_ns` doesn't clobber another test's expectations.
    //! Acquire once at the top of the test (or via a helper) and hold for
    //! the test's lifetime.

    use core::sync::atomic::{AtomicU64, Ordering};

    static NOW_NS: AtomicU64 = AtomicU64::new(0);

    pub static TEST_CLOCK_LOCK: spin::Mutex<()> = spin::Mutex::new(());

    pub fn now_ns() -> u64 {
        NOW_NS.load(Ordering::Acquire)
    }

    pub fn set_ns(v: u64) {
        NOW_NS.store(v, Ordering::Release);
    }

    pub fn advance(d: core::time::Duration) {
        NOW_NS.fetch_add(d.as_nanos() as u64, Ordering::AcqRel);
    }

    /// Zero-sized handle to the process-global test clock. Pass to
    /// `Session::with_seams` (or accept `Session::new` defaults under
    /// the `testing` feature) to read deterministic time.
    #[derive(Copy, Clone, Debug, Default)]
    pub struct TestClock;

    impl super::Clock for TestClock {
        fn now_ns(&self) -> u64 {
            now_ns()
        }
    }

    pub static TEST_CLOCK: TestClock = TestClock;
}
