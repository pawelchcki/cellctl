//! Linux usbfs bulk transport.
//!
//! Walks `/dev/bus/usb/<bus>/<dev>`, matches VID:PID against the table in
//! `enumerate.rs`, opens the device file with `O_RDWR`, detaches any kernel
//! driver bound to interface 0, claims the interface, and parses the config
//! descriptor (returned by reading the device file from offset 0) to find
//! the first bulk-IN/OUT endpoint pair.
//!
//! Bulk transfers go through synchronous `USBDEVFS_BULK` ioctls. URB
//! submit/reap would be needed for async or zero-copy; for a CLI doing
//! kilobytes of BROM reads, the sync path is enough and a fraction of the
//! code.

use super::descriptors::{parse_endpoints as parse_endpoints_raw, DescError};
use super::enumerate::is_known;
use super::{
    Transport, CDC_CONTROL_LINE_STATE_VALUE, CDC_LINE_CODING_921600, CDC_LINE_CODING_9600,
};
use alloc::string::String;
use alloc::vec::Vec;
use core::ffi::{c_int, c_uint, c_void};
use linux_raw_sys::ioctl::{
    USBDEVFS_BULK, USBDEVFS_CLAIMINTERFACE, USBDEVFS_CONTROL, USBDEVFS_DISCONNECT, USBDEVFS_IOCTL,
    USBDEVFS_RELEASEINTERFACE, USBDEVFS_SETCONFIGURATION,
};
use rustix::fd::OwnedFd;
use rustix::fs::{open, Dir, Mode, OFlags};
use rustix::io::Errno;
use rustix::ioctl::{self, Ioctl, IoctlOutput, Opcode, Setter, Updater};

// Wire structs the kernel reads/writes for the ioctls we issue. Layouts
// match `<linux/usbdevice_fs.h>` exactly.

#[repr(C)]
struct UsbdevfsBulktransfer {
    ep: c_uint,
    len: c_uint,
    timeout: c_uint, // ms
    // `repr(C)` auto-aligns `data`: offset 16 (LP64) / 12 (ILP32),
    // matching `<linux/usbdevice_fs.h>`.
    data: *mut c_void,
}

#[repr(C)]
struct UsbdevfsIoctl {
    ifno: c_int,
    ioctl_code: c_int,
    data: *mut c_void,
}

#[repr(C)]
struct UsbdevfsCtrltransfer {
    request_type: u8,
    request: u8,
    value: u16,
    index: u16,
    length: u16,
    timeout: u32, // ms
    data: *mut c_void,
}

/// Custom `Ioctl` for `USBDEVFS_BULK`. The standard `Updater` returns
/// `()`; here we want the actual byte count the kernel transferred,
/// which it returns as the syscall's positive return value.
struct BulkXfer<'a>(&'a mut UsbdevfsBulktransfer);

unsafe impl<'a> Ioctl for BulkXfer<'a> {
    type Output = u32;
    const IS_MUTATING: bool = true;
    fn opcode(&self) -> Opcode {
        USBDEVFS_BULK as Opcode
    }
    fn as_ptr(&mut self) -> *mut c_void {
        (self.0 as *mut UsbdevfsBulktransfer).cast()
    }
    unsafe fn output_from_ptr(
        out: IoctlOutput,
        _: *mut c_void,
    ) -> rustix::io::Result<Self::Output> {
        Ok(out as u32)
    }
}

#[derive(Debug)]
pub enum UsbError {
    NotFound,
    Open(rustix::io::Errno),
    Read(rustix::io::Errno),
    Ioctl {
        what: &'static str,
        errno: i32,
    },
    BadDescriptor,
    NoBulkEndpoints,
    Timeout,
    /// Endpoint stalled (kernel returned EPIPE on `USBDEVFS_BULK`). Signals
    /// the device wedged the pipe; recovery is a fresh open, not a retry.
    Stalled {
        what: &'static str,
    },
    /// Device disappeared mid-transfer (ENODEV).
    Disconnected {
        what: &'static str,
    },
    ShortTransfer {
        wanted: usize,
        got: usize,
    },
    PathTooLong,
}

/// Resolved match: which bus/device path, plus the parsed config layout.
///
/// `interface` is the interface that actually owns the bulk endpoints —
/// for a CDC ACM device that's the data interface (typically 1), not the
/// communications interface (0). `num_interfaces` lets `open()` detach
/// the kernel driver from every interface on the device, since
/// `cdc_acm` claims both halves.
#[derive(Debug, Clone)]
pub struct Match {
    pub path: String, // /dev/bus/usb/<bus>/<dev>
    pub vid: u16,
    pub pid: u16,
    pub interface: u8,
    pub num_interfaces: u8,
    pub ep_in: u8,
    pub ep_out: u8,
    pub max_packet: u16,
}

