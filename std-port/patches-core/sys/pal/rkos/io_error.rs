//! errno → `std::io::ErrorKind` mapping for rkos.
//!
//! The rkos kernel returns Linux `-errno` values, so the mapping is the same
//! as on Linux; only the transport differs.

use crate::fmt;
use crate::io;

/// No global `errno`: every PAL call site converts its own `-errno` value.
pub fn errno() -> i32 {
    0
}

/// `EINTR` is the only errno that `read`/`write` loops retry.
pub fn is_interrupted(code: i32) -> bool {
    code == 4
}

/// Map a Linux errno to the closest stable [`io::ErrorKind`].
pub fn decode_error_kind(code: i32) -> io::ErrorKind {
    use io::ErrorKind::*;
    match code {
        1 => PermissionDenied,     // EPERM
        2 => NotFound,             // ENOENT
        4 => Interrupted,          // EINTR
        5 => Uncategorized,        // EIO
        9 => Uncategorized,        // EBADF
        11 => WouldBlock,          // EAGAIN
        12 => OutOfMemory,         // ENOMEM
        13 => PermissionDenied,    // EACCES
        14 => Uncategorized,       // EFAULT
        16 => ResourceBusy,        // EBUSY
        17 => AlreadyExists,       // EEXIST
        20 => NotADirectory,       // ENOTDIR
        21 => IsADirectory,        // EISDIR
        22 => InvalidInput,        // EINVAL
        24 => Uncategorized,       // EMFILE
        26 => ExecutableFileBusy,  // ETXTBSY
        27 => FileTooLarge,        // EFBIG
        28 => StorageFull,         // ENOSPC
        29 => NotSeekable,         // ESPIPE
        30 => ReadOnlyFilesystem,  // EROFS
        32 => BrokenPipe,          // EPIPE
        38 => Unsupported,         // ENOSYS
        71 => InvalidData,         // EPROTO
        75 => FileTooLarge,        // EOVERFLOW
        88 => Uncategorized,       // ENOTSOCK
        89 => Uncategorized,       // EDESTADDRREQ
        90 => Uncategorized,       // EMSGSIZE
        93 => Unsupported,         // EPROTONOSUPPORT
        94 => Unsupported,         // ESOCKTNOSUPPORT
        95 => Unsupported,         // ENOTSUP
        97 => Unsupported,         // EAFNOSUPPORT
        98 => AddrInUse,           // EADDRINUSE
        99 => AddrNotAvailable,    // EADDRNOTAVAIL
        100 => NetworkDown,        // ENETDOWN
        101 => NetworkUnreachable, // ENETUNREACH
        103 => ConnectionAborted,  // ECONNABORTED
        104 => ConnectionReset,    // ECONNRESET
        105 => Uncategorized,      // ENOBUFS
        106 => Uncategorized,      // EISCONN
        107 => NotConnected,       // ENOTCONN
        110 => TimedOut,           // ETIMEDOUT
        111 => ConnectionRefused,  // ECONNREFUSED
        112 => HostUnreachable,    // EHOSTDOWN
        113 => HostUnreachable,    // EHOSTUNREACH
        114 => InProgress,         // EALREADY
        115 => InProgress,         // EINPROGRESS
        _ => Uncategorized,
    }
}

/// Format an errno for `io::Error`'s `Display`.
pub fn format_error(errno: i32, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    fmt::Display::fmt(&rkos_sys::Errno::from_raw(errno), f)
}
