//! VID:PID match table from mtkclient's `usb_ids.py`, restricted to BROM /
//! preloader entry points. Filesystem enumeration of `/dev/bus/usb/` lives
//! in `usbfs.rs`.

/// (vid, pid, priority — lower = preferred). Primary FM350 BROM target is
/// `0x0E8D:0x0003`; preloader IDs are listed at lower priority so that, when
/// both appear (unusual), the BROM-mode device wins.
pub const KNOWN_IDS: &[(u16, u16, u8)] = &[
    (0x0E8D, 0x0003, 0), // MediaTek BROM (FM350 target)
    (0x0E8D, 0x2000, 1), // MediaTek preloader
    (0x0E8D, 0x2001, 1),
    (0x0E8D, 0x20FF, 1),
    (0x0E8D, 0x3000, 1),
    (0x0FCE, 0x0003, 0), // Sony rebrand
    (0x1004, 0x6000, 1), // LG rebrand
    (0x22D9, 0x2764, 1), // Oppo rebrand
];

pub fn is_known(vid: u16, pid: u16) -> Option<u8> {
    KNOWN_IDS
        .iter()
        .find(|(v, p, _)| *v == vid && *p == pid)
        .map(|(_, _, prio)| *prio)
}
