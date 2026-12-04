//! `errno` -> [`io::Error`] conversion for the rkos PAL.
//!
//! `rkos_sys` reports failures as [`rkos_sys::errno::Errno`] (a positive Linux
//! error number). The PAL keeps the number in the `io::Error` so
//! `raw_os_error()` survives; `kind()` is provided by the std `sys::io`
//! `decode_error_kind` table (the mapping below is the reference for it).

use crate::io;
use rkos_sys::errno::Errno;

/// Build an [`io::Error`] from a Linux error number, preserving the value.
pub fn error(errno: Errno) -> io::Error {
    io::Error::from_raw_os_error(errno.raw())
}

/// Convert a `rkos_sys` result to an [`io::Result`].
pub fn cvt<T>(result: rkos_sys::Result<T>) -> io::Result<T> {
    result.map_err(error)
}

/// The retry-on-`EINTR` variant used by blocking open/close paths.
pub fn cvt_r<T>(mut f: impl FnMut() -> rkos_sys::Result<T>) -> io::Result<T> {
    loop {
        match f() {
            Ok(value) => return Ok(value),
            Err(Errno::EINTR) => continue,
            Err(error) => return Err(self::error(error)),
        }
    }
}

/// A fixed `ENOSYS` error for kernel calls rkos does not implement yet.
pub fn enosys() -> io::Error {
    error(Errno::ENOSYS)
}

/// A fixed `EINVAL` error.
pub fn einval() -> io::Error {
    error(Errno::from_raw(22))
}

/// Reference mapping from Linux `errno` to [`io::ErrorKind`].
///
/// This mirrors what `std/sys/io`'s `decode_error_kind` must return for rkos;
/// the host tests pin the mapping.
pub fn kind(errno: i32) -> io::ErrorKind {
    use io::ErrorKind::*;
    match errno {
        1 => PermissionDenied,          // EPERM
        2 => NotFound,                  // ENOENT
        3 => Uncategorized,             // ESRCH
        4 => Interrupted,               // EINTR
        5 => InputOutputError,          // EIO
        6 => Uncategorized,             // ENXIO
        7 => ArgumentListTooLong,       // E2BIG
        8 => Uncategorized,             // ENOEXEC
        9 => Uncategorized,             // EBADF
        10 => Uncategorized,            // ECHILD
        11 => WouldBlock,               // EAGAIN
        12 => OutOfMemory,              // ENOMEM
        13 => PermissionDenied,         // EACCES
        14 => Uncategorized,            // EFAULT
        16 => ResourceBusy,             // EBUSY
        17 => AlreadyExists,            // EEXIST
        18 => CrossesDevices,           // EXDEV
        19 => Uncategorized,            // ENODEV
        20 => NotADirectory,            // ENOTDIR
        21 => IsADirectory,             // EISDIR
        22 => InvalidInput,             // EINVAL
        23 => Uncategorized,            // ENFILE
        24 => TooManyOpenFiles,         // EMFILE
        25 => Uncategorized,            // ENOTTY
        26 => ExecutableFileBusy,       // ETXTBSY
        27 => FileTooLarge,             // EFBIG
        28 => StorageFull,              // ENOSPC
        29 => NotSeekable,              // ESPIPE
        30 => ReadOnlyFilesystem,       // EROFS
        31 => TooManyLinks,             // EMLINK
        32 => BrokenPipe,               // EPIPE
        34 => InvalidInput,             // ERANGE
        36 => InvalidFilename,          // ENAMETOOLONG
        38 => Unsupported,              // ENOSYS
        39 => DirectoryNotEmpty,        // ENOTEMPTY
        40 => FilesystemLoop,           // ELOOP
        75 => FileTooLarge,             // EOVERFLOW
        88 => Uncategorized,            // ENOTSOCK
        95 => Unsupported,              // EOPNOTSUPP
        110 => TimedOut,                // ETIMEDOUT
        114 => InProgress,              // EALREADY
        115 => InProgress,              // EINPROGRESS
        122 => QuotaExceeded,           // EDQUOT
        125 => Uncategorized,           // ECANCELED
        _ => Uncategorized,
    }
}
