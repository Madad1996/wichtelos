//! Read-only filesystem view for the shell.
//!
//! The interactive shell owns a small, writable [`crate::ramfs::RamFs`] for its
//! working state. On a real boot there is a second, much more interesting
//! filesystem: the initramfs with the userland (`/bin/busybox`, `/etc`, ...).
//! That image is immutable and lives in RAM for the whole lifetime of the
//! system.
//!
//! Instead of pulling the initramfs parser (or the VFS) into this crate, the
//! platform implements [`ReadOnlyFs`] for its own view and hands a
//! `&'static` reference to the shell via
//! [`crate::ShellContext::initramfs`]. The shell then looks paths up in the
//! initramfs first and falls back to the RAMFS, so `ls /bin` shows the real
//! userland while `/home` and `/tmp` stay writable.
//!
//! # Path conventions
//!
//! Every path passed to the trait is absolute and normalised: no `.`/`..`
//! components, no trailing slash (except for the root `/` itself). Callers
//! resolve relative paths with [`crate::ramfs::RamFs::resolve`] before asking
//! the view anything, so implementations never need their own path logic.
//!
//! `list` returns the *immediate* children of a directory as plain names
//! (without slashes). The order is irrelevant; the shell sorts entries for
//! display. `read` returns `None` for directories and missing paths, `size`
//! returns `None` for directories and missing paths.

use alloc::string::String;
use alloc::vec::Vec;

/// An immutable filesystem the shell can read from (the initramfs).
///
/// Implementations must be `Send + Sync` because the view is shared as a
/// `&'static dyn ReadOnlyFs` across the shell, the desktop terminal and the
/// kernel. The lifetime of [`Self::read`]'s result is tied to `&self`, so an
/// implementation backed by a static image can return `&'static [u8]`.
pub trait ReadOnlyFs: Send + Sync {
    /// Whether `path` exists and is a directory.
    fn is_dir(&self, path: &str) -> bool;

    /// Names of the immediate children of the directory `dir`.
    ///
    /// Returns an empty vector for non-directories.
    fn list(&self, dir: &str) -> Vec<String>;

    /// Contents of the regular file `path`, or `None`.
    fn read<'a>(&'a self, path: &str) -> Option<&'a [u8]>;

    /// Size of the regular file `path` in bytes, or `None`.
    fn size(&self, path: &str) -> Option<u64>;
}