/// Open the highest-priority MediaTek BROM device currently attached. One
/// shot, no internal retry — the bump allocator can't free, so spinning
/// here would exhaust the 256 KB heap. Outer wait/retry policy lives in
/// `cli::subcommands::with_retry`.
pub fn open_first(timeout_ms: u32) -> Result<UsbfsBulk, UsbError> {
    let m = find_first()?;
    UsbfsBulk::open(&m, timeout_ms)
}

/// Open a specific `bus:dev` path, no enumeration. Trusts the caller's
/// device choice — does not check VID:PID against `KNOWN_IDS`.
pub fn open_address(bus: u16, dev: u16, timeout_ms: u32) -> Result<UsbfsBulk, UsbError> {
    use core::fmt::Write;
    let mut path = heapless::String::<48>::new();
    write!(&mut path, "/dev/bus/usb/{:03}/{:03}", bus, dev).map_err(|_| UsbError::PathTooLong)?;
    let m = probe_path(path.as_str())?.ok_or(UsbError::NotFound)?;
    UsbfsBulk::open(&m, timeout_ms)
}

/// Open the first device matching exactly `vid:pid`, ignoring the
/// `KNOWN_IDS` priority table. For users overriding the auto-detect via
/// `--vid`/`--pid`.
pub fn open_vid_pid(vid: u16, pid: u16, timeout_ms: u32) -> Result<UsbfsBulk, UsbError> {
    let m = walk_sysfs(|v, p| if v == vid && p == pid { Some(0) } else { None })?;
    UsbfsBulk::open(&m, timeout_ms)
}

pub fn find_first() -> Result<Match, UsbError> {
    walk_sysfs(is_known)
}

/// Walk `/sys/bus/usb/devices/` and return the highest-priority device
/// (lowest priority number) for which `accept(vid, pid)` returns
/// `Some(prio)`. Sysfs reads are ~10 µs cache hits; usbfs descriptor
/// reads on an active LTE modem cost ~160 ms (the device responds with
/// a fresh USB GET_DESCRIPTOR control transfer), so the sysfs prefilter
/// is what keeps the retry loop tight. Returns `UsbError::NotFound` if
/// no device matches.
fn walk_sysfs(accept: impl Fn(u16, u16) -> Option<u8>) -> Result<Match, UsbError> {
    use core::fmt::Write;

    let mut best: Option<(u8, Match)> = None;
    for entry in list_dir("/sys/bus/usb/devices")? {
        let name = entry.as_str();
        // `usbN` are root hubs (irrelevant), and entries containing `:` are
        // interface views (e.g. `2-1.2:1.0`); only port-path entries
        // (`1-1.2`, `2-1`) describe a USB device with idVendor/idProduct.
        if name.starts_with("usb") || name.contains(':') {
            continue;
        }
        let mut sys = heapless::String::<128>::new();
        write!(&mut sys, "/sys/bus/usb/devices/{}/idVendor", name)
            .map_err(|_| UsbError::PathTooLong)?;
        let vid = match read_hex_u16_attr(sys.as_str()) {
            Some(v) => v,
            None => continue,
        };
        sys.clear();
        write!(&mut sys, "/sys/bus/usb/devices/{}/idProduct", name)
            .map_err(|_| UsbError::PathTooLong)?;
        let pid = match read_hex_u16_attr(sys.as_str()) {
            Some(v) => v,
            None => continue,
        };
        let prio = match accept(vid, pid) {
            Some(p) => p,
            None => continue,
        };
        if let Some((p, _)) = &best {
            if prio >= *p {
                continue;
            }
        }
        sys.clear();
        write!(&mut sys, "/sys/bus/usb/devices/{}/busnum", name)
            .map_err(|_| UsbError::PathTooLong)?;
        let bus = match read_decimal_attr(sys.as_str()) {
            Some(b) => b,
            None => continue,
        };
        sys.clear();
        write!(&mut sys, "/sys/bus/usb/devices/{}/devnum", name)
            .map_err(|_| UsbError::PathTooLong)?;
        let dev = match read_decimal_attr(sys.as_str()) {
            Some(d) => d,
            None => continue,
        };
        let mut dev_path = heapless::String::<48>::new();
        write!(&mut dev_path, "/dev/bus/usb/{:03}/{:03}", bus, dev)
            .map_err(|_| UsbError::PathTooLong)?;
        if let Some(m) = probe_path(dev_path.as_str())? {
            best = Some((prio, m));
            if prio == 0 {
                return Ok(best.unwrap().1);
            }
        }
    }
    best.map(|(_, m)| m).ok_or(UsbError::NotFound)
}

