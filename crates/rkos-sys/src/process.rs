//! Process syscalls (`exit`, ids, `sched_yield`, signals).

use crate::errno::Result;
use crate::nr;
use crate::syscall;

/// `exit(2)`: terminate the calling thread. Never returns.
pub fn exit(code: i32) -> ! {
    // SAFETY: the kernel terminates the caller; this never returns.
    unsafe {
        syscall::syscall1(nr::EXIT, code as i64 as usize);
    }
    // The kernel must not return here; keep the type `!` sound for hosts.
    loop {
        core::hint::spin_loop();
    }
}

/// `exit_group(2)`: terminate the whole process. Never returns.
pub fn exit_group(code: i32) -> ! {
    // SAFETY: see [`exit`].
    unsafe {
        syscall::syscall1(nr::EXIT_GROUP, code as i64 as usize);
    }
    loop {
        core::hint::spin_loop();
    }
}

/// `getpid(2)`.
pub fn getpid() -> i32 {
    // SAFETY: no arguments.
    unsafe { syscall::syscall0(nr::GETPID) as i32 }
}

/// `gettid(2)`.
pub fn gettid() -> i32 {
    // SAFETY: no arguments.
    unsafe { syscall::syscall0(nr::GETTID) as i32 }
}

/// `getppid(2)`.
pub fn getppid() -> i32 {
    // SAFETY: no arguments.
    unsafe { syscall::syscall0(nr::GETPPID) as i32 }
}

/// `sched_yield(2)`.
pub fn sched_yield() -> Result<()> {
    // SAFETY: no arguments.
    let ret = unsafe { syscall::syscall0(nr::SCHED_YIELD) };
    syscall::cvt_unit(ret)
}

/// `set_tid_address(2)`: pointer used by the kernel to clear the TID on exit.
pub fn set_tid_address(tidptr: *mut u32) -> Result<i32> {
    // SAFETY: `tidptr` must be a valid writable u32 for the thread's lifetime.
    let ret = unsafe { syscall::syscall1(nr::SET_TID_ADDRESS, tidptr as usize) };
    syscall::cvt(ret).map(|v| v as i32)
}

/// `rt_sigprocmask(2)`.
pub fn rt_sigprocmask(how: i32, set: *const u64, oldset: *mut u64, sigsetsize: usize) -> Result<()> {
    // SAFETY: caller owns `set`/`oldset` buffers of `sigsetsize` bytes.
    let ret = unsafe {
        syscall::syscall4(
            nr::RT_SIGPROCMASK,
            how as i64 as usize,
            set as usize,
            oldset as usize,
            sigsetsize,
        )
    };
    syscall::cvt_unit(ret)
}

/// `kill(2)`.
pub fn kill(pid: i32, signal: i32) -> Result<()> {
    // SAFETY: plain arguments.
    let ret = unsafe { syscall::syscall2(nr::KILL, pid as i64 as usize, signal as i64 as usize) };
    syscall::cvt_unit(ret)
}

/// Raw `clone(2)`. The caller passes the full AArch64 Linux argument set.
///
/// # Safety
/// The stack pointer, TLS pointer and flags must form a valid thread context.
pub unsafe fn clone(
    flags: u64,
    stack: usize,
    parent_tid: *mut u32,
    tls: usize,
    child_tid: *mut u32,
) -> Result<i32> {
    // SAFETY: caller upholds the clone ABI.
    let ret = unsafe {
        syscall::syscall5(
            nr::CLONE,
            flags as usize,
            stack,
            parent_tid as usize,
            tls,
            child_tid as usize,
        )
    };
    syscall::cvt(ret).map(|v| v as i32)
}

/// `execve(2)`.
pub fn execve(path: &core::ffi::CStr, argv: *const *const u8, envp: *const *const u8) -> Result<()> {
    // SAFETY: caller provides valid NUL-terminated paths and pointer arrays.
    let ret = unsafe {
        syscall::syscall3(nr::EXECVE, path.as_ptr() as usize, argv as usize, envp as usize)
    };
    syscall::cvt_unit(ret)
}
