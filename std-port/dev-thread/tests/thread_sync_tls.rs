//! Host tests for the rkos `std` thread/sync/TLS PAL.
//!
//! No test spawns an OS thread. Contention is simulated deterministically:
//! the included PAL files use `sys::sync::futex` from the dev shim, whose
//! `futex_wait` calls a hook that plays "the other thread". The real futex
//! backend (`pal_futex`) is tested separately against `rkos-sys`'s mock
//! syscall dispatcher, which also covers the errno mapping and the
//! monotonic-deadline arithmetic.

use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex as StdMutex;
use std::time::Duration;

use rkos_thread_pal_dev::sys::sync::condvar::Condvar;
use rkos_thread_pal_dev::sys::sync::futex;
use rkos_thread_pal_dev::sys::sync::mutex::Mutex;
use rkos_thread_pal_dev::sys::sync::once::Once;
use rkos_thread_pal_dev::sys::sync::rwlock::RwLock;
use rkos_thread_pal_dev::sys::sync::thread_parking::Parker;

/// The mock futex hook and wake counters are process-global, so tests that use
/// them must not overlap.
static SERIAL: StdMutex<()> = StdMutex::new(());

/// Set by the condvar "other thread" hook.
static NOTIFIED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------------------
// Mutex
// ---------------------------------------------------------------------------

#[test]
fn mutex_fast_path() {
    let _guard = serial();
    futex::reset(None);
    let mutex = Mutex::new();
    assert!(mutex.try_lock());
    assert!(!mutex.try_lock());
    // SAFETY: the mutex is locked.
    unsafe { mutex.unlock() };
    assert!(mutex.try_lock());
    unsafe { mutex.unlock() };
}

/// The fast path is taken by one thread; the hook makes the *contended* path
/// finish by pretending the owner unlocked while we slept.
#[test]
fn mutex_contended_waits_and_wakes() {
    let _guard = serial();
    let mutex = Mutex::new();
    assert!(mutex.try_lock(), "test thread owns the lock");

    // Simulate a second thread calling `lock()`: the lock is already LOCKED,
    // so it spins, marks the futex CONTENDED and blocks. The hook stores
    // UNLOCKED, i.e. "the owner released the lock".
    fn unlock_on_wait(addr: usize, _expected: u32) {
        let word = unsafe { &*(addr as *const AtomicU32) };
        word.store(0, Ordering::SeqCst);
    }
    futex::reset(Some(unlock_on_wait));
    mutex.lock(); // returns because the hook released the lock for us
    assert!(!mutex.try_lock(), "lock is held again");
    // SAFETY: locked by this test.
    unsafe { mutex.unlock() };
    assert!(
        futex::wake_count() >= 1,
        "unlocking a contended mutex must wake a waiter"
    );
}

// ---------------------------------------------------------------------------
// Condvar
// ---------------------------------------------------------------------------

#[test]
fn condvar_wait_relocks_and_reports_notify() {
    let _guard = serial();
    let mutex = Mutex::new();
    let condvar = Condvar::new();
    mutex.lock();

    fn notify_immediately(addr: usize, expected: u32) {
        NOTIFIED.store(true, Ordering::SeqCst);
        let word = unsafe { &*(addr as *const AtomicU32) };
        word.store(expected.wrapping_add(1), Ordering::SeqCst);
    }
    NOTIFIED.store(false, Ordering::SeqCst);
    futex::reset(Some(notify_immediately));
    // SAFETY: the mutex is held.
    unsafe { condvar.wait(&mutex) };
    assert!(
        NOTIFIED.load(Ordering::SeqCst),
        "the notification must reach the waiter"
    );
    assert!(
        !mutex.try_lock(),
        "Condvar::wait must re-acquire the mutex before returning"
    );
    // SAFETY: locked by this test.
    unsafe { mutex.unlock() };
}

#[test]
fn condvar_wait_timeout_without_notify_returns_false() {
    let _guard = serial();
    let mutex = Mutex::new();
    let condvar = Condvar::new();
    mutex.lock();
    futex::reset(None); // word never changes -> spurious -> timeout
    let woken = unsafe { condvar.wait_timeout(&mutex, Duration::from_millis(1)) };
    assert!(!woken);
    assert!(
        !mutex.try_lock(),
        "Condvar::wait_timeout must re-acquire the mutex"
    );
    unsafe { mutex.unlock() };
}

// ---------------------------------------------------------------------------
// RwLock
// ---------------------------------------------------------------------------

