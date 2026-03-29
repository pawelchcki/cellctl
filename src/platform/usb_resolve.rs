//! USB device resolution.
//!
//! Two layered surfaces:
//!
//! 1. **Catalog walk** ([`detect_local`], [`dev_path_to_usb_port`]) — used by
//!    `cellctl modems detect` and the `cellctl at` autodetect fallback.
//!    Maps catalog VID/PIDs to a kernel USB port path
//!    (`<bus>-<port>[.port]*`) and the AT-primary `/dev/ttyUSB*` underneath
//!    it. Returns a [`DetectionResult`] carrying both matches *and*
//!    per-step IO failures so EACCES on an interface dir isn't silently
//!    misclassified as "no modem detected".
//!
//! 2. **Wait-for-port resolution** ([`resolve_at_tty`]) — used by
//!    `cellctl bringup`. Polls a single named USB port until it appears
//!    in sysfs, then resolves its `:1.6` AT TTY. Tolerates the boot-time
//!    enumeration race where the port dir appears before its interface
//!    subdirectory is populated.
//!
//! Sysfs is queried directly through `rustix` — no shelling out, no
//! `std::fs`.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use rustix::fd::AsFd;
use rustix::fs::{self, Dir, Mode, OFlags};
use rustix::io::{Errno, IoSliceMut};

use crate::modems::{self, Modem};
use crate::topology::{TtyDevPath, UsbPortPath};

/// One USB-attached modem found locally on this host.
#[derive(Debug, Eq, PartialEq, Clone)]
pub struct LocatedModem {
    /// Catalog entry for this VID/PID.
    pub modem: &'static Modem,
    /// Kernel USB port path (e.g. `"2-1.2"`).
    pub usb_port_path: UsbPortPath,
    /// Absolute character-device path to the AT-primary tty
    /// (e.g. `"/dev/ttyUSB2"`).
    pub tty: TtyDevPath,
}

/// One filesystem step that failed during the sysfs walk. Surfaces
/// to the caller so "I can't read /sys/bus/usb/devices" doesn't
/// silently masquerade as "no modem plugged in" — operators with a
/// permissions problem need a different remedy than "is it plugged
/// in?".
#[derive(Debug, Eq, PartialEq, Clone)]
pub struct DetectionWarning {
    /// What the walk was trying to do.
    pub step: DetectionStep,
    /// Path involved in the failed step.
    pub path: String,
    /// errno from the underlying syscall.
    pub errno: i32,
}

/// What the walker was attempting when it hit an error. Coarse-
/// grained on purpose — fine enough for a useful diagnostic, coarse
/// enough that adding new branches doesn't churn callers.
#[derive(Debug, Eq, PartialEq, Clone, Copy)]
pub enum DetectionStep {
    /// Could not list `/sys/bus/usb/devices/`.
    ListDevicesRoot,
    /// Could not read `<dev>/idVendor` or `idProduct`.
    ReadId,
    /// Could not list the `<port>:1.<n>` interface dir for a
    /// catalog-matched device. This is the most operationally
    /// dangerous variant — the modem is plugged in, but we can't
    /// see its tty child. Almost always a permissions issue.
    ReadIface,
}

/// Outcome of a sysfs walk. `found` is the matched modems; `warnings`
/// are non-fatal IO failures the caller may want to surface.
#[derive(Debug, Eq, PartialEq, Clone, Default)]
pub struct DetectionResult {
    pub found: Vec<LocatedModem>,
    pub warnings: Vec<DetectionWarning>,
}

impl DetectionResult {
    /// True when the walker hit at least one error that may have
    /// hidden a real modem (typically EACCES on the interface dir).
    /// Useful for the CLI to nudge the operator toward `sudo` rather
    /// than "is it plugged in?".
    pub fn has_obscuring_errors(&self) -> bool {
        warnings_have_obscuring(&self.warnings)
    }
}

/// Single source of truth for "is this list of warnings obscuring?".
/// Both the platform-level [`DetectionResult`] and the CLI-level
/// [`crate::cli::discovery::DetectionResult`] route through this so the
/// classification rule can't drift.
pub fn warnings_have_obscuring(warnings: &[DetectionWarning]) -> bool {
    warnings
        .iter()
        .any(|w| matches!(w.step, DetectionStep::ReadIface))
}

