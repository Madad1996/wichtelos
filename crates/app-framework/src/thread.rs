//! Minimal app-side threads on top of the rkos `clone`/`futex` syscalls.
//!
//! `spawn` allocates a stack from the app's (bump) heap, places a small start
//! record at its top and calls `clone(CLONE_VM|CLONE_THREAD|CLONE_SETTLS|
//! CLONE_CHILD_SETTID|CLONE_CHILD_CLEARTID)`. The child starts in an assembly
//! trampoline that loads the start record, calls the closure and exits with
//! `exit(0)` (thread exit, not `exit_group`).
//!
//! `JoinHandle::join` waits on the `CLONE_CHILD_CLEARTID` word with
//! `futex(FUTEX_WAIT)`; the kernel clears the word and wakes the joiner in
//! `finish_child` when the thread exits. `join` therefore sleeps in the
//! scheduler instead of spinning (the rkos scheduler is cooperative).
//!
//! Stacks are taken from the bump allocator and intentionally not reclaimed;
//! use 32-64 KiB per long-lived worker. No TLS block is required by apps built
//! with this framework, so `CLONE_SETTLS` is installed with `0`.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicI32, Ordering};

use rkos_linux_abi::abi::NR;

use crate::runtime::monotonic_ms;

const CLONE_VM: u64 = 0x0000_0100;
const CLONE_FS: u64 = 0x0000_0200;
const CLONE_FILES: u64 = 0x0000_0400;
const CLONE_SIGHAND: u64 = 0x0000_0800;
const CLONE_THREAD: u64 = 0x0001_0000;
const CLONE_SETTLS: u64 = 0x0008_0000;
const CLONE_CHILD_SETTID: u64 = 0x0100_0000;
const CLONE_CHILD_CLEARTID: u64 = 0x0020_0000;

/// `FUTEX_WAIT | FUTEX_PRIVATE_FLAG`.
const FUTEX_WAIT_PRIVATE: u64 = 0 | 128;

/// Typical worker stack: enough for the 8 KiB audio sink plus its buffers.
pub const DEFAULT_STACK_BYTES: usize = 64 * 1024;

struct Start {
    func: Option<Box<dyn FnOnce() + Send + 'static>>,
}

core::arch::global_asm!(
    r#"
    .global rkos_thread_trampoline
    .type rkos_thread_trampoline, %function
rkos_thread_trampoline:
    mov x8, #220        // __NR_clone
    svc #0
    cbnz x0, 2f
    // Child: SP points at the start-record pointer written by `spawn`.
    ldr x0, [sp]
    sub sp, sp, #16
    bl rkos_thread_entry
    // `thread_entry` never returns; exit(0) as a safety net.
    mov x0, #0
    mov x8, #93
    svc #0
2:
    ret
    .size rkos_thread_trampoline, . - rkos_thread_trampoline
"#
);

extern "C" {
    fn rkos_thread_trampoline(flags: u64, stack: u64, ptid: u64, tls: u64, ctid: u64) -> i64;
}

/// Calls the closure, then exits the thread (not the process).
#[no_mangle]
extern "C" fn rkos_thread_entry(pointer: *mut Start) -> ! {
    // SAFETY: `spawn` leaked exactly one `Start` box and stored its pointer.
    let mut start = unsafe { Box::from_raw(pointer) };
    if let Some(func) = start.func.take() {
        func();
    }
    drop(start);
    unsafe {
        exit_thread(0);
    }
}

/// Handle for a spawned thread. Dropping it detaches the thread (the stack
/// stays allocated; the process exiting tears everything down).
pub struct JoinHandle {
    tid: i32,
    /// Kernel clears this word (and futex-wakes `join`) on thread exit.
    /// Leaked on purpose: a detached thread may outlive the handle and the
    /// kernel still writes to the address.
    ctid: &'static AtomicI32,
}

impl JoinHandle {
    /// Kernel thread id returned by `clone`.
    pub fn tid(&self) -> i32 {
        self.tid
    }

