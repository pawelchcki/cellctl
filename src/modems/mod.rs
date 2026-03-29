//! Modem catalog — typed, in-source registry of supported modems.
//!
//! Used by:
//! - discovery (filter sysfs walk by VID/PID),
//! - `cellctl modems list` output.
//!
//! New parts get added by appending one struct literal to
//! [`SUPPORTED`]. A single physical part can ship under multiple
//! USB product IDs depending on firmware/USB-mode config (the
//! FM350-GL is the canonical example: `0x7126` and `0x7127` both
//! refer to the same module in different host-class personalities).
//! The catalog handles that with `pids: &'static [u16]` rather than
//! one entry per PID.

/// Static descriptor for one supported modem model.
///
/// `at_iface_descriptor` is the USB function descriptor index of
/// the AT-primary interface — i.e., the `:1.<n>` suffix in
/// `/sys/bus/usb/devices/<port>:1.<n>/`. The FM350 publishes its
/// shared modem AT interface at descriptor 6.
///
/// `pids` is `&'static [u16]` rather than a `Vec`/array because every
/// catalog entry is a `const` literal. The non-empty invariant is
/// enforced in [`Modem::primary_pid`] (runtime assert) and in the
/// `pids_non_empty` test that walks [`SUPPORTED`] — adding an empty
/// `pids: &[]` would fail the test before it could ship.
#[derive(Debug, Eq, PartialEq, Clone, Copy)]
pub struct Modem {
    pub vendor: &'static str,
    pub model: &'static str,
    pub vid: u16,
    /// All product IDs that map to this same physical part. Most
    /// modems have one; the FM350-GL has two (USB-class swap), so
    /// the catalog stores a slice. Always non-empty by catalog
    /// convention; use [`Self::primary_pid`] when a representative
    /// single PID is needed.
    pub pids: &'static [u16],
    pub at_iface_descriptor: u8,
    pub default_baud: u32,
}

impl Modem {
    /// True when this catalog entry claims the given PID.
    pub fn matches_pid(&self, pid: u16) -> bool {
        self.pids.contains(&pid)
    }

    /// First PID of this catalog entry — used by NDJSON renderers and
    /// any other shape that can only carry one. Panics if `pids` is
    /// empty; the catalog convention is that every entry has at least
    /// one PID, and the `pids_non_empty` test pins that for everything
    /// in [`SUPPORTED`].
    pub fn primary_pid(&self) -> u16 {
        self.pids[0]
    }
}

/// Fibocom FM350-GL — first target, MediaTek T700 chipset.
///
/// Two PIDs in the wild: `0x7126` (legacy "MBIM + AT") and `0x7127`
/// (newer multi-function with RNDIS + AT + diag). Both expose the
/// shared modem AT interface at descriptor 6, so a single catalog
/// entry covers both.
pub const FM350_GL: Modem = Modem {
    vendor: "Fibocom",
    model: "FM350-GL",
    vid: 0x0e8d, // MediaTek
    pids: &[0x7126, 0x7127],
    at_iface_descriptor: 6,
    default_baud: 115_200,
};

/// All modems the binary knows how to talk to.
pub const SUPPORTED: &[Modem] = &[FM350_GL];

/// Look up a catalog entry by USB vendor/product id.
pub fn lookup_by_vid_pid(vid: u16, pid: u16) -> Option<&'static Modem> {
    SUPPORTED
        .iter()
        .find(|m| m.vid == vid && m.matches_pid(pid))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fm350_round_trip_legacy_pid() {
        let m = lookup_by_vid_pid(0x0e8d, 0x7126).expect("FM350 known");
        assert_eq!(m.vendor, "Fibocom");
        assert_eq!(m.model, "FM350-GL");
        assert_eq!(m.at_iface_descriptor, 6);
        assert_eq!(m.default_baud, 115_200);
    }

    #[test]
    fn fm350_round_trip_multifunction_pid() {
        // 0x7127 is what the FM350 reports in RNDIS + AT mode (the
        // OpenWrt 24.10 default). Same module, must hit the same
        // catalog entry as 0x7126.
        let m = lookup_by_vid_pid(0x0e8d, 0x7127).expect("FM350 7127 known");
        assert_eq!(m.model, "FM350-GL");
    }

    #[test]
    fn unknown_returns_none() {
        assert!(lookup_by_vid_pid(0x0000, 0x0000).is_none());
        assert!(lookup_by_vid_pid(0x0e8d, 0x9999).is_none());
    }

    #[test]
    fn supported_is_non_empty() {
        assert!(!SUPPORTED.is_empty());
    }

    #[test]
    fn pids_non_empty() {
        // primary_pid()'s indexing-into-[0] is only safe because every
        // catalog entry has at least one PID. Pin that here so an
        // accidental `pids: &[]` fails CI before it can panic at runtime.
        for m in SUPPORTED {
            assert!(!m.pids.is_empty(), "{} has empty pids slice", m.model);
            // Round-trip: primary_pid must match by `matches_pid`.
            assert!(m.matches_pid(m.primary_pid()));
        }
    }
}
