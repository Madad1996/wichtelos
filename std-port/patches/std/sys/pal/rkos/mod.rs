//! rkos platform abstraction layer for `std`.
//!
//! rkos is a freestanding AArch64 OS with its **own syscall ABI that reuses
//! Linux syscall numbers** but no libc. The PAL therefore bypasses `libc` and
//! talks to the kernel through [`rkos_sys`] (raw `svc #0`).
//!
//! Layout (mirrors the module split of `sys/pal/unix`):
//!
//! | module | owner | contents |
//! |---|---|---|
//! | [`common`] | std-core | `init`, `cleanup`, `abort_internal` |
//! | [`args`] | std-core | `argv` from the initial stack |
//! | [`env`] | std-core | `envp` from the initial stack |
//! | [`stdio`] | std-core | fd 0/1/2 over `read`/`write` |
//! | [`alloc`] | std-core | `System` on `mmap`/`munmap` |
//! | [`os`] | std-core | `exit`, ids, `uname` |
//! | [`io_error`] | std-core | errno → `io::ErrorKind` |
//! | [`fs`] | std-fs | file system |
//! | [`time`], [`process`], [`random`] | std-time | clocks, `Command`, `getrandom` |
//! | [`net`], [`termios`] | std-net | sockets, tty |
//! | [`thread`], [`sync`], [`thread_local`] | std-thread | threads, futex, TLS |
//!
//! M1 is single-threaded (`singlethread: true` in the target spec, no
//! `clone`/`futex` in the kernel yet); the thread/sync modules are wired but
//! may fall back to their `no_threads` implementations.

#![allow(nonstandard_style)]

use crate::io;

pub mod alloc;
pub mod args;
pub mod common;
pub mod env;
pub mod io_error;
pub mod os;
pub mod stdio;

// Modules owned by the parallel std port workstreams. They are declared here
// so the dispatch patches in `sys/<subsystem>/mod.rs` can re-export from a
// single, stable path.
pub mod fs;
pub mod net;
pub mod process;
pub mod random;
pub mod sync;
pub mod termios;
pub mod thread;
pub mod thread_local;
pub mod time;

pub use common::*;

/// Translate a raw syscall result: `>= 0` is a value, `< 0` is `-errno`.
///
/// rkos (like Linux on AArch64) reports errors as negative errno values, so
/// this differs from the unix PAL's `IsMinusOne` helper. All PAL call sites
/// use this signature.
#[inline]
pub fn cvt(ret: isize) -> io::Result<usize> {
    if ret < 0 {
        Err(io::Error::from_raw_os_error((-ret) as i32))
    } else {
        Ok(ret as usize)
    }
}

/// Retry `f` on `EINTR` (used by `read`/`write`/`wait` style loops).
#[inline]
pub fn cvt_r<T, F>(mut f: F) -> io::Result<T>
where
    T: From<usize>,
    F: FnMut() -> isize,
{
    loop {
        match cvt(f()) {
            Err(ref e) if e.kind() == io::ErrorKind::Interrupted => {}
            Ok(value) => return Ok(value.into()),
            Err(other) => return Err(other),
        }
    }
}

/// `0` means success, a positive errno means failure (for helpers that return
/// the errno directly instead of `-errno`).
#[inline]
pub fn cvt_nz(errno: i32) -> io::Result<()> {
    if errno == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(errno))
    }
}
