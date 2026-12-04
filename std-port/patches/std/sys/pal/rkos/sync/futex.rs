//! `futex(2)` abstraction for the rkos synchronization primitives.
//!
//! Mirrors `sys/sync/futex/unix.rs`, but calls [`rkos_sys::thread`] instead of
//! libc. The public surface (`Futex`, `SmallFutex`, `futex_wait`,
//! `futex_wake`, `futex_wake_all`) is exactly what the generic futex-based
//! implementations in `pal/rkos/sync/` expect.
//!
//! # Timeouts
//!
//! Linux's `FUTEX_WAIT` takes a *relative* `timespec`. `std` passes a
//! `Duration`, so this module converts it once into an absolute monotonic
//! deadline and recomputes the remaining time after every spurious wake-up or
//! signal. That keeps the wait deadline-correct without depending on
//! `FUTEX_WAIT_BITSET` (which rkos does not implement yet).
//!
//! # Kernel status
//!
//! While the kernel has no real futex queue, `FUTEX_WAIT` is emulated as a
//! short sleep and returns `EAGAIN`; `futex_wait` treats that as a spurious
//! wake-up and the caller re-checks its state word. `FUTEX_WAKE` returns 0
//! (no waiters). `ENOSYS`/`ENOTSUP` are also treated as spurious wake-ups so a
//! single-threaded program never deadlocks.

use crate::sync::atomic::AtomicU32;
use crate::time::Duration;

use rkos_sys::abi::CLOCK_MONOTONIC;
use rkos_sys::errno::Errno;
use rkos_sys::thread as syscall;
use rkos_sys::time::Timespec;

use crate::sync::atomic::Ordering::Relaxed;

/// An atomic usable as a futex (32 bits, like Linux).
pub type Futex = AtomicU32;
/// Underlying integer of [`Futex`].
pub type Primitive = u32;

/// A small futex, also 32 bits on rkos.
pub type SmallFutex = AtomicU32;
/// Underlying integer of [`SmallFutex`].
pub type SmallPrimitive = u32;

/// `clock_gettime(CLOCK_MONOTONIC)` as nanoseconds, or `None` if unavailable.
fn now_nanos() -> Option<i128> {
    let mut ts = Timespec::default();
    match rkos_sys::time::clock_gettime(CLOCK_MONOTONIC, &mut ts) {
        Ok(()) => Some(i128::from(ts.tv_sec) * 1_000_000_000 + i128::from(ts.tv_nsec)),
        Err(_) => None,
    }
}

/// Absolute monotonic deadline for a relative timeout.
fn deadline(timeout: Duration) -> Option<i128> {
    let nanos = i128::try_from(timeout.as_nanos()).unwrap_or(i128::MAX);
    now_nanos().map(|now| now.saturating_add(nanos))
}

/// Remaining time until `deadline` as a `timespec`, or `None` once it passed.
fn remaining(deadline: i128) -> Option<Timespec> {
    let now = now_nanos()?;
    let delta = deadline - now;
    if delta <= 0 {
        return None;
    }
    Some(Timespec {
        tv_sec: (delta / 1_000_000_000) as i64,
        tv_nsec: (delta % 1_000_000_000) as i64,
    })
}

/// Wait until `futex` differs from `expected`, or until the timeout expires.
///
/// Returns directly if the futex does not hold `expected`.
/// Returns `false` on timeout, and `true` in all other cases (including
/// spurious wake-ups and a kernel without futex support — the caller loops).
pub fn futex_wait(futex: &AtomicU32, expected: u32, timeout: Option<Duration>) -> bool {
    let uaddr = futex as *const AtomicU32 as *mut u32;
    let deadline = timeout.and_then(deadline);

    loop {
        // No need to trap if the value already changed.
        if futex.load(Relaxed) != expected {
            return true;
        }

        let relative = match deadline {
            // A timeout was requested but the clock is unavailable: report a
            // timeout instead of blocking forever.
            Some(deadline) => match remaining(deadline) {
                Some(ts) => Some(ts),
                None => return false,
            },
            None => None,
        };

        // SAFETY: `uaddr` points at a live, 4-byte-aligned atomic that is
        // shared with the other waiters/wakers of this futex.
        match unsafe { syscall::futex_wait(uaddr, expected, relative.as_ref()) } {
            Ok(()) => return true,
            Err(Errno::ETIMEDOUT) => return false,
            // Signal: recompute the remaining time and retry.
            Err(Errno::EINTR) => continue,
            // The value did not match (racing waiter) or the kernel cannot
            // block us. Either way a full re-check is the correct response.
            Err(_) => return true,
        }
    }
}

/// Wake one thread blocked in [`futex_wait`] on `futex`.
///
/// Returns `true` if a waiter was woken. Kernels that do not report the wake
/// count return `false` even though a thread may have been woken; callers must
/// not depend on the return value for correctness.
pub fn futex_wake(futex: &AtomicU32) -> bool {
    let uaddr = futex as *const AtomicU32 as *mut u32;
    // SAFETY: see `futex_wait`.
    match unsafe { syscall::futex_wake(uaddr, 1) } {
        Ok(woken) => woken > 0,
        Err(_) => false,
    }
}

/// Wake all threads blocked in [`futex_wait`] on `futex`.
pub fn futex_wake_all(futex: &AtomicU32) {
    let uaddr = futex as *const AtomicU32 as *mut u32;
    // SAFETY: see `futex_wait`.
    let _ = unsafe { syscall::futex_wake(uaddr, i32::MAX) };
}
