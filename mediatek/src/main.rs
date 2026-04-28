#![no_std]
#![no_main]

extern crate alloc;

use mediatek::cli;

// `aarch64-unknown-linux-none` doesn't link libc crt objects — there's
// no `__libc_start_main` to enter. `origin` provides `_start` instead.
#[no_mangle]
unsafe extern "C" fn origin_main(
    argc: usize,
    argv: *mut *mut u8,
    _envp: *mut *mut u8,
) -> core::ffi::c_int {
    unsafe { cli::run(argc as isize, argv as *const *const u8) as core::ffi::c_int }
}
