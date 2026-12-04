//! Thread-local storage for rkos.
//!
//! The rkos target does **not** set `target_thread_local`: the kernel does not
//! reserve an ELF TLS segment per EL0 thread, so `std` compiles the key-based
//! implementation (`sys/thread_local/os.rs`) and this module supplies its OS
//! primitives.
//!
//! ## Design
//!
//! * Every thread owns one `mmap`ed page, the **TLS block**. Its address is
//!   stored in `TPIDR_EL0`, so `get`/`set` are one `mrs`/`msr` plus one load or
//!   store — no syscall on the hot path.
//! * A **key** is a process-wide integer from a monotonic counter
//!   (`create`/`destroy` in [`key`]). The counter never recycles keys, which
//!   makes a stale key harmless and lets destructor slots stay stable.
//! * `std`'s `os.rs` stores one heap pointer per key and registers a
//!   destructor. [`key::run_dtors`] runs all destructors in rounds when the
//!   thread exits (called from [`crate::sys::pal::rkos::thread`]); the extra
//!   round is what lets the std guard key defer `rt::thread_cleanup` until all
//!   ordinary thread-local values are gone.
//! * The block layout (page, magic, slot offsets) is pure arithmetic in
//!   [`layout`] and is unit-tested on the host.
//!
//! ## Stack guard
//!
//! There is no per-thread guard-page bookkeeping here: thread stacks reserve a
//! `PROT_NONE` guard page in `thread.rs`, and the main thread's stack is
//! provided by the loader.
//!
//! ## Destructors
//!
//! Supported for spawned threads. The main thread's TLS destructors are not run
//! at process exit, matching Linux (where they would only run on
//! `pthread_exit`); `std::rt::cleanup` still flushes stdout and flushes the
//! shared libraries' teardown.

pub mod key;
pub mod layout;

pub use key::{alloc_block, free_block, init_thread, run_dtors};
