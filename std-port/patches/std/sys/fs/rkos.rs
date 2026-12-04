//! `target_os = "rkos"` dispatch shim for `sys/fs`.
//!
//! The implementation lives in `crate::sys::pal::rkos::fs`; this file only
//! re-exports it (and the platform user-directory types required by
//! `fs::HomeDirs`/`fs::MediaDirs`).

pub use crate::sys::pal::rkos::fs::*;

// rkos is not `target_family = "unix"` (it has no libc); use the neutral
// user-directory types from `sys/fs/common.rs`.
#[cfg(not(target_family = "unix"))]
pub use crate::sys::fs::common::{ExtraHomeDirs, ExtraMediaDirs};

#[cfg(target_family = "unix")]
pub use crate::os::unix::fs::dirs::{ExtraHomeDirs, ExtraMediaDirs};
