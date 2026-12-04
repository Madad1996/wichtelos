//! One-time runtime initialisation shared by all rkos `std` binaries.

/// Called once by `std::rt::lang_start` before `main`.
///
/// `argc`/`argv` come from the initial EL0 stack (Linux layout: `SP` points at
/// `argc`, followed by the `argv` pointer array). `envp` starts right after
/// the `argv` NULL terminator. `sigpipe` is ignored: rkos has no POSIX
/// signals.
///
/// # Safety
/// Must be called exactly once, before any other PAL function, with a valid
/// initial stack.
pub unsafe fn init(argc: isize, argv: *const *const u8, _sigpipe: u8) {
    // SAFETY: the caller passes the kernel-provided initial stack.
    unsafe {
        crate::sys::args::init(argc, argv);
    }
    crate::sys::pal::rkos::env::init(argc, argv);
}

/// Called once during runtime cleanup (`std::rt::lang_start`).
///
/// rkos has no stdio buffers, so there is nothing to flush.
pub unsafe fn cleanup() {}

/// Hard process abort (panic=abort, double panic, runtime fatal errors).
pub fn abort_internal() -> ! {
    crate::sys::pal::rkos::os::abort()
}

/// `Err(Unsupported)` helper used by std's `unsupported` fallbacks.
pub fn unsupported<T>() -> crate::io::Result<T> {
    Err(unsupported_err())
}

/// The canonical "not supported on this platform" error.
pub fn unsupported_err() -> crate::io::Error {
    crate::io::Error::UNSUPPORTED_PLATFORM
}
