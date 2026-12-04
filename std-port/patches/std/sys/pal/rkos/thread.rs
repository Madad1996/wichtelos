//! Thread PAL for rkos (`aarch64-rkos`).
//!
//! `std`'s thread model is identical to the Unix PAL: `Thread::new` starts an
//! OS thread, `join` waits for it, `sleep`/`yield_now` map to the obvious
//! syscalls. The kernel primitive is `clone(2)` with shared VM and a separate
//! stack:
//!
//! ```text
//! CLONE_VM | CLONE_FS | CLONE_FILES | CLONE_SIGHAND | CLONE_THREAD |
//! CLONE_SETTLS | CLONE_PARENT_SETTID | CLONE_CHILD_CLEARTID
//! ```
//!
//! Unlike a plain `fork`, the child resumes after the `svc` on a **different
//! stack**. The Rust frame of the parent is therefore invalid in the child, so
//! [`rkos_sys::thread::clone_thread`] performs the trap in inline assembly and
//! branches directly into [`thread_start`] in the child (the parent returns
//! normally with the TID).
//!
//! ## Thread lifecycle
//!
//! ```text
//! parent: mmap(stack+guard) -> mmap(TLS block) -> clone_thread(arg = Box<ThreadStart>)
//! child : TPIDR_EL0 = TLS block -> init::init() -> user closure -> run_dtors()
//!          -> { *tid = 0; futex_wake(tid) via assembly; exit(0) }
//! parent: join() = futex_wait until *tid == 0 -> unmap stack + TLS block
//! ```
//!
//! The child's final store/wake/exit sequence runs entirely in registers: as
//! soon as `*tid` is zero the parent may unmap the stack, so no instruction
//! after the release-store may touch it.
//!
//! ## Known limitations
//!
//! * A `Thread` that is dropped without `join` (detached) leaks its stack, TLS
//!   block and join state. Reclaiming those needs either a kernel
//!   `CLONE_CHILD_CLEARTID` hook or an exit trampoline on a static stack; the
//!   join path (the common case) frees stack and TLS.
//! * `set_name` is a no-op: the kernel has no per-thread name yet.
//! * `available_parallelism` reports 1 (the rkos scheduler is cooperative).
//!
//! All calls go through [`rkos_sys`]; while the kernel still returns `ENOSYS`
//! for `clone(CLONE_VM)` / `futex`, `Thread::new` fails cleanly with `ENOSYS`
//! and no resource is leaked.

use crate::ffi::CStr;
use crate::io;
use crate::mem::ManuallyDrop;
use crate::num::NonZero;
use crate::sync::atomic::{AtomicU32, Ordering};
use crate::sys::pal::rkos::thread_local as tls;
use crate::thread::ThreadInit;
use crate::time::Duration;

use rkos_sys::abi;
use rkos_sys::errno::Errno;
use rkos_sys::thread as syscall;

/// Default stack size of a spawned thread (Unix parity).
pub const DEFAULT_MIN_STACK_SIZE: usize = 2 * 1024 * 1024;

/// Kernel page size; also the size of the stack guard page.
const PAGE: usize = 4096;

/// AArch64 requires the stack pointer to stay 16-byte aligned.
const STACK_ALIGN: usize = 16;

/// `CLONE_*` flags used for every thread (see the module docs).
const CLONE_FLAGS: u64 = abi::CLONE_VM
    | abi::CLONE_FS
    | abi::CLONE_FILES
    | abi::CLONE_SIGHAND
    | abi::CLONE_THREAD
    | abi::CLONE_SETTLS
    | abi::CLONE_PARENT_SETTID
    | abi::CLONE_CHILD_CLEARTID;

/// State shared between a `Thread` handle, the kernel and the child.
///
/// `tid` doubles as the join futex: the kernel writes the child TID through
/// `CLONE_PARENT_SETTID`, the child release-stores `0` and wakes it on exit,
/// and `join` waits for the zero.
#[repr(C)]
struct ThreadState {
    /// Child TID while running, `0` after the child exited (join futex word).
    tid: AtomicU32,
    /// Base of the `mmap`ed stack region (including the guard page).
    stack_base: usize,
    /// Length of the stack region in bytes.
    stack_len: usize,
    /// Address of this thread's key-based TLS block.
    tls_block: usize,
}

/// Heap object handed to the child through `clone`'s `arg` register.
///
/// It owns the `ThreadInit` until the child consumes it, which keeps the
/// allocation and the Rust entry point alive across the clone.
struct ThreadStart {
    init: Box<ThreadInit>,
    state: *mut ThreadState,
}

/// A handle to a running OS thread.
pub struct Thread {
    /// OS TID at creation time; survives the child clearing `state.tid`.
    id: u64,
    /// Shared join/stack/TLS bookkeeping.
    state: *mut ThreadState,
}

// The handle only contains a TID and a pointer to its own allocation; moving
// it between threads is safe (the pointed-to state is shared deliberately).
unsafe impl Send for Thread {}
unsafe impl Sync for Thread {}