/// Walk `/sys/bus/usb/devices/` for any device whose `idVendor`/
/// `idProduct` matches a catalog entry; for each match, find the
/// `ttyUSB*` child of the AT-primary interface dir.
///
/// IO failures during the walk are recorded in the returned
/// [`DetectionResult::warnings`] rather than swallowed. A missing
/// `/sys/bus/usb/devices/` is reported as a single warning with
/// step [`DetectionStep::ListDevicesRoot`] and an empty `found`.
pub fn detect_local() -> DetectionResult {
    detect_local_in("/sys/bus/usb/devices")
}

/// Same as [`detect_local`] but rooted at an arbitrary directory.
/// Used by integration tests against fixture sysfs trees.
pub fn detect_local_in(devices_root: &str) -> DetectionResult {
    let mut out = DetectionResult::default();
    let entries = match list_dir(devices_root) {
        Ok(v) => v,
        Err(e) => {
            out.warnings.push(DetectionWarning {
                step: DetectionStep::ListDevicesRoot,
                path: devices_root.to_string(),
                errno: e.raw_os_error(),
            });
            return out;
        }
    };
    for name in entries {
        // USB *device* dirs look like `<bus>-<port>[.port]*` — no `:`
        // and no leading `usb` prefix (those are root hubs we want
        // to skip anyway).
        if name.starts_with("usb") || name.contains(':') {
            continue;
        }
        let dev_dir = format!("{devices_root}/{name}");
        let vid_path = format!("{dev_dir}/idVendor");
        let pid_path = format!("{dev_dir}/idProduct");
        let vid = match read_hex_u16(&vid_path) {
            Ok(v) => v,
            Err(Errno::NOENT) => continue, // not a USB device dir, skip silently
            Err(e) => {
                out.warnings.push(DetectionWarning {
                    step: DetectionStep::ReadId,
                    path: vid_path,
                    errno: e.raw_os_error(),
                });
                continue;
            }
        };
        let pid = match read_hex_u16(&pid_path) {
            Ok(v) => v,
            Err(Errno::NOENT) => continue,
            Err(e) => {
                out.warnings.push(DetectionWarning {
                    step: DetectionStep::ReadId,
                    path: pid_path,
                    errno: e.raw_os_error(),
                });
                continue;
            }
        };
        let modem = match modems::lookup_by_vid_pid(vid, pid) {
            Some(m) => m,
            None => continue,
        };
        // From here on, errors are obscuring — the device matched
        // the catalog, so failing to enumerate its interface dir
        // means "we have a modem we can't see", not "no modem".
        let iface_dir = format!("{dev_dir}:1.{}", modem.at_iface_descriptor);
        match find_tty_child(&iface_dir) {
            Ok(Some(tty)) => out.found.push(LocatedModem {
                modem,
                usb_port_path: UsbPortPath::new(name),
                tty: TtyDevPath::new(format!("/dev/{tty}")),
            }),
            Ok(None) => {
                // Iface dir read fine but had no ttyUSB child. The
                // modem may be in a not-yet-bound state; record as
                // an obscuring warning so the CLI can hint. Use
                // ENOENT rather than 0 — "errno 0" reads as success
                // in any operator-facing log line.
                out.warnings.push(DetectionWarning {
                    step: DetectionStep::ReadIface,
                    path: iface_dir,
                    errno: Errno::NOENT.raw_os_error(),
                });
            }
            Err(e) => out.warnings.push(DetectionWarning {
                step: DetectionStep::ReadIface,
                path: iface_dir,
                errno: e.raw_os_error(),
            }),
        }
    }
    out
}

/// Resolve a `/dev/ttyUSB*` path back to its parent USB port path.
///
/// Walks `/sys/class/tty/<basename>/device/` (a symlink chain into
/// `/sys/bus/usb/devices/<port>:1.<n>/.../ttyUSB<n>`) and trims the
/// `:1.<n>` suffix from the nearest interface-directory component to
/// return just the topology string. Returns `None` if the path
/// doesn't resolve into a USB device tree.
pub fn dev_path_to_usb_port(dev_path: &TtyDevPath) -> Option<UsbPortPath> {
    let basename = dev_path.as_str().rsplit('/').next()?;
    let link = format!("/sys/class/tty/{basename}/device");
    let target = read_link(&link).ok()?;
    parse_usb_port_from_link_target(&target).map(UsbPortPath::new)
}

