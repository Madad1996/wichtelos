//! Raw syscall entry point and the host-side mock dispatcher.
//!
//! The AArch64 Linux ABI passes the number in `x8`, the arguments in
//! `x0..x5` and returns the result in `x0` (negative `-errno` on failure).
//! Host builds (`cfg(not(target_arch = "aarch64"))`) route every call through
//! [`mock`] so wrappers can be unit-tested without a kernel.

use crate::errno::{Errno, Result};

/// Raw syscall entry: number plus up to six arguments, result as `i64`.
///
/// # Safety
/// The caller must pass arguments that are valid for `nr` (pointers must be
/// mapped, lengths sane). The kernel validates user pointers, but the ABI
/// contract still belongs to the caller.
#[inline]
pub unsafe fn raw(nr: usize, a0: usize, a1: usize, a2: usize, a3: usize, a4: usize, a5: usize) -> i64 {
    #[cfg(all(target_arch = "aarch64", not(feature = "mock")))]
    {
        let ret: i64;
        // SAFETY: caller upholds the syscall ABI contract.
        unsafe {
            core::arch::asm!(
                "svc #0",
                in("x8") nr,
                inlateout("x0") a0 => ret,
                in("x1") a1,
                in("x2") a2,
                in("x3") a3,
                in("x4") a4,
                in("x5") a5,
                options(nostack),
            );
        }
        ret
    }
    #[cfg(not(all(target_arch = "aarch64", not(feature = "mock"))))]
    {
        mock::dispatch(nr, [a0, a1, a2, a3, a4, a5])
    }
}

/// Raw syscall with no arguments.
#[inline]
pub unsafe fn syscall0(nr: usize) -> i64 {
    unsafe { raw(nr, 0, 0, 0, 0, 0, 0) }
}

/// Raw syscall with one argument.
#[inline]
pub unsafe fn syscall1(nr: usize, a0: usize) -> i64 {
    unsafe { raw(nr, a0, 0, 0, 0, 0, 0) }
}

/// Raw syscall with two arguments.
#[inline]
pub unsafe fn syscall2(nr: usize, a0: usize, a1: usize) -> i64 {
    unsafe { raw(nr, a0, a1, 0, 0, 0, 0) }
}

/// Raw syscall with three arguments.
#[inline]
pub unsafe fn syscall3(nr: usize, a0: usize, a1: usize, a2: usize) -> i64 {
    unsafe { raw(nr, a0, a1, a2, 0, 0, 0) }
}

/// Raw syscall with four arguments.
#[inline]
pub unsafe fn syscall4(nr: usize, a0: usize, a1: usize, a2: usize, a3: usize) -> i64 {
    unsafe { raw(nr, a0, a1, a2, a3, 0, 0) }
}

/// Raw syscall with five arguments.
#[inline]
pub unsafe fn syscall5(nr: usize, a0: usize, a1: usize, a2: usize, a3: usize, a4: usize) -> i64 {
    unsafe { raw(nr, a0, a1, a2, a3, a4, 0) }
}

/// Raw syscall with six arguments.
#[inline]
pub unsafe fn syscall6(
    nr: usize,
    a0: usize,
    a1: usize,
    a2: usize,
    a3: usize,
    a4: usize,
    a5: usize,
) -> i64 {
    unsafe { raw(nr, a0, a1, a2, a3, a4, a5) }
}

/// Translate a raw `i64` result into `Ok(usize)` or `Err(Errno)`.
#[inline]
pub fn cvt(ret: i64) -> Result<usize> {
    if ret < 0 {
        Err(Errno::from_raw((-ret) as i32))
    } else {
        Ok(ret as usize)
    }
}

/// Translate a raw `i64` result into `Ok(i64)` or `Err(Errno)`.
#[inline]
pub fn cvt_i64(ret: i64) -> Result<i64> {
    if ret < 0 {
        Err(Errno::from_raw((-ret) as i32))
    } else {
        Ok(ret)
    }
}

/// Translate "0 on success" syscalls (`close`, `munmap`, ...).
#[inline]
pub fn cvt_unit(ret: i64) -> Result<()> {
    cvt(ret).map(|_| ())
}

/// Mock dispatcher used by host tests (and by `aarch64` builds with the
/// `mock` feature). The handler receives the syscall number and all six
/// argument registers and returns a raw `i64` exactly like the kernel.
pub mod mock {
    use core::sync::atomic::{AtomicUsize, Ordering};

    use crate::errno::Errno;

    /// Signature of a mocked kernel entry point.
    pub type Handler = fn(nr: usize, args: [usize; 6]) -> i64;

    static HANDLER: AtomicUsize = AtomicUsize::new(0);

    /// Install the handler used for subsequent syscalls.
    pub fn set(handler: Handler) {
        HANDLER.store(handler as usize, Ordering::SeqCst);
    }

    /// Remove the handler; further syscalls return `-ENOSYS`.
    pub fn clear() {
        HANDLER.store(0, Ordering::SeqCst);
    }

    /// Whether a handler is currently installed.
    pub fn is_set() -> bool {
        HANDLER.load(Ordering::SeqCst) != 0
    }

    #[inline]
    pub(crate) fn dispatch(nr: usize, args: [usize; 6]) -> i64 {
        let handler = HANDLER.load(Ordering::SeqCst);
        if handler == 0 {
            return -(Errno::ENOSYS.raw() as i64);
        }
        // SAFETY: `HANDLER` only ever stores a `Handler` value.
        let handler: Handler = unsafe { core::mem::transmute(handler) };
        handler(nr, args)
    }
}
