//! Host-side shim for the rkos std thread/sync/TLS PAL (`std-thread`).
//!
//! The PAL files under `../patches/std/sys/pal/rkos/` are compiled **verbatim**
//! here. They refer to `std`-internal paths (`crate::sync::atomic`,
//! `crate::sys::sync::futex`, `crate::time::Duration`, ...) which this crate
//! maps onto host stand-ins:
//!
//! * `sync::atomic`, `cell`, `hint`, `pin`, `time` → the real host `std` /
//!   `core` types,
//! * `sys::sync::futex` → a deterministic, hookable futex state machine. Tests
//!   install a `fn(addr, expected)` that plays "the other thread" (for example
//!   storing `UNLOCKED` while a mutex is contended), so the blocking paths of
//!   `Mutex`, `Condvar`, `RwLock`, `Once` and `Parker` run without spawning OS
//!   threads and without timing flakiness,
//! * `pal_futex` → the real rkos futex backend driven by `rkos-sys`'s host
//!   mock dispatcher, so the EAGAIN/ETIMEDOUT/EINTR/ENOSYS mapping and the
//!   timeout arithmetic are tested against a scripted kernel.
//!
//! The TLS block layout (`thread_local/layout.rs`) is pure arithmetic and is
//! included directly; its `#[cfg(test)]` tests run with `cargo test`.

pub mod cell {
    pub use core::cell::Cell;
}
pub mod hint {
    pub use core::hint::spin_loop;
}
pub mod pin {
    pub use core::pin::Pin;
}
pub mod time {
    pub use std::time::Duration;
}

pub mod sync {
    pub use core::sync::atomic;

    /// The subset of `std::sync::once::OnceExclusiveState` the PAL's poisoning
    /// state machine uses.
    pub mod once {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum OnceExclusiveState {
            Incomplete,
            Poisoned,
            Complete,
        }
    }

    /// Host stand-in for `std::sync::OnceState` (same shape: the PAL builds it
    /// and hands it to the user callback).
    pub struct OnceState {
        pub inner: crate::sys::sync::once::OnceState,
    }
}

// The PAL primitive files are declared at the crate root; a `#[path]` inside a
// nested module would resolve against the virtual module directory.
#[path = "../../patches/std/sys/pal/rkos/sync/mutex.rs"]
pub mod pal_mutex;
#[path = "../../patches/std/sys/pal/rkos/sync/condvar.rs"]
pub mod pal_condvar;
#[path = "../../patches/std/sys/pal/rkos/sync/rwlock.rs"]
pub mod pal_rwlock;
#[path = "../../patches/std/sys/pal/rkos/sync/once.rs"]
pub mod pal_once;
#[path = "../../patches/std/sys/pal/rkos/sync/thread_parking.rs"]
pub mod pal_thread_parking;

pub mod sys {
    pub mod sync {
        pub use crate::pal_condvar as condvar;
        pub use crate::pal_mutex as mutex;
        pub use crate::pal_once as once;
        pub use crate::pal_rwlock as rwlock;
        pub use crate::pal_thread_parking as thread_parking;

        pub use mutex::Mutex;
        pub use once::{Once, OnceState};

        /// Deterministic futex backend for the host tests.
        pub mod futex {
            use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
            use std::sync::Mutex as StdMutex;

            pub type Futex = AtomicU32;
            pub type Primitive = u32;
            pub type SmallFutex = AtomicU32;
            pub type SmallPrimitive = u32;

            /// Called by `futex_wait` before the wait "blocks"; the test hook
            /// can mutate the futex to simulate another thread.
            pub type Hook = fn(addr: usize, expected: u32);

            static HOOK: StdMutex<Option<Hook>> = StdMutex::new(None);
            /// Number of `futex_wake`/`futex_wake_all` calls.
            pub static WAKES: AtomicUsize = AtomicUsize::new(0);
            /// Return value of `futex_wake`.
            pub static WAKE_SUCCEEDS: AtomicBool = AtomicBool::new(true);

            /// Install (or clear) the contention hook and reset the counters.
            pub fn reset(hook: Option<Hook>) {
                let mut slot = HOOK.lock().unwrap_or_else(|e| e.into_inner());
                *slot = hook;
                WAKES.store(0, Ordering::SeqCst);
                WAKE_SUCCEEDS.store(true, Ordering::SeqCst);
            }

            /// Number of wake calls since [`reset`].
            pub fn wake_count() -> usize {
                WAKES.load(Ordering::SeqCst)
            }

            pub fn futex_wait(
                futex: &AtomicU32,
                expected: u32,
                _timeout: Option<std::time::Duration>,
            ) -> bool {
                let hook = *HOOK.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(hook) = hook {
                    hook(futex as *const AtomicU32 as usize, expected);
                }
                // Woken iff the word changed (or the hook changed it).
                futex.load(Ordering::Relaxed) != expected
            }

            pub fn futex_wake(_futex: &AtomicU32) -> bool {
                WAKES.fetch_add(1, Ordering::SeqCst);
                WAKE_SUCCEEDS.load(Ordering::SeqCst)
            }

            pub fn futex_wake_all(_futex: &AtomicU32) {
                WAKES.fetch_add(1, Ordering::SeqCst);
            }
        }
    }
}

// The real PAL futex backend, compiled against `rkos-sys`'s host mock
// dispatcher.
#[path = "../../patches/std/sys/pal/rkos/sync/futex.rs"]
pub mod pal_futex;

// Pure TLS layout arithmetic (keyed TLS block, slot offsets, alignment).
#[path = "../../patches/std/sys/pal/rkos/thread_local/layout.rs"]
pub mod tls_layout;
