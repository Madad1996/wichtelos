//! Standard streams on rkos: fd 0 = stdin, fd 1 = stdout, fd 2 = stderr.
//!
//! The kernel console is reached through the normal `read`/`write` syscalls;
//! there is no buffering layer, so `flush` is a no-op and writes are visible
//! immediately (important for the serial log and the QEMU evidence runs).

#![allow(dead_code)]

use crate::io::{self, IoSlice, IoSliceMut};

/// Raw descriptors of the standard streams.
const STDIN_FILENO: i32 = 0;
const STDOUT_FILENO: i32 = 1;
const STDERR_FILENO: i32 = 2;

/// Error returned by the kernel for a closed descriptor.
const EBADF: i32 = 9;

pub struct Stdin;
pub struct Stdout;
pub struct Stderr;

impl Stdin {
    pub const fn new() -> Stdin {
        Stdin
    }
}

impl io::Read for Stdin {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        rkos_sys::fs::read(STDIN_FILENO, buf).map_err(errno_error)
    }

    #[inline]
    fn read_vectored(&mut self, bufs: &mut [IoSliceMut<'_>]) -> io::Result<usize> {
        match bufs.iter_mut().find(|b| !b.is_empty()) {
            Some(buf) => self.read(buf),
            None => Ok(0),
        }
    }

    #[inline]
    fn is_read_vectored(&self) -> bool {
        false
    }
}

impl Stdout {
    pub const fn new() -> Stdout {
        Stdout
    }
}

impl io::Write for Stdout {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        rkos_sys::fs::write(STDOUT_FILENO, buf).map_err(errno_error)
    }

    fn write_vectored(&mut self, bufs: &[IoSlice<'_>]) -> io::Result<usize> {
        match bufs.iter().find(|b| !b.is_empty()) {
            Some(buf) => self.write(buf),
            None => Ok(0),
        }
    }

    #[inline]
    fn is_write_vectored(&self) -> bool {
        false
    }

    #[inline]
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Stderr {
    pub const fn new() -> Stderr {
        Stderr
    }
}

impl io::Write for Stderr {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        rkos_sys::fs::write(STDERR_FILENO, buf).map_err(errno_error)
    }

    fn write_vectored(&mut self, bufs: &[IoSlice<'_>]) -> io::Result<usize> {
        match bufs.iter().find(|b| !b.is_empty()) {
            Some(buf) => self.write(buf),
            None => Ok(0),
        }
    }

    #[inline]
    fn is_write_vectored(&self) -> bool {
        false
    }

    #[inline]
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[inline]
fn errno_error(err: rkos_sys::Errno) -> io::Error {
    io::Error::from_raw_os_error(err.raw())
}

/// `true` if the error means "this descriptor is closed" (used by stdio to
/// decide whether a panic message can still be printed).
pub fn is_ebadf(err: &io::Error) -> bool {
    err.raw_os_error() == Some(EBADF)
}

/// Buffer size used by `Stdin::lock`/`read_line`.
pub const STDIN_BUF_SIZE: usize = crate::sys::io::DEFAULT_BUF_SIZE;

/// Where panic messages go. The kernel console is fd 2.
pub fn panic_output() -> Option<impl io::Write> {
    Some(Stderr::new())
}
