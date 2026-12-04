//! Linux syscall table for the rkos aarch64 compatibility layer.
//!
//! The crate is deliberately platform independent: it only talks to the traits
//! from [`rkos_linux_abi`] ([`rkos_linux_abi::UserMemory`],
//! [`rkos_linux_abi::FileTable`], [`rkos_linux_abi::Console`],
//! [`rkos_linux_abi::ProcessApi`]) and never touches MMIO, page tables or
//! kernel types. The kernel can therefore link exactly this code into the EL1
//! image and the same code can be tested on the host (`cargo test` in this
//! directory).
//!
//! Scope:
//!
//! * memory syscalls: `brk`, `mmap`, `munmap`, `mprotect`, `mremap` and the
//!   `madvise`/`msync`/`mlock`/`munlock` no-ops ([`mem`]),
//! * basic syscalls BusyBox/musl need during startup: `read`/`write`,
//!   `exit`/`exit_group`, ids, `uname`, clocks, `getrandom`, `futex`, `ioctl`,
//!   `fcntl`, `dup`, signals, `sysinfo`, ... ([`misc`]),
//! * a small number of file syscalls that only delegate to
//!   [`rkos_linux_abi::FileTable`] (`openat`, `close`, `lseek`).
//!
//! Design rules:
//!
//! * **No allocation on the syscall path.** The only buffers are small stack
//!   scratch buffers; the optional `alloc` dependency is only there so later
//!   syscalls (path handling, `execve`) can use it without a crate change.
//! * **No panics.** Every size and address is validated with checked
//!   arithmetic first; slicing is done with fixed-size buffers only.
//! * **No direct user memory access.** Pointers are dereferenced exclusively
//!   through [`rkos_linux_abi::UserMemory`], which returns [`rkos_linux_abi::Errno::Fault`]
//!   for unmapped ranges.
//! * Unknown syscall numbers return [`rkos_linux_abi::Errno::NoSys`]
//!   (never panic).
#![no_std]
#![forbid(unsafe_code)]

// Kept for upcoming syscalls (paths/exec); today the syscall path is
// allocation-free, so the crate does not actually call into the allocator.
#[allow(unused_extern_crates)]
extern crate alloc;

pub mod dispatch;
pub mod event;
pub mod mem;
pub mod misc;
pub mod net;
pub mod process;
pub mod socket;

pub use dispatch::{dispatch, SyscallCtx};
pub use mem::{HEAP_BASE, HEAP_END, HEAP_MAX, USER_MMAP_BASE, USER_MMAP_END, USER_SPACE_MAX};
