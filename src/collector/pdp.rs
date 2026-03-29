//! Per-modem cache of the last-known PDP (data-session) context.
//!
//! The radio attachment is in [`crate::collector::serving_cell`]; this
//! module tracks the *data-plane* side: which IP addresses the modem
//! got from the network and how long the current session has been up.
//! "Lease time" doesn't map directly in cellular — PDP contexts don't
//! expire on a fixed timer the way DHCP does — but the time since
//! activation is the closest analogue and is what operators usually
//! want to see ("how long has my LTE link been up").
//!
//! Single context (CID=1, the default Internet APN) for now.
//! Multi-CID is a follow-up: the cache would become a
//! `Vec<PdpContext>` keyed by `cid`.

use alloc::string::String;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PdpContext {
    cid: u8,
    ipv4: Option<String>,
    ipv6: Option<String>,
    /// Wall-clock millis when CGACT first reported `state=active` for
    /// this context after the last inactive observation. `None` means
    /// "currently inactive (or never observed active)". Subsequent
    /// active observations are no-op so uptime counts from the
    /// original activation, not the latest poll.
    activated_at_ms: Option<u64>,
}

impl PdpContext {
    pub fn new(cid: u8) -> Self {
        Self {
            cid,
            ipv4: None,
            ipv6: None,
            activated_at_ms: None,
        }
    }

    pub fn cid(&self) -> u8 {
        self.cid
    }
    pub fn ipv4(&self) -> Option<&str> {
        self.ipv4.as_deref()
    }
    pub fn ipv6(&self) -> Option<&str> {
        self.ipv6.as_deref()
    }
    pub fn activated_at_ms(&self) -> Option<u64> {
        self.activated_at_ms
    }
    pub fn uptime_ms(&self, now_ms: u64) -> Option<u64> {
        self.activated_at_ms.map(|t| now_ms.saturating_sub(t))
    }

    /// CGACT reported `state=1` for this context. First observation
    /// after inactivity timestamps; subsequent observations are no-op
    /// so uptime tracks the original activation, not the latest poll.
    pub fn observe_active(&mut self, now_ms: u64) {
        if self.activated_at_ms.is_none() {
            self.activated_at_ms = Some(now_ms);
        }
    }

    /// CGACT reported `state=0` (or no row for this CID). Clear the
    /// activation timestamp + addresses so the next CGACT=1 + CGPADDR
    /// sequence starts fresh and uptime restarts from the new
    /// activation.
    pub fn observe_inactive(&mut self) {
        self.activated_at_ms = None;
        self.ipv4 = None;
        self.ipv6 = None;
    }

    /// Classify the two addresses CGPADDR returned into IPv4 / IPv6
    /// buckets. Modems may emit IPv6 in either standard colon form
    /// (`2001:db8::1`) or dotted-decimal expanded form (16 groups
    /// separated by `.` — Fibocom's quirk); both are recognised.
    /// Empty strings are dropped (CGPADDR returns those for inactive
    /// or v4-only contexts in the second slot).
    pub fn update_addresses(&mut self, addr1: &str, addr2: Option<&str>) {
        for a in [Some(addr1), addr2].into_iter().flatten() {
            if a.is_empty() {
                continue;
            }
            if classify_ipv6(a) {
                self.ipv6 = Some(a.into());
            } else {
                self.ipv4 = Some(a.into());
            }
        }
    }

    /// True when incoming CGPADDR addresses would *rotate* either cached
    /// address (Some prev → Some new, prev != new). Initial `None → Some`
    /// is not a rotation. Computed against borrows so the caller can skip
    /// the snapshot allocation when nothing changed.
    pub fn rotates_against(&self, addr1: &str, addr2: Option<&str>) -> bool {
        let mut new_v4: Option<&str> = None;
        let mut new_v6: Option<&str> = None;
        for a in [Some(addr1), addr2].into_iter().flatten() {
            if a.is_empty() {
                continue;
            }
            if classify_ipv6(a) {
                new_v6 = Some(a);
            } else {
                new_v4 = Some(a);
            }
        }
        let rot = |prev: Option<&str>, now: Option<&str>| matches!((prev, now), (Some(p), Some(n)) if p != n);
        rot(self.ipv4(), new_v4) || rot(self.ipv6(), new_v6)
    }
}

