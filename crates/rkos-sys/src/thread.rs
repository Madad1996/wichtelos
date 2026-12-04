//! Futex and thread syscalls used by the std thread/sync PAL.
//!
//! `futex` follows the Linux convention: the raw syscall returns `< 0` on
//! error, so `EAGAIN` is reported as `Err(Errno::EAGAIN)` after a spurious
//! wake-up check, exactly like libc's `FUTEX_WAIT` contract.

use crate::abi::{
    FUTEX_BITSET_MATCH_ANY, FUTEX_PRIVATE_FLAG, FUTEX_WAIT, FUTEX_WAIT_BITSET, FUTEX_WAKE,
    FUTEX_WAKE_BITSET,
};
use crate::errno::Result;
use crate::nr;
use crate::syscall;
use crate::time::Timespec;

/// `futex(2)` with a single u32 address.
///
/// # Safety
/// `uaddr` must point to a live, 4-byte aligned `u32` shared with the other
/// futex waiters/wakers.
pub unsafe fn futex(
    uaddr: *mut u32,
    op: u32,
    val: u32,
    timeout: Option<&Timespec>,
    uaddr2: *mut u32,
    val3: u32,
) -> Result<()> {
    let timeout = match timeout {
        Some(t) => t as *const Timespec as usize,
        None => 0,
    };
    // SAFETY: caller upholds the futex ABI.
    let ret = unsafe {
        syscall::syscall6(
            nr::FUTEX,
            uaddr as usize,
            op as usize,
            val as usize,
            timeout,
            uaddr2 as usize,
            val3 as usize,
        )
    };
    syscall::cvt_unit(ret)
}

/// `futex(FUTEX_WAIT_PRIVATE, ...)`: block while `*uaddr == val`.
///
/// `timeout` is relative (AArch64 Linux `FUTEX_WAIT` semantics). The raw
/// error is passed through unchanged so callers can distinguish `EAGAIN`
/// (value changed), `ETIMEDOUT`, `EINTR` and `ENOSYS`.
///
/// # Safety
/// See [`futex`].
pub unsafe fn futex_wait(uaddr: *mut u32, val: u32, timeout: Option<&Timespec>) -> Result<()> {
    // SAFETY: forwarded to `futex`.
    unsafe { futex(uaddr, FUTEX_WAIT | FUTEX_PRIVATE_FLAG, val, timeout, core::ptr::null_mut(), 0) }
}

/// `futex(FUTEX_WAKE_PRIVATE, ...)`: wake up to `count` waiters on `uaddr`.
///
/// # Safety
/// See [`futex`].
pub unsafe fn futex_wake(uaddr: *mut u32, count: i32) -> Result<i32> {
    // SAFETY: forwarded to `futex`.
    let ret = unsafe {
        syscall::syscall6(
            nr::FUTEX,
            uaddr as usize,
            (FUTEX_WAKE | FUTEX_PRIVATE_FLAG) as usize,
            count as i64 as usize,
            0,
            0,
            0,
        )
    };
    syscall::cvt(ret).map(|v| v as i32)
}

/// `futex(FUTEX_WAIT_BITSET_PRIVATE, ...)` with an absolute deadline.
///
/// # Safety
/// See [`futex`].
pub unsafe fn futex_wait_bitset(uaddr: *mut u32, val: u32, deadline: &Timespec) -> Result<()> {
    // SAFETY: forwarded to `futex`.
    unsafe {
        futex(
            uaddr,
            FUTEX_WAIT_BITSET | FUTEX_PRIVATE_FLAG,
            val,
            Some(deadline),
            core::ptr::null_mut(),
            FUTEX_BITSET_MATCH_ANY,
        )
    }
}

/// `futex(FUTEX_WAKE_BITSET_PRIVATE, ...)`.
///
/// # Safety
/// See [`futex`].
pub unsafe fn futex_wake_bitset(uaddr: *mut u32, count: i32) -> Result<i32> {
    // SAFETY: forwarded to `futex`.
    let ret = unsafe {
        syscall::syscall6(
            nr::FUTEX,
            uaddr as usize,
            (FUTEX_WAKE_BITSET | FUTEX_PRIVATE_FLAG) as usize,
            count as i64 as usize,
            0,
            0,
            FUTEX_BITSET_MATCH_ANY as usize,
        )
    };
    syscall::cvt(ret).map(|v| v as i32)
}

/// `gettid(2)`.
#[inline]
pub fn gettid() -> i32 {
    crate::process::gettid()
}

/// `sched_yield(2)`.
#[inline]
pub fn sched_yield() -> Result<()> {
    crate::process::sched_yield()
}

/// `set_tid_address(2)`.
#[inline]
pub fn set_tid_address(tidptr: *mut u32) -> Result<i32> {
    crate::process::set_tid_address(tidptr)
}

/// `rt_sigprocmask(2)`.
#[inline]
pub fn rt_sigprocmask(how: i32, set: *const u64, oldset: *mut u64, sigsetsize: usize) -> Result<()> {
    crate::process::rt_sigprocmask(how, set, oldset, sigsetsize)
}

