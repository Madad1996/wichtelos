//! `rkos-usermode`: the EL0 user-mode runner of rkos.
//!
//! This crate is the bridge between "the kernel runs at EL1" and "a Linux
//! binary runs at EL0":
//!
//! - [`space`]: a per-process address space with its **own** TTBR0 page tables
//!   (4 KiB granule, 4 levels, 48-bit VA), `map`/`unmap`/`translate`,
//!   `activate`, plus the [`rkos_linux_abi::UserMemory`] implementation.
//! - [`elf`]: a defensive ELF64 loader for `ET_EXEC` and static `ET_DYN`
//!   (PIE) AArch64 binaries, including `R_AARCH64_RELATIVE`.
//! - [`context`]: the saved EL0 register context and the `eret` entry path.
//! - [`entry`]: the EL0 exception vector, the SVC bridge
//!   (`rkos_usermode_svc`) and [`entry::run_until_exit`].
//! - [`stack`]: a Linux-style initial stack (argc/argv/envp/auxv).
//! - [`syscall`]: the pluggable [`syscall::SyscallHandler`] and a small
//!   [`syscall::BasicSyscalls`] handler.
//!
//! Everything here is `no_std` + `alloc` and allocation-free on the hot path
//! except for page tables and the initial stack. Malformed ELF files and bad
//! user addresses return errors; they never panic.
//!
//! ## Kernel integration (exact signatures)
//!
//! The runner installs its own EL0 exception vector while a process runs, so
//! the only mandatory kernel-side change is starting a process:
//!
//! ```rust,ignore
//! // one line, where the kernel wants to run a user binary:
//! let r = rkos_usermode::entry::run_until_exit(&mut space, &ctx, &mut handler);
//! ```
//!
//! If the kernel prefers to keep its own `VBAR_EL1` and dispatch from
//! `rkos_arch::vectors::exception_handler`, it may instead call the exported
//! hook at the top of that handler (before the register dump):
//!
//! ```rust,ignore
//! rkos_usermode::entry::rkos_usermode_svc(frame as *const _ as *mut u64);
//! ```
//!
//! Both functions are documented in [`entry`]. Nothing else in the kernel,
//! `rkos-arch`, `rkos-mm` or the drivers has to change.
#![no_std]
// Host test builds intentionally leave the AArch64-only entry/page-table paths unused.
#![cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
#![deny(unsafe_op_in_unsafe_fn)]
#![allow(clippy::missing_safety_doc)]

extern crate alloc;

pub mod context;
pub mod devices;
pub mod elf;
pub mod entry;
pub mod frame;
pub mod space;
pub mod stack;
pub mod syscall;

pub use context::{UserContext, SPSR_EL0T};
pub use devices::{FbInfo, FbMode, InputEvent, InputQueue, InputSource, FB0_FD, FBIOFLUSH, FBIOGETINFO, FBIOSETMODE, FBIOGETMODE, INPUT0_FD, SND0_FD};
pub use elf::{load, LoadedImage};
pub use entry::{run_until_exit, RunResult};
pub use space::{
    MapError, MapFlags, MemKind, UserSpace, HEAP_BASE, PAGE_SIZE, STACK_SIZE, STACK_TOP, USER_MAX,
    USER_MIN,
};
pub use syscall::{BasicSyscalls, ExecContext, SyscallHandler};

/// Crate version, useful in the kernel self-test banner.
pub const VERSION: &str = "0.1.0";

/// Resume PC after a process left EL0 because a syscall blocked.
///
/// [`RunResult::is_blocked`] also covers a cooperative quantum yield: the
/// syscall already completed, the handler stored `x0 = result`, and the saved
/// PC points *after* the `svc`. Re-executing it would duplicate side effects
/// (a file `read` would consume the next block and drop the bytes it already
/// copied). Only a real blocking syscall is retried at its `svc` instruction.
///
/// Returns `None` when the syscall must not be re-executed, `Some(svc_pc)`
/// when it must be retried.
pub fn blocked_resume_pc(pc: u64, quantum_yield: bool) -> Option<u64> {
    if quantum_yield {
        None
    } else {
        Some(pc.saturating_sub(4))
    }
}
