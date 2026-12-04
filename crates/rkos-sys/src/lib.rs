//! `rkos-sys`: freestanding syscall wrappers for the rkos Linux-ABI userland.
//!
//! This crate is the only place that knows how an EL0 program talks to the
//! rkos kernel: the number goes into `x8`, arguments into `x0..x5`, `svc #0`
//! traps, the result comes back in `x0` as `>= 0` on success or `-errno`.
//!
//! It is deliberately **`no_std`, allocation-free and libc-free**:
//!
//! * [`syscall`] – raw entry points (`syscall0`..`syscall6`) and `cvt`
//!   helpers plus the host mock dispatcher,
//! * [`errno`] – [`Errno`](errno::Errno) and [`Result`](errno::Result),
//! * [`nr`] – Linux AArch64 syscall numbers dispatched by rkos,
//! * [`abi`] – `O_*`, `AT_*`, `PROT_*`, `MAP_*`, `FUTEX_*`, socket constants,
//! * typed wrappers: [`fs`], [`mm`], [`process`], [`time`], [`thread`], [`net`].
//!
//! Host builds route every syscall through [`syscall::mock`], so the wrappers
//! can be tested with `cargo test` on x86_64 (see `tests/host.rs`).

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![allow(clippy::missing_safety_doc)]

pub mod abi;
pub mod errno;
pub mod fs;
pub mod mem;
pub mod mm;
pub mod net;
pub mod nr;
pub mod process;
pub mod syscall;
pub mod thread;
pub mod time;

pub use errno::{Errno, Result};
pub use fs::RawFd;
pub use syscall::{cvt, cvt_i64, cvt_unit, syscall0, syscall1, syscall2, syscall3, syscall4, syscall5, syscall6};

/// Crate version reported by `std::env::consts` / diagnostics.
pub const VERSION: &str = "0.1.0";

/// The rkos syscall ABI revision implemented by this crate.
pub const ABI_REVISION: u32 = 1;
