#![no_std]
#![no_main]

extern crate alloc;

// Pulling in the lib crate registers the global allocator and panic
// handler from `cellctl::allocator` (referenced via static
// `#[global_allocator]`); the `use` is only for `cli::run`.
use cellctl::cli;

// On `aarch64-unknown-linux-none` (`cargo build-bin`) there's no libc
// crt and so no `__libc_start_main` to enter. `origin` provides the
// `_start` shim and calls back into Rust through this `origin_main`
// signature. The `target_os = "linux"` co-gate keeps macOS host builds
// (which also have `target_env = ""`) on the libc-crt path below.
#[cfg(all(target_env = "", target_os = "linux"))]
#[no_mangle]
unsafe extern "C" fn origin_main(
    argc: usize,
    argv: *mut *mut u8,
    _envp: *mut *mut u8,
) -> core::ffi::c_int {
    // SAFETY: argc/argv come from the kernel via `origin`'s `_start`
    // and conform to the documented contract on `cli::run`.
    unsafe { cli::run(argc as isize, argv as *const *const u8) as core::ffi::c_int }
}

// Host build path: libc's crt calls our `main(argc, argv)` directly.
// Used by `cargo build` and the pre-commit `cargo clippy --features bin
// --bins` hook so dev iteration doesn't require nightly + linux-none.
//
// The C ABI is `int main(int argc, char **argv)`; we mirror that with
// `c_int` so the upper register bits aren't sign-/zero-extension-undefined
// on 64-bit targets where `int` is 32 bits but `isize` is 64.
#[cfg(not(all(target_env = "", target_os = "linux")))]
#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[no_mangle]
pub extern "C" fn main(argc: core::ffi::c_int, argv: *const *const u8) -> core::ffi::c_int {
    // SAFETY: argc/argv come from the libc start-up shim and conform to
    // the documented contract on `cli::run`.
    unsafe { cli::run(argc as isize, argv) as core::ffi::c_int }
}
