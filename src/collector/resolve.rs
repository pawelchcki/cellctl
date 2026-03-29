//! USB-port → (tty, netdev) resolution.
//!
//! Mirrors the shell's `resolve_modem`: walk
//! `/sys/bus/usb/devices/<port>:1.6/` for the AT-primary `ttyUSB*` and
//! `/sys/class/net/<dev>/device` symlinks to find the RNDIS netdev whose
//! parent USB device shares the same `<port>` prefix.
//!
//! This module exposes the *path-construction* side for the
//! [`ModemLocator::UsbPortPath`](super::config::ModemLocator::UsbPortPath)
//! variant; the actual sysfs walk and the [`DevPath`] resolution
//! (`/sys/class/tty/<basename>/device/`) live in `platform::usb_resolve`,
//! which needs libc/rustix and isn't exercised in unit tests.
//!
//! "USB port path" here means the kernel's `<bus>-<port>[.port]*` topology
//! string (e.g. `"2-1.2"`) — the same convention used everywhere under
//! `/sys/bus/usb/devices/`. See [`ModemLocator`](super::config::ModemLocator)
//! for the full description.
//!
//! [`DevPath`]: super::config::ModemLocator::DevPath

use alloc::format;
use alloc::string::String;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolvedModem {
    pub tty: String,
    pub netdev: String,
}

/// Sysfs dir for the AT-primary interface, given a kernel USB port path
/// (`<bus>-<port>[.port]*`) and a USB function descriptor index (the
/// `:1.<n>` suffix). The FM350 publishes the shared modem AT interface
/// at descriptor 6, which is the right value for that part — see the
/// per-modem `at_iface_descriptor` in [`crate::modems`].
///
/// Only valid for [`UsbPortPath`](super::config::ModemLocator::UsbPortPath)
/// locators; [`DevPath`](super::config::ModemLocator::DevPath) modems are
/// resolved from `/sys/class/tty/<basename>/device/` in the platform layer.
pub fn at_iface_dir(usb_port: &str, descriptor: u8) -> String {
    format!("/sys/bus/usb/devices/{usb_port}:1.{descriptor}")
}

/// Sysfs dir for the parent USB device, given a kernel USB port path. The
/// RNDIS netdev's `device` symlink points at one of its children
/// (`<port>:1.X`). Same locator-variant scope as [`at_iface_dir`].
pub fn usb_device_dir(usb_port: &str) -> String {
    format!("/sys/bus/usb/devices/{usb_port}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn at_iface_path() {
        assert_eq!(at_iface_dir("2-1.2", 6), "/sys/bus/usb/devices/2-1.2:1.6");
        assert_eq!(at_iface_dir("3-2", 3), "/sys/bus/usb/devices/3-2:1.3");
    }

    #[test]
    fn usb_device_path() {
        assert_eq!(usb_device_dir("2-1.2"), "/sys/bus/usb/devices/2-1.2");
    }
}
