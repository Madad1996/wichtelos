//! FAT32 filesystem module for rkos (`fat32.ko`).
//!
//! The FAT implementation is self-contained and has no dependency on the VFS
//! framework; it exposes an inode-based [`Fs`] core for host tests and the
//! module adapter below. At runtime the adapter
//!
//! 1. receives the [`KernelApi`],
//! 2. opens the data block device (`"disk0"`) through [`BlockApi`],
//! 3. mounts the FAT image in memory,
//! 4. registers the [`FsOps`] table as `"fat32"`.
//!
//! The VFS framework opens paths relative to the mounted filesystem and never
//! sees FAT structures.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

mod block;
mod fat;
mod path;
mod support;

pub use block::{BlockDevice, MemBlockDevice};
pub use fat::FatFs;
pub use support::{DirEntry, Errno, FileKind, FileStat, Fs, Inode, ROOT_INO, S_IFDIR, S_IFMT, S_IFREG};

// The module glue is only compiled for the bare-metal AArch64 target; host
// builds (tests) use the core through `Fs`.
#[cfg(all(not(test), target_arch = "aarch64", target_os = "none"))]
mod module_impl;
#[cfg(all(not(test), target_arch = "aarch64", target_os = "none"))]
pub use module_impl::{module_exit, module_init, rkos_module_header, FSOPS};
