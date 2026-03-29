//! Drop-oldest queue between the synchronous URC reactor and SMS
//! consumers (the daemon role + the USSD waiter).
//!
//! Mirrors the shape of `crate::observe::queue::Ring`: a spin-mutex
//! bounded `VecDeque` that drops the oldest entry on overflow and bumps
//! a counter so the loss is observable. Process-global because the URC
//! handler/sink seams are `fn` pointers that cannot capture per-session
//! state.

use alloc::collections::VecDeque;
use core::sync::atomic::{AtomicU64, Ordering};
use core::time::Duration;

use spin::Mutex;

use at_codec::urc::Urc;

use sms::error::SmsErr;

/// Cold-start `+CMGL=4` sweeps go through `move_from_modem` directly and
/// do NOT enter this queue, so 64 only needs to absorb URC-driven bursts.
pub const SMS_URC_QUEUE_CAP: usize = 64;

static QUEUE: Mutex<VecDeque<Urc>> = Mutex::new(VecDeque::new());
static DROPPED: AtomicU64 = AtomicU64::new(0);

/// Serialises every test that mutates the process-global `QUEUE` /
/// `DROPPED`. Cargo runs unit tests in parallel, and consumers in other
/// modules (e.g. `daemon_role`'s stale-flush test) touch the same
/// globals, so the lock is exposed crate-wide rather than kept private
/// to this module's test submodule.
#[cfg(any(test, feature = "testing"))]
pub static TEST_GUARD: Mutex<()> = Mutex::new(());

/// Push `u` onto the back of the queue. Returns `true` if the push was
/// non-destructive; `false` if the oldest entry had to be evicted to
/// make room (in which case `dropped()` is also incremented).
pub fn try_push(u: Urc) -> bool {
    let mut q = QUEUE.lock();
    let evicted = if q.len() >= SMS_URC_QUEUE_CAP {
        q.pop_front();
        DROPPED.fetch_add(1, Ordering::Relaxed);
        true
    } else {
        false
    };
    q.push_back(u);
    !evicted
}

pub fn try_pop() -> Option<Urc> {
    QUEUE.lock().pop_front()
}

pub fn dropped() -> u64 {
    DROPPED.load(Ordering::Relaxed)
}

#[cfg(any(test, feature = "testing"))]
pub fn clear() {
    QUEUE.lock().clear();
    DROPPED.store(0, Ordering::Relaxed);
}

/// Drain every queued URC, invoking `consume` once per entry. Returns
/// the count drained. The queue lock is dropped between callbacks so a
/// slow `consume` cannot block the URC reactor.
pub fn drain_each<F: FnMut(Urc)>(mut consume: F) -> usize {
    let mut count = 0usize;
    while let Some(u) = try_pop() {
        consume(u);
        count += 1;
    }
    count
}

/// Remove all queued entries matching `pred`. Returns the count
/// discarded — used to flush stale entries from a prior round-trip
/// before a fresh `wait_for`.
pub fn discard_matching<F: Fn(&Urc) -> bool>(pred: F) -> usize {
    let mut q = QUEUE.lock();
    let before = q.len();
    q.retain(|u| !pred(u));
    before - q.len()
}

/// Block-and-poll: scan the queue for an entry matching `pred`; if not
/// present, call `drain` (which is expected to read transport bytes for
/// some short slice and feed the URC reactor) and re-scan. Returns the
/// popped entry on match, or `Ok(None)` on deadline.
///
/// Non-matching URCs are left in the queue for downstream consumers
/// (e.g. the daemon role's `tick`). This keeps `wait_for` non-destructive
/// for unrelated events that arrive during the wait window.
pub fn wait_for<F>(
    pred: F,
    deadline_ms: u64,
    now_ms: &dyn Fn() -> u64,
    drain: &mut dyn FnMut(Duration) -> Result<(), SmsErr>,
) -> Result<Option<Urc>, SmsErr>
where
    F: Fn(&Urc) -> bool,
{
    const DRAIN_SLICE: Duration = Duration::from_millis(100);
    loop {
        if let Some(u) = pop_matching(&pred) {
            return Ok(Some(u));
        }
        if now_ms() >= deadline_ms {
            return Ok(None);
        }
        let remaining_ms = deadline_ms.saturating_sub(now_ms());
        let slice = if remaining_ms < DRAIN_SLICE.as_millis() as u64 {
            Duration::from_millis(remaining_ms)
        } else {
            DRAIN_SLICE
        };
        drain(slice)?;
    }
}

