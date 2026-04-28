//! Shared runtime helpers for the workspace's no-libc bin builds
//! (`aarch64-unknown-linux-none`, `cargo build-cellctl` /
//! `cargo build-mediatek`).
//!
//! Provides exactly the four things that were previously copy-pasted
//! between cellctl and mediatek:
//!
//! 1. The global allocator — `rustix_dlmalloc::GlobalDlmalloc`, a
//!    dlmalloc port backed by `rustix`'s mmap syscalls. Wrapped in a
//!    `rustix-futex-sync` mutex via the `global` feature so future
//!    exporter threads can share the heap.
//! 2. The panic handler — exits via `origin::program::exit(102)` so a
//!    panic stands out from a normal subcommand error (1) in shell.
//! 3. Stdout/Stderr `fmt::Write` impls plus a partial-write loop that
//!    handles `EINTR` and `EPIPE`. EPIPE on stdout latches a flag so
//!    pipelines like `cellctl at +CSQ | head` don't keep churning
//!    after the consumer is gone.
//! 4. `println!` / `eprintln!` macros that write to those fds with
//!    full `format_args!` support.
//!
//! Everything is cfg-gated to the no-libc cross-build (linux-none, the
//! pair `target_os = "linux"` + `target_env = ""`) so on host builds
//! (clippy, dev, tests) this crate is essentially empty and the bin's
//! own allocator/panic path takes over. macOS host also has
//! `target_env = ""`, hence the explicit `target_os = "linux"` co-gate.

#![no_std]

extern crate alloc;

#[cfg(all(target_env = "", target_os = "linux"))]
mod linux_none {
    /// Global allocator. Cfg-gated to the linux-none cross-build so
    /// multiple bins in the workspace can each pick up exactly one
    /// `#[global_allocator]` without collision (a host bin defines its
    /// own libc-backed allocator separately).
    #[global_allocator]
    static ALLOCATOR: rustix_dlmalloc::GlobalDlmalloc = rustix_dlmalloc::GlobalDlmalloc;

    /// Sole panic handler for any bin in the workspace targeting
    /// `aarch64-unknown-linux-none`. Distinct exit code (102) so a
    /// panic is distinguishable in shell from a routine non-zero
    /// subcommand exit.
    #[panic_handler]
    fn panic(_: &core::panic::PanicInfo) -> ! {
        origin::program::exit(102)
    }
}

pub mod io;
pub mod net;
pub mod time;

#[cfg(target_os = "linux")]
pub mod process;

/// Print to stdout, line-terminated, with `format_args!` support.
///
/// Writes go directly to the stdout fd via `rustix::io::write` with a
/// partial-write retry loop. EPIPE latches a global flag so subsequent
/// calls become no-ops — see `io::stdout_broken`.
#[macro_export]
macro_rules! println {
    ($($arg:tt)*) => {{
        use ::core::fmt::Write as _;
        let _ = ::core::writeln!($crate::io::Stdout, $($arg)*);
    }};
}

/// Print to stderr, line-terminated, with `format_args!` support.
#[macro_export]
macro_rules! eprintln {
    ($($arg:tt)*) => {{
        use ::core::fmt::Write as _;
        let _ = ::core::writeln!($crate::io::Stderr, $($arg)*);
    }};
}