    /// Wait until the thread has exited.
    ///
    /// Uses `futex(FUTEX_WAIT)` on the clear-child-TID word; while waiting the
    /// scheduler runs other threads. Returns immediately if the thread has
    /// already exited.
    pub fn join(self) {
        let address = (self.ctid as *const AtomicI32) as u64;
        loop {
            let value = self.ctid.load(Ordering::Acquire);
            if value == 0 {
                return;
            }
            // EAGAIN (the thread exited between load and wait) is fine.
            let _ = unsafe {
                syscall6(
                    NR::futex,
                    address,
                    FUTEX_WAIT_PRIVATE,
                    value as u64,
                    0,
                    0,
                    0,
                )
            };
        }
    }
}

/// Spawn `func` on a new thread with a `stack_bytes` stack.
///
/// Returns `None` when `clone` is rejected (for example a missing kernel
/// feature); the caller decides whether that is fatal. The stack is rounded
/// down to a multiple of 8 and up to at least 4 KiB.
pub fn spawn<F>(name: &str, stack_bytes: usize, func: F) -> Option<JoinHandle>
where
    F: FnOnce() + Send + 'static,
{
    let bytes = stack_bytes.max(4096) & !7;
    let words = bytes / 8;
    let mut stack: Vec<u64> = Vec::with_capacity(words);
    stack.resize(words, 0);

    let base = stack.as_mut_ptr() as usize;
    let top = (base + bytes) & !15;
    // Keep one 16-byte slot below the initial SP for the start-record pointer.
    let sp = top - 16;
    let start = Box::into_raw(Box::new(Start {
        func: Some(Box::new(func)),
    }));
    // SAFETY: `sp` is inside the leaked stack allocation.
    unsafe {
        core::ptr::write(sp as *mut usize, start as usize);
    }

    let ctid: &'static AtomicI32 = Box::leak(Box::new(AtomicI32::new(0)));
    let ctid_address = (ctid as *const AtomicI32) as u64;
    let flags = CLONE_VM
        | CLONE_FS
        | CLONE_FILES
        | CLONE_SIGHAND
        | CLONE_THREAD
        | CLONE_SETTLS
        | CLONE_CHILD_SETTID
        | CLONE_CHILD_CLEARTID;
    // SAFETY: the trampoline expects the start-record pointer at `sp` and the
    // kernel validates the 16-byte stack alignment.
    let tid = unsafe { rkos_thread_trampoline(flags, sp as u64, 0, 0, ctid_address) };
    if tid <= 0 {
        // The child was never created; reclaim the start record. The stack is
        // forgotten below only on success.
        unsafe {
            drop(Box::from_raw(start));
        }
        rkos_log::logln!("app: thread '{name}' spawn failed (clone={tid})");
        return None;
    }

    // The thread owns the stack for its lifetime; the bump allocator cannot
    // return it anyway, but forgetting makes the lifetime explicit.
    core::mem::forget(stack);
    rkos_log::logln!("app: thread '{name}' spawned (tid {tid})");
    Some(JoinHandle {
        tid: tid as i32,
        ctid,
    })
}

/// Current kernel thread id (`gettid`).
pub fn current_tid() -> i32 {
    let tid = unsafe { syscall3(NR::gettid, 0, 0, 0) };
    if tid > 0 {
        tid as i32
    } else {
        0
    }
}

/// Sleep for at least `millis` milliseconds in the scheduler.
///
/// Uses `nanosleep`, so the thread yields instead of spinning. Returns early
/// only on syscall failure (then the caller's loop simply continues).
pub fn sleep_ms(millis: u64) {
    let timespec = [0u64.to_le_bytes(), (millis.min(60_000) * 1_000_000).to_le_bytes()];
    unsafe {
        let _ = syscall3(NR::nanosleep, timespec.as_ptr() as u64, 0, 0);
    }
}

/// Monotonic milliseconds; re-exported so worker code does not need `runtime`.
pub fn now_ms() -> u64 {
    monotonic_ms()
}

unsafe fn exit_thread(code: i32) -> ! {
    unsafe {
        syscall3(NR::exit, code as u64, 0, 0);
    }
    loop {
        core::hint::spin_loop();
    }
}

unsafe fn syscall3(nr: u64, a0: u64, a1: u64, a2: u64) -> i64 {
    let ret: i64;
    unsafe {
        core::arch::asm!("svc #0", in("x8") nr, inlateout("x0") a0 => ret, in("x1") a1, in("x2") a2, options(nostack));
    }
    ret
}

unsafe fn syscall6(nr: u64, a0: u64, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64) -> i64 {
    let ret: i64;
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
            options(nostack)
        );
    }
    ret
}