fn classify_ipv6(s: &str) -> bool {
    // Standard form: contains ':'.
    if s.contains(':') {
        return true;
    }
    // FM350 dotted-decimal IPv6: 16 numeric groups separated by `.`.
    // IPv4 has 4; anything more is the v6 quirk form.
    s.split('.').count() > 4
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observe_active_then_inactive_resets_addresses() {
        let mut c = PdpContext::new(1);
        c.observe_active(1_000);
        c.update_addresses("10.0.0.1", Some("2001:db8::1"));
        assert_eq!(c.ipv4(), Some("10.0.0.1"));
        assert_eq!(c.ipv6(), Some("2001:db8::1"));
        assert_eq!(c.activated_at_ms(), Some(1_000));

        c.observe_inactive();
        assert_eq!(c.ipv4(), None);
        assert_eq!(c.ipv6(), None);
        assert_eq!(c.activated_at_ms(), None);
    }

    #[test]
    fn repeat_active_observations_do_not_reset_activation_time() {
        let mut c = PdpContext::new(1);
        c.observe_active(1_000);
        c.observe_active(2_000);
        c.observe_active(5_000);
        assert_eq!(c.activated_at_ms(), Some(1_000));
        assert_eq!(c.uptime_ms(7_000), Some(6_000));
    }

    #[test]
    fn classify_ipv6_recognises_dotted_decimal_form() {
        // Fibocom expanded form: 16 dotted groups for IPv6.
        assert!(classify_ipv6("32.1.13.184.0.0.0.0.0.0.0.0.0.0.0.1"));
        // Standard colon form.
        assert!(classify_ipv6("2001:db8::1"));
        // IPv4.
        assert!(!classify_ipv6("10.0.0.1"));
    }

    #[test]
    fn update_addresses_classifies_dual_stack() {
        let mut c = PdpContext::new(1);
        c.update_addresses("10.0.0.5", Some("2001:db8::1"));
        assert_eq!(c.ipv4(), Some("10.0.0.5"));
        assert_eq!(c.ipv6(), Some("2001:db8::1"));
    }

    #[test]
    fn update_addresses_skips_empty_slots() {
        let mut c = PdpContext::new(1);
        c.update_addresses("", Some(""));
        assert_eq!(c.ipv4(), None);
        assert_eq!(c.ipv6(), None);
    }

    #[test]
    fn rotates_against_initial_assignment_is_not_rotation() {
        let c = PdpContext::new(1);
        assert!(!c.rotates_against("10.0.0.1", Some("2001:db8::1")));
    }

    #[test]
    fn rotates_against_changed_v4_is_rotation() {
        let mut c = PdpContext::new(1);
        c.update_addresses("10.0.0.1", None);
        assert!(c.rotates_against("10.0.0.2", None));
    }

    #[test]
    fn rotates_against_changed_v6_is_rotation() {
        let mut c = PdpContext::new(1);
        c.update_addresses("2001:db8::1", None);
        assert!(c.rotates_against("2001:db8::2", None));
    }

    #[test]
    fn rotates_against_unchanged_pair_is_not_rotation() {
        let mut c = PdpContext::new(1);
        c.update_addresses("10.0.0.1", Some("2001:db8::1"));
        assert!(!c.rotates_against("10.0.0.1", Some("2001:db8::1")));
    }

    #[test]
    fn rotates_against_same_v4_changed_v6_is_rotation() {
        let mut c = PdpContext::new(1);
        c.update_addresses("10.0.0.1", Some("2001:db8::1"));
        assert!(c.rotates_against("10.0.0.1", Some("2001:db8::2")));
    }
}
