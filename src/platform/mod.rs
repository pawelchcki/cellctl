//! Linux glue (rustix-based, per the base plan).
//!
//! Real implementations live behind the `linux` cfg gate; the trait surface
//! here is the contract the engine codes against. Until the rustix wiring
//! lands, the bodies are stubs that compile under `#![no_std]` and let the
//! observe layer be tested end-to-end.

pub mod io;
pub mod netdev_resolve;
pub mod netifd_ubus;
pub mod signal;
pub mod tty;
pub mod unix_sock;
pub mod usb_resolve;

/// Monotonic nanosecond clock used by the observe macros for `ts_ns`.
/// `rustix::time::clock_gettime` goes straight to the kernel vDSO on
/// linux-{gnu,musl,none} so we don't need a libc symbol for this.
pub fn clock_now_ns() -> u64 {
    let ts = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    (ts.tv_sec as u64)
        .wrapping_mul(1_000_000_000)
        .wrapping_add(ts.tv_nsec as u64)
}

/// Wall-clock milliseconds since the Unix epoch. Use this for record
/// timestamps that need to compare against on-disk wall times — the
/// monotonic clock above is uptime-relative and would serialize as a
/// nonsensical 1970-ish value.
pub fn clock_now_unix_ms() -> u64 {
    let ts = rustix::time::clock_gettime(rustix::time::ClockId::Realtime);
    (ts.tv_sec as u64)
        .wrapping_mul(1_000)
        .wrapping_add((ts.tv_nsec as u64) / 1_000_000)
}
