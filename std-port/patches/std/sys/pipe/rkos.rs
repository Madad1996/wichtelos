//! Pipes for the rkos PAL (`std::process` child stdio, `io::pipe` internals).
//!
//! A `Pipe` is an owned raw descriptor created by `pipe2(2)` with
//! `O_CLOEXEC`. The rkos kernel implements pipes as a bounded in-memory queue
//! (64 KiB) and parks a reader/writer when the queue is empty/full; from EL0
//! the syscall simply blocks and is retried by the kernel, so `read`/`write`
//! behave like blocking POSIX calls.
//!
//! `Pipe` deliberately does not use `FileDesc`: the rkos PAL keeps its own
//! descriptor wrapper so `sys/pipe` builds without the `sys/fd` subsystem.
//! `read_buf`/vectored I/O are implemented on top of `read`/`write`.

use crate::io::{self, IoSlice, IoSliceMut};
#[cfg(not(feature = "host-tests"))]
use crate::io::BorrowedCursor;
use crate::vec::Vec;
use rkos_sys::fs::{RawFd, close, dup, pipe2};
use rkos_sys::syscall::cvt;

/// One end of a pipe.
#[derive(Debug)]
pub struct Pipe {
    fd: RawFd,
}

impl Pipe {
    /// Wrap an owned descriptor.
    fn from_raw_fd(fd: RawFd) -> Pipe {
        Pipe { fd }
    }

    /// The raw descriptor.
    pub fn as_raw_fd(&self) -> RawFd {
        self.fd
    }

    /// Duplicate the descriptor (`F_DUPFD_CLOEXEC` semantics are approximated
    /// with `dup(2)`; rkos does not close `CLOEXEC` descriptors on `execve`).
    pub fn try_clone(&self) -> io::Result<Pipe> {
        dup(self.fd).map(Pipe::from_raw_fd).map_err(errno_error)
    }