#[test]
fn rwlock_reader_writer_and_downgrade() {
    let _guard = serial();
    futex::reset(None);
    let lock = RwLock::new();

    assert!(lock.try_read());
    assert!(lock.try_read());
    assert!(!lock.try_write(), "readers exclude writers");
    unsafe {
        lock.read_unlock();
        lock.read_unlock();
    }

    assert!(lock.try_write());
    // SAFETY: write-locked by this test.
    unsafe { lock.downgrade() };
    // After downgrade exactly one reader remains; additional readers may join.
    assert!(lock.try_read());
    assert!(!lock.try_write(), "downgraded lock is still read-locked");
    unsafe {
        lock.read_unlock();
        lock.read_unlock();
    }

    assert!(lock.try_write());
    unsafe { lock.write_unlock() };
}

// ---------------------------------------------------------------------------
// Once (including poisoning)
// ---------------------------------------------------------------------------

#[test]
fn once_runs_the_closure_exactly_once() {
    let once = Once::new();
    let mut calls = 0;
    once.call(false, &mut |_| calls += 1);
    once.call(false, &mut |_| calls += 1);
    once.call(false, &mut |_| calls += 1);
    assert_eq!(calls, 1);
    assert!(once.is_completed());
}

#[test]
fn once_poisoning_propagates_and_can_be_ignored() {
    let once = Once::new();
    // The first call runs, then its state is poisoned: no panic yet.
    once.call(false, &mut |state| state.inner.poison());
    assert!(!once.is_completed());

    // Normal callers see the poison as a panic.
    let second = catch_unwind(AssertUnwindSafe(|| {
        once.call(false, &mut |_| {});
    }));
    assert!(second.is_err(), "poison must be propagated");

    // Explicitly ignoring the poison completes the Once.
    once.call(true, &mut |_| {});
    assert!(once.is_completed());
}

// ---------------------------------------------------------------------------
// Parker (thread::park / unpark)
// ---------------------------------------------------------------------------

#[test]
fn parker_unpark_grants_a_token() {
    let _guard = serial();
    futex::reset(None);
    let mut slot = std::mem::MaybeUninit::<Parker>::uninit();
    // SAFETY: the memory is writable and uninitialized.
    unsafe { Parker::new_in_place(slot.as_mut_ptr()) };
    // SAFETY: `new_in_place` initialized it.
    let parker = unsafe { slot.assume_init() };
    let parker = std::pin::pin!(parker);

    // The token makes the first park return immediately.
    parker.as_ref().unpark();
    unsafe { parker.as_ref().park() };

    // No token: park_timeout must return after the (mocked) futex wait.
    let start = std::time::Instant::now();
    unsafe { parker.as_ref().park_timeout(Duration::from_millis(1)) };
    assert!(start.elapsed() < Duration::from_secs(5));
}

// ---------------------------------------------------------------------------
// Real futex backend against the rkos-sys mock kernel
// ---------------------------------------------------------------------------

use rkos_sys::errno::Errno;
use rkos_sys::nr;
use rkos_sys::syscall::mock;
use rkos_sys::time::Timespec;

use rkos_thread_pal_dev::pal_futex;

/// Recorded fake-kernel interaction.
#[derive(Default)]
struct KernelLog {
    /// Raw `(nr, args)` of every syscall.
    calls: Vec<(usize, [usize; 6])>,
    /// Scripted results for `futex(2)` calls (raw `i64`, `0` or `-errno`).
    futex_results: VecDeque<i64>,
    /// `(tv_sec, tv_nsec)` of every `futex` timeout argument.
    timeouts: Vec<(i64, i64)>,
    /// Fixed value returned by `clock_gettime`.
    now: Timespec,
}

static KERNEL: StdMutex<Option<KernelLog>> = StdMutex::new(None);

fn reset_kernel(futex_results: &[i64]) {
    let mut log = KERNEL.lock().unwrap_or_else(|e| e.into_inner());
    *log = Some(KernelLog {
        calls: Vec::new(),
        futex_results: futex_results.iter().copied().collect(),
        timeouts: Vec::new(),
        now: Timespec::new(100, 0),
    });
}

fn kernel_call(nr: usize, args: [usize; 6]) -> i64 {
    let mut guard = KERNEL.lock().unwrap_or_else(|e| e.into_inner());
    let log = guard.as_mut().expect("reset_kernel not called");
    log.calls.push((nr, args));
    match nr {
        nr::CLOCK_GETTIME => {
            // SAFETY: the wrapper passes a valid `&mut Timespec`.
            unsafe { *(args[1] as *mut Timespec) = log.now };
            0
        }
        nr::FUTEX => {
            if args[3] != 0 {
                // SAFETY: the wrapper passes a valid `&Timespec` timeout.
                let ts = unsafe { *(args[3] as *const Timespec) };
                log.timeouts.push((ts.tv_sec, ts.tv_nsec));
            }
            log.futex_results.pop_front().unwrap_or(0)
        }
        _ => -(Errno::ENOSYS.raw() as i64),
    }
}