impl Thread {
    /// Spawn a new OS thread.
    ///
    /// # Safety
    /// See `std::thread::Builder::spawn_unchecked`: `init` must outlive the
    /// thread and the caller must uphold the lifecycle contract; this
    /// implementation guarantees that `init` is consumed on the new thread.
    pub unsafe fn new(stack: usize, init: Box<ThreadInit>) -> io::Result<Thread> {
        let stack_size = match crate::sys::pal::rkos::thread_local::layout::align_up(
            stack.max(DEFAULT_MIN_STACK_SIZE),
            PAGE,
        ) {
            Some(size) => size,
            None => {
                return Err(io::const_error!(
                    io::ErrorKind::InvalidInput,
                    "invalid thread stack size"
                ));
            }
        };
        let total = match stack_size.checked_add(PAGE) {
            Some(total) => total,
            None => {
                return Err(io::const_error!(
                    io::ErrorKind::InvalidInput,
                    "thread stack size overflow"
                ));
            }
        };

        let base = match rkos_sys::mm::mmap_anon(total) {
            Ok(base) => base as usize,
            Err(error) => return Err(io::Error::from_raw_os_error(error.raw())),
        };
        // Best effort guard page: an unmapped page is better than a silent
        // stack overflow into the neighbouring mapping.
        let _ = rkos_sys::mm::mprotect(base, PAGE, abi::PROT_NONE);

        let state = Box::into_raw(Box::new(ThreadState {
            tid: AtomicU32::new(0),
            stack_base: base,
            stack_len: total,
            tls_block: 0,
        }));

        let tls_block = match tls::alloc_block() {
            Some(block) => block,
            None => {
                let _ = rkos_sys::mm::munmap(base, total);
                drop(unsafe { Box::from_raw(state) });
                return Err(io::Error::from_raw_os_error(Errno::ENOMEM.raw()));
            }
        };
        unsafe { (*state).tls_block = tls_block as usize };

        let start = Box::into_raw(Box::new(ThreadStart { init, state }));
        // The child stack grows down from the top of the mapping.
        let stack_top = (base + total) & !(STACK_ALIGN - 1);
        let tid_ptr = core::ptr::addr_of_mut!((*state).tid) as *mut u32;

        // SAFETY: the stack and TLS block are freshly allocated and live until
        // the thread exits; `start` is consumed by the child; `thread_start`
        // does not return.
        let tid = unsafe {
            syscall::clone_thread(
                CLONE_FLAGS,
                stack_top,
                tid_ptr,
                tls_block as usize,
                tid_ptr,
                start as *mut u8,
                thread_start,
            )
        };

        match tid {
            Ok(tid) if tid > 0 => {
                // The kernel wrote the TID through CLONE_PARENT_SETTID before
                // returning. The rkos scheduler is cooperative, so the child
                // cannot have exited yet; avoid overwriting a zero from a
                // (hypothetical) very fast child anyway.
                if unsafe { (*state).tid.load(Ordering::Acquire) } == 0 {
                    unsafe { (*state).tid.store(tid as u32, Ordering::Release) };
                }
                Ok(Thread {
                    id: tid as u64,
                    state,
                })
            }
            other => {
                // No child was created (or the kernel returned an impossible
                // 0 in the parent): undo every allocation here.
                let error = match other {
                    Err(error) => error,
                    Ok(_) => Errno::EAGAIN,
                };
                let _ = rkos_sys::mm::munmap(base, total);
                unsafe {
                    tls::free_block(tls_block);
                    drop(Box::from_raw(start));
                    drop(Box::from_raw(state));
                }
                Err(io::Error::from_raw_os_error(error.raw()))
            }
        }
    }

    /// Wait for the thread to finish and release its stack and TLS block.
    pub fn join(self) {
        let this = ManuallyDrop::new(self);
        let state = this.state;
        let tid_ptr = unsafe { core::ptr::addr_of_mut!((*state).tid) } as *mut u32;
        loop {
            let tid = unsafe { (*state).tid.load(Ordering::Acquire) };
            if tid == 0 {
                break;
            }
            // A mismatch (value changed) returns immediately; timeouts are not
            // used, so every return re-checks the word.
            let _ = unsafe { syscall::futex_wait(tid_ptr, tid, None) };
        }
        // The child has release-stored 0 and its remaining instructions only
        // use registers (see `finish`), so the stack and TLS block are dead.
        // SAFETY: this `Thread` is the only joined handle (it was consumed).
        unsafe { release_resources(state) };
    }

    /// OS thread id (TID).
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Consume the handle, returning the TID without joining.
    pub fn into_id(self) -> u64 {
        ManuallyDrop::new(self).id
    }
}

impl Drop for Thread {
    fn drop(&mut self) {
        // Detached thread: no one will join, and the child cannot unmap its
        // own stack. Leave everything allocated (documented limitation).
        let _ = self.state;
    }
}

