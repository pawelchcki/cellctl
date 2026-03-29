//! Host-only allocator + panic handler for `cargo build` (libc-using
//! targets). The linux-none cross-build (`cargo build-cellctl`) gets
//! its allocator + panic handler from `nolibc-rt`; both bins in the
//! workspace share that code path.
//!
//! Integration tests build the lib with `--features testing` (no
//! `bin`) and inherit std's panic impl, so this module is silent.

#[cfg(all(feature = "bin", not(target_env = "")))]
mod bin_only {
    use libc_alloc::LibcAlloc;

    #[global_allocator]
    static ALLOCATOR: LibcAlloc = LibcAlloc;

    #[link(name = "c")]
    extern "C" {}

    #[panic_handler]
    fn panic(_info: &core::panic::PanicInfo) -> ! {
        // SAFETY: `abort` is always safe to call.
        unsafe {
            extern "C" {
                fn abort() -> !;
            }
            abort()
        }
    }

    // Stable's prebuilt `liballoc` is compiled with unwinding support
    // and references these symbols even under `panic = "abort"`.
    // Stub them; the bodies never actually run because we abort.
    #[no_mangle]
    pub extern "C" fn rust_eh_personality() {}
    // `_Unwind_Resume` is canonically `_Unwind_Resume(struct _Unwind_Exception*)`.
    // Even under `panic = "abort"` (so this body never runs), match the
    // C ABI signature so LTO/unexpected unwinding don't pass garbage
    // through the unused argument register.
    #[no_mangle]
    pub extern "C" fn _Unwind_Resume(_exception: *mut core::ffi::c_void) -> ! {
        unsafe {
            extern "C" {
                fn abort() -> !;
            }
            abort()
        }
    }
}
