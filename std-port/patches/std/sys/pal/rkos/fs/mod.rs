//! rkos implementation of `std/sys/fs` (the filesystem PAL).
//!
//! Modelled after `library/std/src/sys/fs/unix.rs`, but every operation goes
//! through [`rkos_sys`] instead of `libc`:
//!
//! * `File` – `openat`/`read`/`write`/`close`/`lseek`/`fsync`/`fstat`
//! * `OpenOptions` – the Unix read/write/append/create/truncate/create_new
//!   logic with `O_CLOEXEC`/`O_NOFOLLOW`/`O_NONBLOCK`
//! * `FileAttr`/`FilePermissions`/`FileType`/`FileTimes` – the AArch64
//!   `struct stat` subset
//! * `ReadDir`/`DirEntry`/`Dir`/`DirBuilder` – `getdents64` and the `*at`
//!   syscalls
//! * `stat`/`lstat`/`readdir`/`unlink`/`rmdir`/`rename`/`link`/`symlink`/
//!   `readlink`/`canonicalize`/`copy`/`remove_dir_all`/`exists`
//!
//! Kernel gaps are *not* hidden: a syscall the rkos kernel does not dispatch
//! yet returns `ENOSYS` from `rkos_sys`, which becomes
//! `io::ErrorKind::Unsupported` via the `sys::io` error table. The current
//! gaps (see `docs/STD-PORT.md`) are `fstat`/`newfstatat`, `mkdirat`,
//! `unlinkat`, `renameat`, `fsync`, `fchmod(at)`, `readlinkat`, `linkat`,
//! `symlinkat`, `chdir`/`getcwd` and `utimensat`.

pub(crate) mod consts;
mod attr;
mod dir;
pub mod dirent;
mod errno;
mod file;
mod open_options;
mod ops;
pub mod stat;

pub use self::attr::{FileAttr, FilePermissions, FileTimes, FileType};
pub use self::errno::kind as errno_kind;
pub use self::dir::{Dir, DirBuilder, DirEntry, ReadDir};
pub use self::file::File;
pub use self::open_options::OpenOptions;
pub use self::ops::{
    canonicalize, copy, current_dir, exists, link, lstat, readdir, readlink, remove_dir_all,
    rename, rename_noreplace, rmdir, set_current_dir, set_perm, set_perm_nofollow, set_times,
    set_times_nofollow, stat, symlink, temp_dir, unlink,
};