/// Pull the USB topology prefix out of a `/sys/class/tty/<tty>/device`
/// symlink target. Modern kernels link `device` to
/// `.../<port>:1.<n>/ttyUSB<n>`, so the basename can be the tty itself
/// (no `:`) rather than the interface dir — scan from the end for the
/// first component matching the `<bus>-<port>[.port]*:1.<n>` shape.
fn parse_usb_port_from_link_target(target: &str) -> Option<&str> {
    target.split('/').rev().find_map(parse_usb_iface_component)
}

/// Match one path component against the USB interface-dir shape and
/// return the topology prefix. Rejects unrelated sysfs components that
/// happen to contain `:` — PCI addresses (`0000:00:14.0`) and class
/// directories — by requiring the iface side to start with `1.` and be
/// followed only by digits, and the port side to be `<digits>-<digits>
/// [.<digits>]*`.
fn parse_usb_iface_component(component: &str) -> Option<&str> {
    let (port, iface) = component.split_once(':')?;
    let iface_n = iface.strip_prefix("1.")?;
    if iface_n.is_empty() || !iface_n.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (bus, ports) = port.split_once('-')?;
    if bus.is_empty() || !bus.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if ports.is_empty()
        || !ports
            .split('.')
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    Some(port)
}

/// Read a sysfs file containing a 4-character hex word
/// (e.g. `"0e8d\n"`) into a `u16`. The file size is bounded by
/// `OFlags::NOFOLLOW` and a 64-byte read cap — sysfs scalar files
/// are at most a handful of bytes; anything larger is suspicious.
fn read_hex_u16(path: &str) -> Result<u16, Errno> {
    let s = read_to_string(path)?;
    let trimmed = s.trim();
    u16::from_str_radix(trimmed, 16).map_err(|_| Errno::ILSEQ)
}

/// `read_dir(path)` → owned UTF-8 names. Skips `.` and `..`.
/// Non-UTF-8 entries are dropped (sysfs names are ASCII in practice).
fn list_dir(path: &str) -> Result<Vec<String>, Errno> {
    let fd = rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let dir = Dir::read_from(fd.as_fd())?;
    let mut names = Vec::new();
    for entry in dir {
        let entry = entry?;
        let name = entry.file_name();
        let bytes = name.to_bytes();
        if bytes == b"." || bytes == b".." {
            continue;
        }
        if let Ok(s) = core::str::from_utf8(bytes) {
            names.push(s.to_string());
        }
    }
    Ok(names)
}

/// Read a small text file into a `String`. Errors out if the file
/// exceeds 64 bytes — sysfs scalars are 1–32 bytes; anything bigger
/// is either not what we think it is or actively hostile, and
/// silent truncation could yield a valid-looking but wrong hex parse.
fn read_to_string(path: &str) -> Result<String, Errno> {
    // `NOFOLLOW` matches the doc on `read_hex_u16` and keeps a
    // misdirected `detect_local_in` (pointed at something that isn't
    // a real sysfs root) from following an attacker-placed symlink.
    // Surfaces as `Errno::LOOP` to the caller, which already classifies
    // unexpected errnos as a `DetectionWarning`.
    let fd = rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
    )?;
    let mut out: Vec<u8> = Vec::with_capacity(64);
    let mut buf = [0u8; 64];
    loop {
        let mut iov = [IoSliceMut::new(&mut buf)];
        let n = match rustix::io::readv(fd.as_fd(), &mut iov) {
            Ok(0) => break,
            Ok(n) => n,
            Err(Errno::INTR) => continue,
            Err(e) => return Err(e),
        };
        out.extend_from_slice(&buf[..n]);
        if out.len() > 64 {
            // Refuse truncation: a malformed sysfs file (or a
            // misdirected open) is better surfaced as an error than
            // silently parsed.
            return Err(Errno::FBIG);
        }
    }
    String::from_utf8(out).map_err(|_| Errno::ILSEQ)
}