// ---------------------------------------------------------------------------
// Thread creation, thread exit and TPIDR_EL0
// ---------------------------------------------------------------------------

/// Entry point called on a freshly cloned thread's stack.
///
/// The argument is the opaque pointer passed to [`clone_thread`]. The function
/// must not return; it should finish the thread with [`exit_thread`].
pub type ThreadStartFn = unsafe extern "C" fn(*mut u8) -> !;

/// `clone(2)` for a real (shared-address-space) thread.
///
/// This is *not* a plain wrapper around `syscall5`: the child continues after
/// the `svc` with a brand-new stack pointer, so the Rust stack frame of the
/// caller is gone. The inline assembly therefore branches straight into
/// `start(arg)` in the child and only returns normally in the parent.
///
/// * `stack` is the *top* of the child stack (16-byte aligned, grows down).
/// * `tls` is installed in `TPIDR_EL0` when `CLONE_SETTLS` is set.
/// * `parent_tid`/`child_tid` follow the Linux `clone` ABI.
///
/// Returns the child TID in the parent. The child never returns; it calls
/// `start(arg)`.
///
/// # Safety
/// `stack` must point to valid, writable, suitably aligned memory of the
/// requested thread stack; `start` must stay valid for the thread's lifetime;
/// `arg` is handed to `start` untouched.
#[inline(never)]
pub unsafe fn clone_thread(
    flags: u64,
    stack: usize,
    parent_tid: *mut u32,
    tls: usize,
    child_tid: *mut u32,
    arg: *mut u8,
    start: ThreadStartFn,
) -> Result<i32> {
    #[cfg(all(target_arch = "aarch64", not(feature = "mock")))]
    {
        let ret: i64;
        // SAFETY: the caller upholds the clone ABI. `arg`/`start` live in
        // registers, so the child can use them before it has a valid stack.
        unsafe {
            core::arch::asm!(
                "svc #0",
                "cbnz x0, 2f",
                "mov x0, {arg}",
                "blr {start}",
                "2:",
                arg = in(reg) arg,
                start = in(reg) start,
                in("x8") crate::nr::CLONE,
                inlateout("x0") flags as usize => ret,
                in("x1") stack,
                in("x2") parent_tid as usize,
                in("x3") tls,
                in("x4") child_tid as usize,
                clobber_abi("C"),
            );
        }
        crate::syscall::cvt_i64(ret).map(|v| v as i32)
    }
    #[cfg(not(all(target_arch = "aarch64", not(feature = "mock"))))]
    {
        // Host builds have no address spaces to share; a mock handler could
        // emulate a thread, but that belongs to the PAL's host tests.
        let _ = (flags, stack, parent_tid, tls, child_tid, arg, start);
        Err(crate::errno::Errno::ENOSYS)
    }
}

/// Terminate the calling thread (`exit`, nr 93) without touching the stack.
///
/// Used at the end of a cloned thread: after the join futex has been woken the
/// parent is allowed to unmap the stack, so the exit trap must not push
/// anything.
#[inline]
pub fn exit_thread(code: i32) -> ! {
    #[cfg(all(target_arch = "aarch64", not(feature = "mock")))]
    {
        // SAFETY: `exit` never returns; no stack or memory is touched.
        unsafe {
            core::arch::asm!(
                "svc #0",
                in("x8") crate::nr::EXIT,
                in("x0") code as i64 as usize,
                options(noreturn, nostack),
            );
        }
    }
    #[cfg(not(all(target_arch = "aarch64", not(feature = "mock"))))]
    {
        let _ = code;
        loop {
            core::hint::spin_loop();
        }
    }
}

/// Read `TPIDR_EL0` (the thread pointer / TLS base).
///
/// On host builds a plain global stands in for the register so the wrappers
/// stay testable.
pub fn get_tls() -> usize {
    #[cfg(all(target_arch = "aarch64", not(feature = "mock")))]
    {
        let value: usize;
        // SAFETY: reading a system register has no side effects.
        unsafe {
            core::arch::asm!("mrs {value}, tpidr_el0", value = out(reg) value, options(nomem, nostack));
        }
        value
    }
    #[cfg(not(all(target_arch = "aarch64", not(feature = "mock"))))]
    {
        HOST_TP.load(core::sync::atomic::Ordering::Relaxed)
    }
}

/// Write `TPIDR_EL0` (the thread pointer / TLS base).
pub fn set_tls(value: usize) {
    #[cfg(all(target_arch = "aarch64", not(feature = "mock")))]
    {
        // SAFETY: writing the thread pointer is a per-thread operation.
        unsafe {
            core::arch::asm!("msr tpidr_el0, {value}", value = in(reg) value, options(nostack));
        }
    }
    #[cfg(not(all(target_arch = "aarch64", not(feature = "mock"))))]
    {
        HOST_TP.store(value, core::sync::atomic::Ordering::Relaxed);
    }
}

/// Host-build stand-in for `TPIDR_EL0`.
#[cfg(not(all(target_arch = "aarch64", not(feature = "mock"))))]
static HOST_TP: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
