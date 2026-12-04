//! `mmap(2)` constants shared by the syscall table, the VFS and the runner.

/// Page may be read.
pub const PROT_NONE: u64 = 0;
/// Page may be read.
pub const PROT_READ: u64 = 1;
/// Page may be written.
pub const PROT_WRITE: u64 = 2;
/// Page may be executed.
pub const PROT_EXEC: u64 = 4;

/// Shared mapping (required for device windows such as `/dev/fb0`).
pub const MAP_SHARED: u64 = 0x01;
/// Private mapping.
pub const MAP_PRIVATE: u64 = 0x02;
/// Interpret the address argument as the exact address.
pub const MAP_FIXED: u64 = 0x10;
/// Anonymous (zero-filled) mapping.
pub const MAP_ANONYMOUS: u64 = 0x20;
/// Like [`MAP_FIXED`], but do not replace an existing mapping.
pub const MAP_FIXED_NOREPLACE: u64 = 0x100_000;
