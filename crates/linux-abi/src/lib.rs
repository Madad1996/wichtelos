//! Shared Linux ABI definitions (aarch64) for the rkos compatibility layer.
//!
//! This crate is deliberately dependency-free and `no_std`: it is the common
//! vocabulary used by the user-mode runner, the syscall table, the VFS glue and
//! the process layer. Every component may depend on it; it depends on nothing.
//!
//! - [`abi`]: syscall numbers, errno values, argument/result types
//! - [`usercopy`]: validated access to user memory (trait, implemented by the
//!   page-table aware runner)
//! - [`traits`]: the interfaces between syscalls, VFS and the process layer
#![cfg_attr(not(test), no_std)]

pub mod abi;
pub mod ioctl;
pub mod mmap;
pub mod poll;
pub mod socket;
pub mod traits;
pub mod usercopy;

pub use abi::{Errno, Syscall, SyscallArgs, SyscallResult, NR};
pub use socket::{CmsgHdr, IoVec, MsgHdr};
pub use traits::{Clock, Console, File, FileTable, MmapInfo, ProcessApi};
pub use usercopy::{UserMemory, UserPtr, UserSlice};