/// Run `f` with the fake kernel installed; return `f`'s value.
fn with_kernel<T>(script: &[i64], f: impl FnOnce() -> T) -> T {
    let _serial = serial();
    reset_kernel(script);
    mock::set(kernel_call);
    let result = f();
    mock::clear();
    result
}

fn kernel_log() -> KernelLog {
    let mut guard = KERNEL.lock().unwrap_or_else(|e| e.into_inner());
    let log = guard.take().expect("kernel log missing");
    log
}

#[test]
fn futex_wait_returns_true_without_syscall_when_value_differs() {
    let word = AtomicU32::new(1);
    let woken = with_kernel(&[], || pal_futex::futex_wait(&word, 0, None));
    assert!(woken);
    assert!(kernel_log().calls.is_empty(), "no trap needed on mismatch");
}

#[test]
fn futex_wait_eagain_is_a_spurious_wakeup() {
    let word = AtomicU32::new(0);
    let woken = with_kernel(&[-(Errno::EAGAIN.raw() as i64)], || {
        pal_futex::futex_wait(&word, 0, None)
    });
    assert!(woken, "EAGAIN must be treated as 're-check the word'");
    let log = kernel_log();
    assert_eq!(log.calls.len(), 1);
    assert_eq!(log.calls[0].0, nr::FUTEX);
    assert_eq!(
        log.calls[0].1[1],
        (rkos_sys::abi::FUTEX_WAIT | rkos_sys::abi::FUTEX_PRIVATE_FLAG) as usize
    );
    assert_eq!(log.calls[0].1[2], 0, "expected value");
}

#[test]
fn futex_wait_timeout_is_relative_to_a_monotonic_deadline() {
    let word = AtomicU32::new(0);
    let woken = with_kernel(&[-(Errno::ETIMEDOUT.raw() as i64)], || {
        pal_futex::futex_wait(&word, 0, Some(Duration::from_secs(5)))
    });
    assert!(!woken, "ETIMEDOUT must report a timeout");
    let log = kernel_log();
    assert_eq!(log.timeouts, vec![(5, 0)]);
    let futex_call = log
        .calls
        .iter()
        .find(|(number, _)| *number == nr::FUTEX)
        .expect("futex trap");
    assert_eq!(futex_call.1[0], &word as *const AtomicU32 as usize);
}

#[test]
fn futex_wait_retries_on_eintr() {
    let word = AtomicU32::new(0);
    let woken = with_kernel(&[-(Errno::EINTR.raw() as i64), 0], || {
        pal_futex::futex_wait(&word, 0, Some(Duration::from_millis(10)))
    });
    assert!(woken, "a wake-up after EINTR wakes the caller");
    let log = kernel_log();
    let futex_calls = log.calls.iter().filter(|(number, _)| *number == nr::FUTEX).count();
    assert_eq!(futex_calls, 2, "EINTR must retry the trap");
}

#[test]
fn futex_wait_enosys_degrades_to_a_spurious_wakeup() {
    let word = AtomicU32::new(0);
    let woken = with_kernel(&[-(Errno::ENOSYS.raw() as i64)], || {
        pal_futex::futex_wait(&word, 0, None)
    });
    assert!(woken, "an unsupported futex must not hang the program");
}

#[test]
fn futex_wake_reports_whether_a_waiter_woke() {
    let word = AtomicU32::new(0);
    let woke_one = with_kernel(&[1], || pal_futex::futex_wake(&word));
    assert!(woke_one);
    let log = kernel_log();
    assert_eq!(log.calls[0].1[2], 1, "count = wake one");

    let woke_none = with_kernel(&[0], || pal_futex::futex_wake(&word));
    assert!(!woke_none);
}

#[test]
fn futex_wake_all_uses_i32_max() {
    let word = AtomicU32::new(0);
    with_kernel(&[0], || pal_futex::futex_wake_all(&word));
    let log = kernel_log();
    assert_eq!(log.calls[0].1[2], i32::MAX as usize);
    assert_eq!(
        log.calls[0].1[1],
        (rkos_sys::abi::FUTEX_WAKE | rkos_sys::abi::FUTEX_PRIVATE_FLAG) as usize
    );
}

// ---------------------------------------------------------------------------
// TLS layout
// ---------------------------------------------------------------------------

#[test]
fn tls_block_layout_is_usable() {
    use rkos_thread_pal_dev::tls_layout::{self, MAX_KEYS};
    assert_eq!(tls_layout::slot_offset(0), None);
    assert!(tls_layout::slot_offset(MAX_KEYS).is_none());
    let first = tls_layout::slot_offset(1).unwrap();
    let last = tls_layout::slot_offset(MAX_KEYS - 1).unwrap();
    assert_eq!(first % 8, 0);
    assert_eq!(last + 8, first + (MAX_KEYS - 1) * 8);
    assert!(last + 8 <= tls_layout::BLOCK_SIZE);
}
