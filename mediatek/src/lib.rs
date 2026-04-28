#![no_std]

//! `mediatek` — read-only port of bkerler/mtkclient.
//!
//! Identifies a MediaTek SoC sitting in BROM mode (FM350 modem in
//! particular) and reads memory / BROM. No DA upload, no writes, no SLA.

extern crate alloc;

// `#[global_allocator]` and `#[panic_handler]` come from the
// workspace-shared `nolibc-rt` crate; the linkage is via the
// `mediatek` bin pulling `nolibc-rt` as a dependency.
pub mod argparse;

pub mod brom;
pub mod transport;

#[cfg(feature = "bin")]
pub mod cli;