/// Read a small sysfs attribute file into a stack buffer and parse as
/// 4-digit hex (the format `idVendor` and `idProduct` use). Returns `None`
/// on missing file, short read, or parse failure — all benign for a probe.
fn read_hex_u16_attr(path: &str) -> Option<u16> {
    use rustix::io::read;
    let fd = open(path, OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty()).ok()?;
    let mut buf = [0u8; 16];
    let n = read(&fd, &mut buf).ok()?;
    let s = core::str::from_utf8(&buf[..n]).ok()?.trim();
    u16::from_str_radix(s, 16).ok()
}

/// Same shape as [`read_hex_u16_attr`] but for decimal-formatted attrs
/// (`busnum`, `devnum`).
fn read_decimal_attr(path: &str) -> Option<u16> {
    use rustix::io::read;
    let fd = open(path, OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty()).ok()?;
    let mut buf = [0u8; 16];
    let n = read(&fd, &mut buf).ok()?;
    let s = core::str::from_utf8(&buf[..n]).ok()?.trim();
    s.parse::<u16>().ok()
}

fn list_dir(path: &str) -> Result<Vec<heapless::String<16>>, UsbError> {
    let fd = open(
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(UsbError::Open)?;
    let dir = Dir::read_from(&fd).map_err(UsbError::Open)?;
    let mut out = Vec::new();
    for entry in dir {
        let entry = entry.map_err(UsbError::Read)?;
        let name = entry.file_name().to_bytes();
        if name == b"." || name == b".." {
            continue;
        }
        let mut s = heapless::String::<16>::new();
        for &b in name {
            if s.push(b as char).is_err() {
                return Err(UsbError::PathTooLong);
            }
        }
        out.push(s);
    }
    Ok(out)
}

fn probe_path(path: &str) -> Result<Option<Match>, UsbError> {
    use rustix::io::read;

    let fd = match open(path, OFlags::RDWR | OFlags::CLOEXEC, Mode::empty()) {
        Ok(f) => f,
        // device may have been unplugged or be permission-locked
        Err(_) => return Ok(None),
    };

    // If the kernel skipped SET_CONFIGURATION (e.g. drivers_autoprobe=0,
    // which we use to keep cdc_acm off the FM350 BROM), the read below will
    // return only the 18-byte device descriptor — no config block, no way
    // to find endpoints. Send SET_CONFIGURATION(1) ourselves first; on a
    // device that's already configured this is a cheap no-op.
    unsafe {
        let set_cfg = Setter::<{ USBDEVFS_SETCONFIGURATION as Opcode }, c_uint>::new(1);
        let _ = ioctl::ioctl(&fd, set_cfg);
    }

    // Pull descriptors. usbfs returns: device descriptor (18) + first
    // configuration descriptor block, contiguously.
    let mut buf = [0u8; 1024];
    let mut total = 0;
    loop {
        match read(&fd, &mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => {
                total += n;
                if total == buf.len() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let raw = &buf[..total];
    if raw.len() < 18 || raw[1] != 0x01 {
        return Ok(None);
    }
    let vid = u16::from_le_bytes([raw[8], raw[9]]);
    let pid = u16::from_le_bytes([raw[10], raw[11]]);

    // VID:PID admission is the caller's job — `walk_sysfs` already
    // filtered via sysfs, and `open_address` deliberately trusts an
    // explicit `--device BUS:DEV`. Reading the descriptor here is just
    // to discover endpoints and confirm the device is configured.
    let (iface, num_interfaces, ep_in, ep_out, max_packet) = parse_endpoints(&raw[18..])?;

    let mut s = String::new();
    s.push_str(path);
    Ok(Some(Match {
        path: s,
        vid,
        pid,
        interface: iface,
        num_interfaces,
        ep_in,
        ep_out,
        max_packet,
    }))
}

fn parse_endpoints(buf: &[u8]) -> Result<(u8, u8, u8, u8, u16), UsbError> {
    parse_endpoints_raw(buf).map_err(|e| match e {
        DescError::Bad => UsbError::BadDescriptor,
        DescError::NoBulk => UsbError::NoBulkEndpoints,
    })
}

/// Issue a USB control transfer via `USBDEVFS_CONTROL`. Used for the
/// CDC-ACM open dance (SET_LINE_CODING, SET_CONTROL_LINE_STATE) the FM350
/// preloader requires before its bulk endpoint will speak the BROM
/// handshake. Errors are returned for caller logging — the open path
/// generally treats failures as best-effort since the alternative of
/// aborting open on a transient control stall would lose the BROM window.
fn ctrl_xfer(
    fd: &OwnedFd,
    request_type: u8,
    request: u8,
    value: u16,
    index: u16,
    data: &mut [u8],
) -> Result<(), Errno> {
    let mut t = UsbdevfsCtrltransfer {
        request_type,
        request,
        value,
        index,
        length: data.len() as u16,
        timeout: 1_000,
        data: if data.is_empty() {
            core::ptr::null_mut()
        } else {
            data.as_mut_ptr().cast()
        },
    };
    // SAFETY: opcode is USBDEVFS_CONTROL; `t` and any backing `data` slice
    // outlive this call.
    unsafe {
        ioctl::ioctl(
            fd,
            Updater::<{ USBDEVFS_CONTROL as Opcode }, UsbdevfsCtrltransfer>::new(&mut t),
        )
    }
}

pub struct UsbfsBulk {
    fd: OwnedFd,
    interface: u32,
    ep_in: u8,
    ep_out: u8,
    timeout_ms: u32,
}

impl UsbfsBulk {
    pub fn open(m: &Match, timeout_ms: u32) -> Result<Self, UsbError> {
        let fd = open(
            m.path.as_str(),
            OFlags::RDWR | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(UsbError::Open)?;
        let interface = m.interface as u32;

        // Force the device into configuration 1 ourselves. With
        // `drivers_autoprobe=0` (used to keep cdc_acm off the FM350 BROM),
        // the kernel skips SET_CONFIGURATION on enumeration, so the device
        // sits at config 0 with no interfaces; CLAIMINTERFACE then returns
        // ENOENT. Issuing SET_CONFIGURATION from inside our own open()
        // call is what mtkclient does (via libusb) and the BROM tolerates
        // it. Ignored if it fails — kernel may already have config 1 set.
        unsafe {
            let set_cfg = Setter::<{ USBDEVFS_SETCONFIGURATION as Opcode }, c_uint>::new(1);
            let _ = ioctl::ioctl(&fd, set_cfg);
        }

        // Best-effort kernel driver detach for every interface on the
        // device. cdc_acm claims both halves of a CDC ACM device (comms +
        // data); if we only detach the one we'll claim, the other stays
        // bound and the kernel keeps moving bytes on the bus, racing our
        // bulk transfers. Errors are ignored — common case is "no driver
        // attached" (ENODATA / ENOENT).
        for ifno in 0..m.num_interfaces {
            let mut cmd = UsbdevfsIoctl {
                ifno: ifno as c_int,
                ioctl_code: USBDEVFS_DISCONNECT as c_int,
                data: core::ptr::null_mut(),
            };
            // SAFETY: cmd is a valid `UsbdevfsIoctl` for the duration
            // of the call; opcode is the kernel-defined USBDEVFS_IOCTL.
            unsafe {
                let _ = ioctl::ioctl(
                    &fd,
                    Updater::<{ USBDEVFS_IOCTL as Opcode }, UsbdevfsIoctl>::new(&mut cmd),
                );
            }
        }

        // SAFETY: opcode is USBDEVFS_CLAIMINTERFACE; payload is a u32.
        unsafe {
            let claim = Setter::<{ USBDEVFS_CLAIMINTERFACE as Opcode }, c_uint>::new(interface);
            ioctl::ioctl(&fd, claim).map_err(|e| UsbError::Ioctl {
                what: "claim",
                errno: e.raw_os_error(),
            })?;
        }

        // CDC-ACM open dance + READY-banner drain. The FM350 preloader
        // (`0e8d:2000`) won't echo the BROM handshake byte until the host
        // has sent SET_LINE_CODING + SET_CONTROL_LINE_STATE on the comms
        // interface AND drained the unsolicited "READY" string the
        // preloader streams on bulk IN. Without this, the first 0xa0 we
        // write blocks behind the stalled banner and the kernel returns
        // EPROTO on the read. mtkclient does the same dance via libusb;
        // the captured ordering is asserted in
        // `tests/fixtures/usb/brom-gettargetconfig.usbmon`. The comms
        // interface sits one slot below the bulk-data interface in
        // standard CDC-ACM layout; on a raw BROM device (`0e8d:0003`)
        // there is no separate comms interface, so the class requests
        // are no-ops the BROM ignores.
        let comms_iface: u16 = (m.interface as u16).saturating_sub(1);

        // SET_LINE_CODING (CDC class request 0x20) — 9600 8N1
        let mut lc_9600 = CDC_LINE_CODING_9600;
        let _ = ctrl_xfer(&fd, 0x21, 0x20, 0, comms_iface, &mut lc_9600);
        // SET_LINE_CODING — 921600 8N1
        let mut lc_921600 = CDC_LINE_CODING_921600;
        let _ = ctrl_xfer(&fd, 0x21, 0x20, 0, comms_iface, &mut lc_921600);
        // SET_CONTROL_LINE_STATE (CDC class request 0x22) — DTR=0, RTS=1
        let _ = ctrl_xfer(
            &fd,
            0x21,
            0x22,
            CDC_CONTROL_LINE_STATE_VALUE,
            comms_iface,
            &mut [],
        );

        // Drain banner. Timeout is short — on a BROM (`0e8d:0003`) device
        // there's nothing to drain; on preloader (`0e8d:2000`) we expect
        // up to ~5 bytes of "READY".
        let mut drain = [0u8; 64];
        for _ in 0..3 {
            let mut t = UsbdevfsBulktransfer {
                ep: m.ep_in as c_uint,
                len: drain.len() as c_uint,
                timeout: 100,
                data: drain.as_mut_ptr().cast(),
            };
            // SAFETY: `t` and `drain` outlive this single ioctl call.
            let r = unsafe { ioctl::ioctl(&fd, BulkXfer(&mut t)) };
            match r {
                Ok(0) => break,
                Ok(_) => continue,
                Err(_) => break,
            }
        }

        Ok(Self {
            fd,
            interface,
            ep_in: m.ep_in,
            ep_out: m.ep_out,
            timeout_ms,
        })
    }

    fn bulk(
        &mut self,
        ep: u8,
        data: *mut u8,
        len: usize,
        what: &'static str,
    ) -> Result<usize, UsbError> {
        let mut t = UsbdevfsBulktransfer {
            ep: ep as c_uint,
            len: len as c_uint,
            timeout: self.timeout_ms,
            data: data.cast(),
        };
        // SAFETY: t is a valid USBDEVFS_BULK request bound to the open fd.
        let n = unsafe {
            ioctl::ioctl(&self.fd, BulkXfer(&mut t)).map_err(|e| match e {
                Errno::TIMEDOUT => UsbError::Timeout,
                Errno::PIPE => UsbError::Stalled { what },
                Errno::NODEV => UsbError::Disconnected { what },
                other => UsbError::Ioctl {
                    what,
                    errno: other.raw_os_error(),
                },
            })?
        };
        Ok(n as usize)
    }
}

impl Transport for UsbfsBulk {
    type Error = UsbError;

    fn read_exact(&mut self, buf: &mut [u8]) -> Result<(), Self::Error> {
        let mut off = 0;
        while off < buf.len() {
            let n = self.bulk(
                self.ep_in,
                buf[off..].as_mut_ptr(),
                buf.len() - off,
                "bulk-read",
            )?;
            if n == 0 {
                return Err(UsbError::ShortTransfer {
                    wanted: buf.len(),
                    got: off,
                });
            }
            off += n;
        }
        Ok(())
    }

    fn write_all(&mut self, buf: &[u8]) -> Result<(), Self::Error> {
        let mut off = 0;
        while off < buf.len() {
            let n = self.bulk(
                self.ep_out,
                buf[off..].as_ptr() as *mut u8,
                buf.len() - off,
                "bulk-write",
            )?;
            if n == 0 {
                return Err(UsbError::ShortTransfer {
                    wanted: buf.len(),
                    got: off,
                });
            }
            off += n;
        }
        Ok(())
    }
}

impl Drop for UsbfsBulk {
    fn drop(&mut self) {
        // SAFETY: fd still open; opcode is USBDEVFS_RELEASEINTERFACE.
        unsafe {
            let release =
                Setter::<{ USBDEVFS_RELEASEINTERFACE as Opcode }, c_uint>::new(self.interface);
            let _ = ioctl::ioctl(&self.fd, release);
        }
    }
}