fn pop_matching<F>(pred: &F) -> Option<Urc>
where
    F: Fn(&Urc) -> bool,
{
    let mut q = QUEUE.lock();
    let idx = q.iter().position(pred)?;
    q.remove(idx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::String;

    /// Cargo runs unit tests in parallel by default, but every test in
    /// this module mutates the process-global `QUEUE` / `DROPPED`. The
    /// crate-wide [`TEST_GUARD`] — held for the whole test body —
    /// serialises them so they cannot interleave.
    use super::TEST_GUARD as TEST_LOCK;

    fn make_cmti(idx: u16) -> Urc {
        Urc::Cmti {
            mem: String::from("ME"),
            index: idx,
        }
    }

    #[test]
    fn push_and_pop_round_trip() {
        let _g = TEST_LOCK.lock();
        clear();
        assert!(try_push(make_cmti(1)));
        assert!(try_push(make_cmti(2)));
        assert!(matches!(try_pop(), Some(Urc::Cmti { index: 1, .. })));
        assert!(matches!(try_pop(), Some(Urc::Cmti { index: 2, .. })));
        assert!(try_pop().is_none());
    }

    #[test]
    fn overflow_drops_oldest_and_bumps_counter() {
        let _g = TEST_LOCK.lock();
        clear();
        let baseline = dropped();
        for i in 0..SMS_URC_QUEUE_CAP as u16 {
            assert!(try_push(make_cmti(i)));
        }
        // One past capacity: oldest evicted, push reports "evicted".
        assert!(!try_push(make_cmti(0xFFFF)));
        assert_eq!(dropped(), baseline + 1);
        match try_pop() {
            Some(Urc::Cmti { index, .. }) => assert_eq!(index, 1),
            _ => panic!("expected oldest-after-evict"),
        }
    }

    #[test]
    fn wait_for_returns_first_match_and_leaves_others() {
        let _g = TEST_LOCK.lock();
        clear();
        try_push(Urc::Cmti {
            mem: String::from("ME"),
            index: 7,
        });
        try_push(Urc::Cusd {
            m: 0,
            ussd_string: None,
        });
        let now = || 0u64;
        let mut drain = |_: Duration| -> Result<(), SmsErr> { Ok(()) };
        let got = wait_for(|u| matches!(u, Urc::Cusd { .. }), 1_000, &now, &mut drain).unwrap();
        assert!(matches!(got, Some(Urc::Cusd { .. })));
        // The non-matching CMTI must remain.
        assert!(matches!(try_pop(), Some(Urc::Cmti { .. })));
    }

    #[test]
    fn discard_matching_removes_only_matching_entries() {
        let _g = TEST_LOCK.lock();
        clear();
        try_push(make_cmti(1));
        try_push(Urc::Cusd {
            m: 0,
            ussd_string: None,
        });
        try_push(make_cmti(2));
        try_push(Urc::Cusd {
            m: 1,
            ussd_string: None,
        });
        let removed = discard_matching(|u| matches!(u, Urc::Cusd { .. }));
        assert_eq!(removed, 2);
        // The CMTIs must remain in original order.
        assert!(matches!(try_pop(), Some(Urc::Cmti { index: 1, .. })));
        assert!(matches!(try_pop(), Some(Urc::Cmti { index: 2, .. })));
        assert!(try_pop().is_none());
    }

    #[test]
    fn wait_for_returns_none_on_deadline() {
        let _g = TEST_LOCK.lock();
        clear();
        // `now` and `drain` need shared, mutable access to the fake
        // clock; closures can't both borrow `&mut` at once, so keep
        // the clock in an atomic for the duration of this test.
        static FAKE_NOW: AtomicU64 = AtomicU64::new(0);
        FAKE_NOW.store(0, Ordering::Relaxed);
        let now = || FAKE_NOW.load(Ordering::Relaxed);
        let mut drain = |slice: Duration| -> Result<(), SmsErr> {
            FAKE_NOW.fetch_add(slice.as_millis() as u64, Ordering::Relaxed);
            Ok(())
        };
        let got = wait_for(|u| matches!(u, Urc::Cusd { .. }), 500, &now, &mut drain).unwrap();
        assert!(got.is_none());
    }
}