/// Read a symlink target into a `String`.
fn read_link(path: &str) -> Result<String, Errno> {
    let cwd = rustix::fs::CWD;
    let buf = rustix::fs::readlinkat(cwd, path, Vec::new())?;
    let bytes = buf.into_bytes();
    String::from_utf8(bytes).map_err(|_| Errno::ILSEQ)
}

/// Pick the lowest-numbered `ttyUSB<n>` from a directory listing.
/// `readdir` order is filesystem-dependent, so without this two
/// hosts with the same modem could resolve to different ttys.
fn lowest_tty_usb(entries: &[String]) -> Option<String> {
    entries
        .iter()
        .filter_map(|name| {
            let n: u32 = name.strip_prefix("ttyUSB")?.parse().ok()?;
            Some((n, name))
        })
        .min_by_key(|(n, _)| *n)
        .map(|(_, name)| name.clone())
}

/// Find the `ttyUSB*` child of an interface dir, deterministically.
///
/// `Ok(None)` means "interface dir read fine, no tty child" — the
/// modem may be in a not-yet-bound state. `Err(e)` means the read
/// itself failed; caller should surface it.
fn find_tty_child(iface_dir: &str) -> Result<Option<String>, Errno> {
    let entries = list_dir(iface_dir)?;
    if let Some(t) = lowest_tty_usb(&entries) {
        return Ok(Some(t));
    }
    if entries.iter().any(|n| n == "tty") {
        let nested = list_dir(&format!("{iface_dir}/tty"))?;
        return Ok(lowest_tty_usb(&nested));
    }
    Ok(None)
}

// ---- Wait-for-port resolution (used by `cellctl bringup`) ------------------

/// USB interface descriptor that exposes the FM350 AT-control CDC-ACM
/// endpoint. `0:1.6` = config 1, interface 6. Modem firmwares occasionally
/// shuffle these — if a different model lands here, this is the one knob
/// to revisit.
const FM350_AT_INTERFACE: &str = "1.6";

/// How long to wait for the modem to finish enumerating before giving up.
/// Matches the 60 s the shell script's `wait_for_usbport()` allows for —
/// rebooting a router right after a cold-boot of the modem, the kernel
/// can take 30+ s to walk the device.
pub const DEFAULT_WAIT: core::time::Duration = core::time::Duration::from_secs(60);

#[derive(Debug, Eq, PartialEq)]
pub enum ResolveError {
    /// `/sys/bus/usb/devices/<port>` doesn't exist within the wait
    /// budget — modem isn't enumerated. Surface as a separate kind so
    /// the bringup recipe can map this to `Skipped { UsbNotPresent }`
    /// rather than a hard `Failed`.
    UsbNotPresent { port: String },
    /// USB device is present but the AT-interface descriptor
    /// (`<port>:1.6/`) doesn't carry a `ttyUSB*` entry. Distinct from
    /// `UsbNotPresent` so an operator can tell whether the modem
    /// enumerated wrongly vs. didn't enumerate at all.
    NoTtyAtInterface { port: String, interface: String },
    /// Errno from a sysfs read. The directory existed but we couldn't
    /// open or list it.
    Sysfs { errno: i32, path: String },
}

impl ResolveError {
    pub fn message(&self) -> String {
        match self {
            ResolveError::UsbNotPresent { port } => {
                format!("usb port {port} not enumerated")
            }
            ResolveError::NoTtyAtInterface { port, interface } => {
                format!("no ttyUSB at {port}:{interface} (modem enumerated but AT TTY missing)")
            }
            ResolveError::Sysfs { errno, path } => {
                format!("sysfs read of {path} failed: errno {errno}")
            }
        }
    }
}

/// Wait up to `timeout` for `<port>` to appear, then resolve its AT TTY.
/// Returns the absolute device path (`/dev/ttyUSB12`).
pub fn resolve_at_tty(port: &str, timeout: core::time::Duration) -> Result<String, ResolveError> {
    // `as_nanos()` is u128; a > ~584-year Duration would silently truncate
    // a `as u64` cast and shorten the wait. Clamp so the deadline is
    // always at least as far out as the caller asked for.
    let timeout_ns = u64::try_from(timeout.as_nanos()).unwrap_or(u64::MAX);
    let deadline_ns = crate::platform::clock_now_ns().saturating_add(timeout_ns);
    wait_for_usb_port(port, deadline_ns)?;
    find_tty_for_interface(port, FM350_AT_INTERFACE, deadline_ns)
}