    /// Read up to `buf.len()` bytes; `Ok(0)` is end-of-file (all writers
    /// closed).
    pub fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        // SAFETY: `buf` is valid writable memory for the duration of the call.
        let ret = unsafe {
            rkos_sys::syscall::syscall3(
                rkos_sys::nr::READ,
                self.fd as i64 as usize,
                buf.as_mut_ptr() as usize,
                buf.len(),
            )
        };
        cvt(ret).map_err(errno_error)
    }

    /// Read into an uninitialised cursor (`Read::read_buf`).
    #[cfg(not(feature = "host-tests"))]
    pub fn read_buf(&self, mut cursor: BorrowedCursor<'_, u8>) -> io::Result<()> {
        let capacity = cursor.capacity();
        // SAFETY: `cursor.as_mut()` exposes `capacity` writable bytes.
        let buffer = unsafe {
            core::slice::from_raw_parts_mut(cursor.as_mut().as_mut_ptr().cast::<u8>(), capacity)
        };
        let read = self.read(buffer)?;
        // SAFETY: `read <= capacity` bytes were initialised by the kernel.
        unsafe { cursor.advance(read) };
        Ok(())
    }

    /// Vectored read, emulated with a single `read` into the first non-empty
    /// slice (rkos has no `readv` dispatch).
    pub fn read_vectored(&self, bufs: &mut [IoSliceMut<'_>]) -> io::Result<usize> {
        for buf in bufs {
            if !buf.is_empty() {
                return self.read(buf);
            }
        }
        Ok(0)
    }

    /// rkos does not implement `readv`.
    pub fn is_read_vectored(&self) -> bool {
        false
    }

    /// Read until EOF, appending to `buf`.
    pub fn read_to_end(&self, buf: &mut Vec<u8>) -> io::Result<usize> {
        let start = buf.len();
        let mut chunk = [0u8; 4096];
        loop {
            match self.read(&mut chunk) {
                Ok(0) => return Ok(buf.len() - start),
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
    }

    /// Write bytes; blocks while the pipe is full.
    pub fn write(&self, buf: &[u8]) -> io::Result<usize> {
        // SAFETY: `buf` is valid readable memory for the duration of the call.
        let ret = unsafe {
            rkos_sys::syscall::syscall3(
                rkos_sys::nr::WRITE,
                self.fd as i64 as usize,
                buf.as_ptr() as usize,
                buf.len(),
            )
        };
        cvt(ret).map_err(errno_error)
    }

    /// Vectored write, emulated with a single `write` from the first
    /// non-empty slice (rkos has no `writev` dispatch).
    pub fn write_vectored(&self, bufs: &[IoSlice<'_>]) -> io::Result<usize> {
        for buf in bufs {
            if !buf.is_empty() {
                return self.write(buf);
            }
        }
        Ok(0)
    }

    /// rkos does not implement `writev`.
    pub fn is_write_vectored(&self) -> bool {
        false
    }

    /// Toggle `O_NONBLOCK` via `fcntl(F_SETFL)`.
    pub fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        let flags = rkos_sys::fs::fcntl(
            self.fd,
            rkos_sys::abi::F_GETFL,
            0,
        )
        .map_err(errno_error)? as u32;
        let flags = if nonblocking {
            flags | rkos_sys::abi::O_NONBLOCK
        } else {
            flags & !rkos_sys::abi::O_NONBLOCK
        };
        rkos_sys::fs::fcntl(self.fd, rkos_sys::abi::F_SETFL, flags as usize)
            .map(|_| ())
            .map_err(errno_error)
    }
}

impl Drop for Pipe {
    fn drop(&mut self) {
        // Best effort: a descriptor closed by the kernel is not an error worth
        // panicking over in `Drop`.
        let _ = close(self.fd);
    }
}

/// Create a pipe (`pipe2(O_CLOEXEC)`), returning `(read_end, write_end)`.
pub fn pipe() -> io::Result<(Pipe, Pipe)> {
    let mut fds: [RawFd; 2] = [0; 2];
    pipe2(&mut fds, rkos_sys::abi::O_CLOEXEC).map_err(errno_error)?;
    Ok((Pipe::from_raw_fd(fds[0]), Pipe::from_raw_fd(fds[1])))
}

/// Translate an rkos `Errno` into `std::io::Error`.
fn errno_error(error: rkos_sys::errno::Errno) -> io::Error {
    io::Error::from_raw_os_error(error.raw())
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::sync::atomic::{AtomicUsize, Ordering};
    use rkos_sys::syscall::mock;

    static OFFSET: AtomicUsize = AtomicUsize::new(0);
    static NEXT_FD: AtomicUsize = AtomicUsize::new(10);

    /// A tiny fake pipe: writes fill a static buffer, reads drain it.
    static mut BUFFER: [u8; 64] = [0; 64];

    fn handler(nr: usize, args: [usize; 6]) -> i64 {
        match nr {
            rkos_sys::nr::PIPE2 => {
                let out = args[0] as *mut i32;
                let read_fd = NEXT_FD.fetch_add(1, Ordering::SeqCst) as i32;
                let write_fd = NEXT_FD.fetch_add(1, Ordering::SeqCst) as i32;
                // SAFETY: the caller passes a `[i32; 2]`.
                unsafe {
                    out.write(read_fd);
                    out.add(1).write(write_fd);
                }
                0
            }
            rkos_sys::nr::READ => {
                let len = args[2].min(64 - OFFSET.load(Ordering::SeqCst));
                // SAFETY: read buffer is valid for `len` bytes.
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        (&raw const BUFFER).cast::<u8>().add(OFFSET.load(Ordering::SeqCst)),
                        args[1] as *mut u8,
                        len,
                    );
                }
                OFFSET.fetch_add(len, Ordering::SeqCst);
                len as i64
            }
            rkos_sys::nr::WRITE => {
                let len = args[2].min(64);
                // SAFETY: write buffer is valid for `len` bytes.
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        args[1] as *const u8,
                        (&raw mut BUFFER).cast::<u8>(),
                        len,
                    );
                }
                OFFSET.store(0, Ordering::SeqCst);
                len as i64
            }
            rkos_sys::nr::DUP => NEXT_FD.fetch_add(1, Ordering::SeqCst) as i64,
            rkos_sys::nr::CLOSE => 0,
            _ => -(rkos_sys::errno::Errno::ENOSYS.raw() as i64),
        }
    }

    #[test]
    fn pipe_round_trip_over_mock() {
        let _guard = crate::MOCK_LOCK.lock().unwrap();
        mock::set(handler);
        let (reader, writer) = pipe().unwrap();
        writer.write(b"hello").unwrap();
        let mut out = Vec::new();
        // The fake pipe never signals EOF; read exactly the five bytes.
        let mut buffer = [0u8; 5];
        assert_eq!(reader.read(&mut buffer).unwrap(), 5);
        out.extend_from_slice(&buffer);
        assert_eq!(out, b"hello");
        assert_eq!(reader.try_clone().unwrap().as_raw_fd(), 12);
        mock::clear();
    }
}
