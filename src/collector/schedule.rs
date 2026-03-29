//! Fixed-cadence scheduler.
//!
//! `next_deadline_ns` computes the next absolute deadline given the current
//! time and the configured interval, sleep-adjusted so a slow tick doesn't
//! drift the cadence. The actual sleep is delegated to the platform layer
//! (`platform::sleep_until_ns`) which uses `clock_nanosleep(TIMER_ABSTIME)`.

/// Compute the next absolute deadline, given the previous deadline and the
/// interval. If we're already past `prev_deadline + interval` (slow tick),
/// skip forward to the next slot — never backwards. This is the same logic
/// the shell's `sleep_adjusted` did, made deterministic.
pub fn next_deadline_ns(prev_deadline_ns: u64, now_ns: u64, interval_ns: u64) -> u64 {
    // A zero interval would loop forever; clamp to 1ns. Config validation
    // already rejects interval=0, so this is purely a defensive guard for
    // out-of-band callers (tests, future bindings).
    let interval_ns = interval_ns.max(1);
    // Compute the count of skipped slots directly. A `while next <= now_ns`
    // loop with `saturating_add` does not terminate at u64::MAX: once both
    // sides saturate, the predicate stays true forever. Division avoids
    // the trap.
    let next = prev_deadline_ns.saturating_add(interval_ns);
    if next > now_ns {
        return next;
    }
    let behind = now_ns - prev_deadline_ns;
    let slots = behind / interval_ns + 1;
    prev_deadline_ns.saturating_add(slots.saturating_mul(interval_ns))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEC: u64 = 1_000_000_000;

    #[test]
    fn fast_tick_keeps_cadence() {
        // Tick took 1s; interval is 30s; next deadline is original + 30s.
        let next = next_deadline_ns(100 * SEC, 101 * SEC, 30 * SEC);
        assert_eq!(next, 130 * SEC);
    }

    #[test]
    fn slow_tick_skips_a_slot() {
        // Tick took 31s; we missed one slot. Skip forward.
        let next = next_deadline_ns(100 * SEC, 131 * SEC, 30 * SEC);
        assert_eq!(next, 160 * SEC);
    }

    #[test]
    fn very_slow_tick_skips_multiple() {
        let next = next_deadline_ns(100 * SEC, 200 * SEC, 30 * SEC);
        assert_eq!(next, 220 * SEC);
    }

    #[test]
    fn zero_interval_does_not_hang() {
        // Defensive guard against misuse; advance by 1ns rather than loop forever.
        let next = next_deadline_ns(100, 100, 0);
        assert!(next > 100);
    }

    #[test]
    fn near_u64_max_does_not_hang() {
        // Saturation trap regression: a `while next <= now { next = sat_add }`
        // body never terminates once both saturate at u64::MAX.
        let now = u64::MAX - 1;
        let prev = u64::MAX - 1_000_000;
        let next = next_deadline_ns(prev, now, SEC);
        assert!(next >= now);
    }
}
