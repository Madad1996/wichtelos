//! Freestanding C string/memory helpers that core/std expect from the C
//! runtime (`strlen`), plus a couple of compiler-intrinsic fallbacks.
//!
//! The `memcpy`/`memmove`/`memset`/`memcmp` intrinsics come from
//! `compiler_builtins` (built with the `mem` feature by
//! `scripts/build-std.sh`); `strlen` is not part of compiler_builtins and is
//! therefore provided here. The symbols are only linked when nothing else
//! (e.g. a libc) defines them.

/// `strlen(3)`: length of the NUL-terminated string at `s`.
///
/// # Safety
/// `s` must point to a NUL-terminated byte string.
#[no_mangle]
pub unsafe extern "C" fn strlen(s: *const u8) -> usize {
    let mut len = 0;
    // SAFETY: caller guarantees a NUL-terminated string.
    unsafe {
        while *s.add(len) != 0 {
            len += 1;
        }
    }
    len
}
