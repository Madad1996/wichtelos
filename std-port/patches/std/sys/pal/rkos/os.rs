//! Process/system primitives: `exit`, ids and `uname`.
//!
//! `std::process::exit` is routed here from `sys/exit.rs`; `abort` terminates
//! the whole process group with status 134 (`SIGABRT` convention) so the
//! launcher can report a crashed app.

use crate::ffi::CStr;
use crate::io;

/// Exit status used by `abort`.
pub const ABORT_STATUS: i32 = 134;

/// Terminate the calling thread with `code`. Never returns.
pub fn exit(code: i32) -> ! {
    rkos_sys::process::exit(code)
}

/// Terminate the whole process (all threads). Never returns.
pub fn exit_group(code: i32) -> ! {
    rkos_sys::process::exit_group(code)
}

/// Abort the process with [`ABORT_STATUS`].
pub fn abort() -> ! {
    rkos_sys::process::exit_group(ABORT_STATUS)
}

/// `getpid(2)`.
pub fn getpid() -> u32 {
    rkos_sys::process::getpid().max(0) as u32
}

/// `gettid(2)`.
pub fn gettid() -> u32 {
    rkos_sys::process::gettid().max(0) as u32
}

/// `uname(2)` into the caller's buffer (Linux `struct utsname`, 6 × 65 bytes).
///
/// The kernel currently answers `-ENOSYS` for apps; std itself does not call
/// this, it exists for `std::env::consts` extensions and diagnostics.
pub fn uname(buf: &mut [u8; 390]) -> io::Result<()> {
    let ret = unsafe {
        rkos_sys::syscall::syscall1(rkos_sys::nr::UNAME, buf.as_mut_ptr() as usize)
    };
    rkos_sys::syscall::cvt_unit(ret).map_err(|e| io::Error::from_raw_os_error(e.raw()))
}

/// Host name used by `gethostname` fallbacks.
pub fn hostname() -> &'static CStr {
    // SAFETY: a plain static C string.
    unsafe { CStr::from_bytes_with_nul_unchecked(b"rkos\0") }
}