/// `wait_for_usbport()` from the shell script: poll `/sys/bus/usb/devices/<port>`
/// until the directory exists or the budget elapses. Returns immediately
/// on the first successful stat — busy-checks at 200 ms intervals.
fn wait_for_usb_port(port: &str, deadline_ns: u64) -> Result<(), ResolveError> {
    let path = format!("/sys/bus/usb/devices/{port}");
    loop {
        match fs::stat(path.as_str()) {
            Ok(_) => return Ok(()),
            Err(Errno::NOENT) => {}
            Err(e) => {
                return Err(ResolveError::Sysfs {
                    errno: e.raw_os_error(),
                    path,
                });
            }
        }
        if crate::platform::clock_now_ns() >= deadline_ns {
            return Err(ResolveError::UsbNotPresent {
                port: port.to_string(),
            });
        }
        nap_200ms();
    }
}

/// 200 ms nap. Same cadence as the shell's `sleep 0.2` (where it had GNU
/// sleep) — a USB enumeration takes hundreds of ms per step, so polling
/// faster doesn't help.
fn nap_200ms() {
    let _ = nolibc_rt::time::sleep(core::time::Duration::from_millis(200));
}

/// Open `<port>:<interface>/` and return the first entry whose name starts
/// with `ttyUSB`. Multiple-tty interfaces (CDC-ECM secondary) are not
/// expected on the FM350; the first match wins, matching the shell script.
///
/// During boot, `<port>` can appear in sysfs before its interface
/// subdirectory is populated — kernel walks the device descriptor in
/// stages. Treat `NOENT` on the interface dir as "not ready yet" and
/// retry against the same shared `deadline_ns` as the port-wait phase,
/// so a slow enumeration doesn't get misclassified as the permanent
/// `NoTtyAtInterface` failure.
fn find_tty_for_interface(
    port: &str,
    interface: &str,
    deadline_ns: u64,
) -> Result<String, ResolveError> {
    let dir_path = format!("/sys/bus/usb/devices/{port}:{interface}");
    let dir_fd = loop {
        match fs::open(
            dir_path.as_str(),
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => break fd,
            Err(Errno::NOENT) => {
                if crate::platform::clock_now_ns() >= deadline_ns {
                    return Err(ResolveError::NoTtyAtInterface {
                        port: port.to_string(),
                        interface: interface.to_string(),
                    });
                }
                nap_200ms();
            }
            Err(e) => {
                return Err(ResolveError::Sysfs {
                    errno: e.raw_os_error(),
                    path: dir_path,
                });
            }
        }
    };
    let iter = fs::Dir::read_from(dir_fd.as_fd()).map_err(|e| ResolveError::Sysfs {
        errno: e.raw_os_error(),
        path: dir_path.clone(),
    })?;
    for entry in iter {
        let entry = entry.map_err(|e| ResolveError::Sysfs {
            errno: e.raw_os_error(),
            path: dir_path.clone(),
        })?;
        // file_name() returns CStr; compare bytes directly.
        let name_bytes = entry.file_name().to_bytes();
        if name_bytes.starts_with(b"ttyUSB") {
            let name = core::str::from_utf8(name_bytes).map_err(|_| ResolveError::Sysfs {
                errno: 22, // EINVAL — non-utf8 sysfs name is genuinely unexpected
                path: dir_path.clone(),
            })?;
            return Ok(format!("/dev/{name}"));
        }
    }
    Err(ResolveError::NoTtyAtInterface {
        port: port.to_string(),
        interface: interface.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn unique_tmp(label: &str) -> String {
        // Two parallel `cargo test` runs must not collide on shared
        // tmp paths. PID + monotonic ns is enough for our needs.
        let pid = rustix::process::getpid().as_raw_nonzero().get();
        let ts = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
        format!(
            "/tmp/cellctl_test_{label}_{pid}_{}_{}",
            ts.tv_sec, ts.tv_nsec
        )
    }

    fn write_file(path: &str, body: &[u8]) {
        let fd = rustix::fs::open(
            path,
            OFlags::WRONLY | OFlags::CREATE | OFlags::TRUNC | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )
        .expect("create temp");
        rustix::io::write(fd.as_fd(), body).expect("write");
    }

    #[test]
    fn read_hex_u16_parses_lowercase_padded() {
        let path = unique_tmp("hex_u16");
        write_file(&path, b"0e8d\n");
        assert_eq!(read_hex_u16(&path).unwrap(), 0x0e8d);
        let _ = rustix::fs::unlink(&path);
    }

    #[test]
    fn read_hex_u16_rejects_garbage() {
        let path = unique_tmp("hex_u16_bad");
        write_file(&path, b"not-hex");
        assert!(matches!(read_hex_u16(&path), Err(Errno::ILSEQ)));
        let _ = rustix::fs::unlink(&path);
    }

    #[test]
    fn read_to_string_rejects_oversize() {
        let path = unique_tmp("oversize");
        let body = vec![b'x'; 4096];
        write_file(&path, &body);
        assert!(matches!(read_to_string(&path), Err(Errno::FBIG)));
        let _ = rustix::fs::unlink(&path);
    }

    #[test]
    fn dev_path_to_usb_port_handles_missing() {
        assert_eq!(
            dev_path_to_usb_port(&TtyDevPath::new("/dev/ttyUSB_does_not_exist_xyz")),
            None
        );
    }

    #[test]
    fn parse_usb_port_handles_modern_kernel_layout() {
        // Newer drivers expose the tty as a child of the interface
        // dir, so the symlink basename has no `:`.
        let target = "../../../devices/pci0000:00/.../usb1/1-1/1-1.2:1.6/ttyUSB2";
        assert_eq!(parse_usb_port_from_link_target(target), Some("1-1.2"));
    }

    #[test]
    fn parse_usb_port_handles_legacy_layout() {
        // Older drivers ended at the interface dir directly.
        let target = "../../../devices/pci0000:00/.../usb1/1-1/2-1.2:1.6";
        assert_eq!(parse_usb_port_from_link_target(target), Some("2-1.2"));
    }

    #[test]
    fn parse_usb_port_returns_none_when_no_iface_component() {
        assert_eq!(
            parse_usb_port_from_link_target("../../platform/serial0/serial0-0"),
            None
        );
    }

    #[test]
    fn parse_usb_port_rejects_pci_address_components() {
        // PCI addresses look like `0000:00:14.0` and would match a
        // bare `contains(':')` check. The interface-shape filter must
        // skip them and keep walking to the real USB iface.
        let target = "../../../devices/pci0000:00/0000:00:14.0/usb1/1-1/1-1.2:1.6/ttyUSB2";
        assert_eq!(parse_usb_port_from_link_target(target), Some("1-1.2"));
    }

    #[test]
    fn parse_usb_port_returns_none_for_pci_only_path() {
        // No USB iface anywhere — must return None, not pick a PCI
        // address as the "port".
        let target = "../../../devices/pci0000:00/0000:00:14.0";
        assert_eq!(parse_usb_port_from_link_target(target), None);
    }

    #[test]
    fn detect_local_in_missing_root_yields_warning() {
        let result = detect_local_in("/nonexistent/path/cellctl_test");
        assert!(result.found.is_empty());
        assert_eq!(result.warnings.len(), 1);
        assert_eq!(result.warnings[0].step, DetectionStep::ListDevicesRoot);
        assert!(!result.has_obscuring_errors());
    }

    #[test]
    fn detect_local_smoke() {
        // On any host where /sys/bus/usb/devices isn't an FM350 host,
        // detect_local should return without panicking; it may carry
        // either zero matches + zero warnings, or matches if the
        // host happens to have an FM350.
        let _ = detect_local();
    }

    #[test]
    fn nonexistent_port_returns_usb_not_present() {
        let err = resolve_at_tty("9-99.99.99", core::time::Duration::from_millis(50)).unwrap_err();
        assert!(matches!(err, ResolveError::UsbNotPresent { .. }));
    }

    #[test]
    fn resolve_error_message_includes_port() {
        let err = ResolveError::UsbNotPresent {
            port: "2-1.1".into(),
        };
        assert!(err.message().contains("2-1.1"));
    }
}
