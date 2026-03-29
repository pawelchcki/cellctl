//! Resolve a USB topology port (e.g. `2-1.1`) to the kernel netdev that
//! shares its USB ancestry — typically the RNDIS / CDC-ECM `ethN` exposed
//! by the modem.
//!
//! Strategy: read the target of `/sys/class/net/<n>/device` and pull the
//! trailing path component. On a USB-attached netdev that is always of
//! the form `<port>:<config>.<intf>` (e.g. `2-1.1:1.0`) — anchoring on
//! the `<port>:` prefix uniquely identifies the owning port. This is
//! robust against the kernel emitting either a short relative target
//! (`../../../2-1.1:1.0`) or a fully canonical
//! (`/sys/devices/.../2-1.1/2-1.1:1.0`) form. Trying to canonicalise the
//! relative form lexically gives the wrong path because the kernel's
//! `device` symlink crosses subsystem boundaries that aren't represented
//! in a single `..` walk.

use alloc::format;
use alloc::string::{String, ToString};

use rustix::fd::AsFd;
use rustix::fs::{self, Mode, OFlags};
use rustix::io::Errno;

#[derive(Debug, Eq, PartialEq)]
pub enum NetdevError {
    /// No netdev under `/sys/class/net/` had ancestry through `<port>`.
    /// Could mean the modem's RNDIS interface isn't enumerated yet, or
    /// the kernel module isn't loaded.
    NotFound { port: String },
    /// Errno from a sysfs scan. Surfaces the path that failed so the
    /// operator can poke at it directly.
    Sysfs { errno: i32, path: String },
}

impl NetdevError {
    pub fn message(&self) -> String {
        match self {
            NetdevError::NotFound { port } => {
                format!("no netdev under /sys/class/net/* shares USB port {port}")
            }
            NetdevError::Sysfs { errno, path } => {
                format!("sysfs read of {path} failed: errno {errno}")
            }
        }
    }
}

/// Find the netdev whose `/sys/class/net/<n>/device` link points at a USB
/// interface owned by `port`. Returns the bare netdev name (e.g. `eth3`).
pub fn resolve_netdev(port: &str) -> Result<String, NetdevError> {
    let needle = format!("{port}:");

    let dir_path = "/sys/class/net";
    let dir_fd = fs::open(
        dir_path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|e| NetdevError::Sysfs {
        errno: e.raw_os_error(),
        path: dir_path.to_string(),
    })?;
    let iter = fs::Dir::read_from(dir_fd.as_fd()).map_err(|e| NetdevError::Sysfs {
        errno: e.raw_os_error(),
        path: dir_path.to_string(),
    })?;
    for entry in iter {
        let entry = entry.map_err(|e| NetdevError::Sysfs {
            errno: e.raw_os_error(),
            path: dir_path.to_string(),
        })?;
        let name_bytes = entry.file_name().to_bytes();
        if name_bytes == b"." || name_bytes == b".." {
            continue;
        }
        // Non-UTF-8 names in /sys/class/net are vanishingly rare (kernel
        // limits interface names to ASCII alphanumerics + a few specials),
        // but if one shows up it's not our target — skip without
        // escalating since the rest of the directory is still valid.
        let name = match core::str::from_utf8(name_bytes) {
            Ok(n) => n,
            Err(_) => continue,
        };
        let device_link = format!("/sys/class/net/{name}/device");
        let target_basename = match read_link_basename(&device_link) {
            Ok(s) => s,
            // Many netdevs (lo, virtual interfaces) genuinely have no
            // `device` link; skip them silently. Other errors mean a
            // real sysfs IO failure (EACCES, EIO) — surface those.
            Err(Errno::NOENT) => continue,
            Err(e) => {
                return Err(NetdevError::Sysfs {
                    errno: e.raw_os_error(),
                    path: device_link,
                });
            }
        };
        if target_basename.starts_with(&needle) {
            return Ok(name.to_string());
        }
    }
    Err(NetdevError::NotFound {
        port: port.to_string(),
    })
}

/// Read a symlink and return only the trailing path component of its
/// target. A USB-attached device's `device` symlink ends in a
/// `<port>:<config>.<intf>` directory regardless of how many `..`
/// components precede it.
fn read_link_basename(path: &str) -> Result<String, Errno> {
    let mut buf = [0u8; 4096];
    let target_cstr = fs::readlinkat(rustix::fs::CWD, path, &mut buf[..])?;
    let target_bytes = target_cstr.to_bytes();
    let target_str = core::str::from_utf8(target_bytes).map_err(|_| Errno::INVAL)?;
    Ok(basename(target_str).to_string())
}

fn basename(path: &str) -> &str {
    match path.rfind('/') {
        Some(p) => &path[p + 1..],
        None => path,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basename_strips_to_last_component() {
        assert_eq!(basename("../../../2-1.1:1.0"), "2-1.1:1.0");
        assert_eq!(
            basename("/sys/devices/platform/soc/11200000.usb/usb2/2-1/2-1.1/2-1.1:1.0"),
            "2-1.1:1.0"
        );
        assert_eq!(basename("eth3"), "eth3");
    }

    #[test]
    fn nonexistent_port_returns_not_found_or_sysfs() {
        // Real port 9-99.99 doesn't exist; we expect NotFound (or Sysfs
        // if /sys/class/net is missing entirely on this host, in which
        // case we still want a deterministic Err — assert it's an Err
        // either way).
        let err = resolve_netdev("9-99.99.99").unwrap_err();
        assert!(matches!(
            err,
            NetdevError::NotFound { .. } | NetdevError::Sysfs { .. }
        ));
    }
}