/// Free the stack, TLS block and join state of a finished thread.
///
/// # Safety
/// The thread must have stored `0` into `state.tid` and must not touch stack,
/// TLS or `state` anymore.
unsafe fn release_resources(state: *mut ThreadState) {
    let stack_base = unsafe { (*state).stack_base };
    let stack_len = unsafe { (*state).stack_len };
    let tls_block = unsafe { (*state).tls_block } as *mut u8;
    let _ = rkos_sys::mm::munmap(stack_base, stack_len);
    unsafe { tls::free_block(tls_block) };
    // `state` is deliberately leaked: the child's final assembly still names
    // its `tid` word, and it is tiny (one allocation per thread). Reclaiming
    // it safely requires the kernel-side `CLONE_CHILD_CLEARTID` completion
    // signal; a TODO tracks that.
}

/// Entry point of a cloned thread (called by `rkos_sys::clone_thread`).
unsafe extern "C" fn thread_start(arg: *mut u8) -> ! {
    // SAFETY: `arg` was created by `Thread::new` with `Box::into_raw` and is
    // handed over exactly once.
    let start = unsafe { Box::from_raw(arg as *mut ThreadStart) };
    let ThreadStart { init, state } = *start;

    // Install the TLS block explicitly instead of trusting CLONE_SETTLS: the
    // very next call (`ThreadInit::init` -> `set_current` -> `key::set`) needs
    // a private TLS block.
    let tls_block = unsafe { (*state).tls_block };
    syscall::set_tls(tls_block);
    tls::init_thread();

    let rust_start = init.init();
    rust_start();

    // Run key destructors (this also drives `rt::thread_cleanup` through the
    // std guard key) while the stack is still valid.
    unsafe { tls::run_dtors() };

    // Mark the thread dead, wake the joiner and exit without touching memory.
    unsafe { finish(state) }
}

/// Publish thread exit and terminate, using registers only.
///
/// The parent may unmap the thread stack as soon as `*tid == 0`, therefore the
/// release-store, the futex wake and `exit` happen in one assembly block with
/// no memory access after the store.
#[inline(always)]
unsafe fn finish(state: *mut ThreadState) -> ! {
    let tid = unsafe { core::ptr::addr_of_mut!((*state).tid) } as *mut u32;
    // SAFETY: `tid` points into the live `ThreadState`; the futex and exit
    // syscalls are the only operations and neither reads user memory except
    // the futex word.
    unsafe {
        core::arch::asm!(
            // Release-store 0: pairs with join's `Acquire` load.
            "stlr wzr, [x0]",
            // futex(tid, FUTEX_WAKE|FUTEX_PRIVATE_FLAG, i32::MAX)
            "svc #0",
            // exit(0)
            "mov x0, xzr",
            "mov x8, {exit}",
            "svc #0",
            in("x0") tid,
            in("x1") (abi::FUTEX_WAKE | abi::FUTEX_PRIVATE_FLAG) as usize,
            in("x2") i32::MAX as usize,
            in("x8") rkos_sys::nr::FUTEX,
            exit = in(reg) rkos_sys::nr::EXIT,
            options(noreturn, nostack),
        )
    }
}

/// Number of hardware threads usable by `std`.
///
/// rkos currently schedules cooperatively on one core.
pub fn available_parallelism() -> io::Result<NonZero<usize>> {
    // SAFETY: 1 is non-zero.
    Ok(unsafe { NonZero::new_unchecked(1) })
}

/// TID of the calling thread, if the kernel provides one.
pub fn current_os_id() -> Option<u64> {
    let tid = syscall::gettid();
    if tid > 0 { Some(tid as u64) } else { None }
}

/// Set the OS name of the current thread.
///
/// The rkos kernel has no thread names yet, so this is a no-op (like several
/// Unix targets in the standard library).
pub fn set_name(_name: &CStr) {}

/// Suspend the calling thread for at least `dur`.
pub fn sleep(dur: Duration) {
    use rkos_sys::time::{nanosleep, Timespec};

    let mut secs = dur.as_secs();
    let mut nsecs = dur.subsec_nanos();
    let mut remaining = Timespec::default();

    // `nanosleep` reports the unslept remainder on EINTR; restart with it so
    // the caller never wakes up early.
    while secs > 0 || nsecs > 0 {
        let request = Timespec {
            tv_sec: secs.min(i64::MAX as u64) as i64,
            tv_nsec: nsecs as i64,
        };
        match nanosleep(&request, Some(&mut remaining)) {
            Ok(()) => return,
            Err(Errno::EINTR) => {
                secs = u64::try_from(remaining.tv_sec).unwrap_or(0);
                nsecs = u32::try_from(remaining.tv_nsec).unwrap_or(0);
            }
            // ENOSYS or any other kernel refusal: sleeping is best effort.
            Err(_) => return,
        }
    }
}

/// Give up the CPU (`sched_yield`).
pub fn yield_now() {
    let _ = syscall::sched_yield();
}

/// One-time per-process thread initialisation, called from the PAL `init`.
///
/// Only the main thread needs this: it is not cloned through `Thread::new`, so
/// nobody installed its TLS block yet. Spawned threads initialise themselves in
/// [`thread_start`].
pub fn init() {
    tls::init_thread();
}
