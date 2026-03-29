//! Topology handles: typed wrappers over the two kernel-side strings the
//! sysfs walker produces — a USB topology path and a tty device path.
//! The wrappers are deliberately minimal (`String` inside, no validation):
//! their value is preventing producer/consumer swap at compile time, not
//! policing the bytes. Nothing in the codebase wants to constrain port
//! paths beyond "what the kernel emits".

use alloc::string::String;
use core::fmt;

/// Kernel USB topology handle — the `<bus>-<port>[.port]*` shape used
/// in `/sys/bus/usb/devices/<port>/` (e.g. `"2-1.2"`). Stable across
/// re-enumeration for a given physical socket; that's what makes it the
/// preferred locator over `usbN` device numbers.
#[derive(Debug, Eq, PartialEq, Clone, Hash, Ord, PartialOrd)]
pub struct UsbPortPath(String);

impl UsbPortPath {
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
    pub fn into_string(self) -> String {
        self.0
    }
}

impl fmt::Display for UsbPortPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for UsbPortPath {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl From<String> for UsbPortPath {
    fn from(s: String) -> Self {
        Self(s)
    }
}

impl From<&str> for UsbPortPath {
    fn from(s: &str) -> Self {
        Self(String::from(s))
    }
}

impl PartialEq<&str> for UsbPortPath {
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
}

impl PartialEq<str> for UsbPortPath {
    fn eq(&self, other: &str) -> bool {
        self.0 == other
    }
}

/// Absolute character-device path to an AT-primary tty, e.g.
/// `"/dev/ttyUSB2"`. Distinct type from [`UsbPortPath`] so a producer
/// can't hand it to a consumer that wanted a topology string.
#[derive(Debug, Eq, PartialEq, Clone, Hash, Ord, PartialOrd)]
pub struct TtyDevPath(String);

impl TtyDevPath {
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
    pub fn into_string(self) -> String {
        self.0
    }
}

impl fmt::Display for TtyDevPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for TtyDevPath {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl From<String> for TtyDevPath {
    fn from(s: String) -> Self {
        Self(s)
    }
}

impl From<&str> for TtyDevPath {
    fn from(s: &str) -> Self {
        Self(String::from(s))
    }
}

impl PartialEq<&str> for TtyDevPath {
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
}

impl PartialEq<str> for TtyDevPath {
    fn eq(&self, other: &str) -> bool {
        self.0 == other
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_usb_port_path() {
        let p = UsbPortPath::new("2-1.2");
        assert_eq!(p.as_str(), "2-1.2");
        assert_eq!(p.clone().into_string(), "2-1.2");
    }

    #[test]
    fn round_trip_tty_dev_path() {
        let p = TtyDevPath::new("/dev/ttyUSB2");
        assert_eq!(p.as_str(), "/dev/ttyUSB2");
        assert_eq!(p.clone().into_string(), "/dev/ttyUSB2");
    }
}
