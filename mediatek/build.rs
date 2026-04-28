//! Tactical libc linkage policy for the `aarch64-unknown-linux-none` bin.
//!
//! The `linux-none` target intentionally has NO automatic libc — every
//! libc symbol that lands in the binary is a deliberate decision made
//! HERE. The audit on each candidate symbol:
//!
//! - `malloc`/`free` — REJECTED. musl's allocator needs TLS + lock init
//!   that only happens inside `__libc_start_main`. Without the crt we
//!   don't run `__libc_start_main`, and a fresh `malloc` segfaults
//!   (verified empirically). Replaced by `rustix-dlmalloc` (mmap-backed,
//!   `rustix-futex-sync` lock).
//! - `__errno_location` — REJECTED. Returns `&TLS_errno`; same TLS-init
//!   problem. Avoided by routing every syscall through `rustix`, which
//!   returns `Result<T, rustix::io::Errno>` directly with no errno-TLS
//!   access.
//! - `ioctl` — REJECTED. `rustix::ioctl::ioctl` against `linux-raw-sys`
//!   constants is a clean no-libc replacement; we don't reach for the
//!   libc symbol.
//! - `abort` — REJECTED. `origin::program::exit(102)` in the panic
//!   handler does the same thing without involving libc.
//!
//! Net result: the linux-none bin currently links zero libc symbols.
//! This script is kept as the policy record — if a future contributor
//! wants to pull in a libc symbol, this is where they document the
//! decision and emit the link directives.
//!
//! On non-linux-none targets (e.g. the gnu host build) libc is linked
//! the standard way; this script is inert there.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    // No libc symbols currently approved for linkage. See module doc.
}
