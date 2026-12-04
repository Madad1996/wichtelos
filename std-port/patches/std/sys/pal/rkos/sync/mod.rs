//! rkos `sync/mod` PAL module.
//!
//! The synchronization primitives are the same futex-based algorithms Linux
//! uses (`sys/sync/{mutex,condvar,rwlock,once,thread_parking}/futex.rs`), with
//! the raw `futex(2)` calls replaced by [`rkos_sys::thread`]:
//!
//! * [`futex`] – the `Futex`/`SmallFutex` atomics plus `futex_wait`/`wake`,
//! * [`mutex`] – 3-state mutex (unlocked / locked / contended),
//! * [`condvar`] – notification counter + wait/timeout,
//! * [`rwlock`] – reader counter + writer queue with `downgrade`,
//! * [`once`] – 4-state init with poisoning,
//! * [`thread_parking`] – `thread::park`/`unpark`.
//!
//! Poisoning is not a PAL concern: `std::sync::Mutex` implements it on top of
//! these raw primitives, and `Once`'s poisoning state machine lives in
//! [`once`]. The primitives are safe to use from multiple threads only once
//! the kernel provides `clone(CLONE_VM)` + `futex`; until then they behave
//! correctly in the single-threaded fallback (no contention ever occurs).

pub mod condvar;
pub mod futex;
pub mod mutex;
pub mod once;
pub mod rwlock;
pub mod thread_parking;

pub use condvar::Condvar;
pub use futex::{Futex, Primitive, SmallFutex, SmallPrimitive};
pub use mutex::Mutex;
pub use once::{Once, OnceState};
pub use rwlock::RwLock;
pub use thread_parking::Parker;
