//! rkos platform abstraction layer for `std` (core snapshot).
//!
//! This is the `--core` subset owned by the std-core workstream: runtime
//! init, args/env, stdio, the `System` allocator, `exit` and errno mapping.
//! The full overlay in `std-port/patches/` adds fs, time, process, random,
//! net/termios and threads/sync from the parallel workstreams.

#![allow(nonstandard_style)]

use crate::io;

pub mod alloc;
pub mod args;
pub mod common;
pub mod env;
pub mod io_error;
pub mod os;
pub mod random;
pub mod stdio;

pub use common::*;

pub fn cvt(ret: isize) -> io::Result<usize> {
    if ret < 0 {
        Err(io::Error::from_raw_os_error((-ret) as i32))
    } else {
        Ok(ret as usize)
    }
}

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

pub fn cvt_nz(errno: i32) -> io::Result<()> {
    if errno == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(errno))
    }
}
