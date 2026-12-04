//! Socket syscalls (`socket`, `bind`, `listen`, `accept`, `connect`, `send`,
//! `recv`, `sendto`, `recvfrom`, `setsockopt`, `shutdown`, ...).
//!
//! The wrappers stay close to the Linux AArch64 ABI: addresses are raw
//! `sockaddr` byte buffers (the socket layer in the caller encodes/decodes
//! `sockaddr_in` / `sockaddr_in6`), and option values are `int` or `timeval`
//! structures.
//!
//! The rkos kernel currently implements `AF_UNIX` sockets only; an `AF_INET`
//! request returns `-EAFNOSUPPORT` (or `-ENOSYS` for an unimplemented
//! syscall). Callers map both to `io::ErrorKind::Unsupported`; nothing in this
//! module hides the kernel state.

use crate::errno::Result;
use crate::fs::RawFd;
use crate::nr;
use crate::syscall;

/// Maximum size of a `sockaddr_storage` as used by the Linux ABI (128 bytes).
pub const SOCKADDR_STORAGE_SIZE: usize = 128;

/// A raw `sockaddr` buffer with its `socklen_t` length.
///
/// `len` is initialised to [`SOCKADDR_STORAGE_SIZE`] for output calls
/// (`accept`, `getsockname`, `getsockopt`, ...) and describes the encoded
/// address length after the call.
#[derive(Clone, Copy)]
pub struct SockAddrBuf {
    raw: [u8; SOCKADDR_STORAGE_SIZE],
    len: u32,
}

impl SockAddrBuf {
    /// An empty buffer sized for the largest supported address.
    pub const fn new() -> Self {
        Self {
            raw: [0; SOCKADDR_STORAGE_SIZE],
            len: SOCKADDR_STORAGE_SIZE as u32,
        }
    }

    /// Build a buffer from an already encoded `sockaddr` (max. 128 bytes).
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() > SOCKADDR_STORAGE_SIZE {
            return None;
        }
        let mut buf = Self::new();
        buf.raw[..bytes.len()].copy_from_slice(bytes);
        buf.len = bytes.len() as u32;
        Some(buf)
    }

    /// The encoded address bytes (only the valid prefix).
    pub fn as_slice(&self) -> &[u8] {
        &self.raw[..self.len as usize]
    }

    /// The full storage, zero-padded.
    pub fn raw(&self) -> &[u8; SOCKADDR_STORAGE_SIZE] {
        &self.raw
    }

    /// The length reported by the kernel.
    pub fn len(&self) -> usize {
        self.len as usize
    }

    /// Whether the kernel reported an empty address.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl Default for SockAddrBuf {
    fn default() -> Self {
        Self::new()
    }
}

#[inline]
fn fd_arg(fd: RawFd) -> usize {
    fd as i64 as usize
}

/// `socket(domain, type, protocol)`.
///
/// `ty` may carry `SOCK_NONBLOCK`/`SOCK_CLOEXEC` (see [`crate::abi`]).
pub fn socket(domain: i32, ty: i32, protocol: i32) -> Result<RawFd> {
    // SAFETY: plain integer arguments.
    let ret = unsafe {
        syscall::syscall3(
            nr::SOCKET,
            domain as i64 as usize,
            ty as i64 as usize,
            protocol as i64 as usize,
        )
    };
    syscall::cvt(ret).map(|fd| fd as RawFd)
}

/// `socketpair(domain, type, protocol, sv)`.
pub fn socketpair(domain: i32, ty: i32, protocol: i32, fds: &mut [RawFd; 2]) -> Result<()> {
    // SAFETY: `fds` is a valid two-element array.
    let ret = unsafe {
        syscall::syscall4(
            nr::SOCKETPAIR,
            domain as i64 as usize,
            ty as i64 as usize,
            protocol as i64 as usize,
            fds.as_mut_ptr() as usize,
        )
    };
    syscall::cvt_unit(ret)
}

/// `bind(fd, addr, addrlen)`.
pub fn bind(fd: RawFd, addr: &SockAddrBuf) -> Result<()> {
    // SAFETY: `addr` points to a readable buffer of `addr.len()` bytes.
    let ret = unsafe {
        syscall::syscall3(
            nr::BIND,
            fd_arg(fd),
            addr.raw.as_ptr() as usize,
            addr.len as usize,
        )
    };
    syscall::cvt_unit(ret)
}

/// `listen(fd, backlog)`.
pub fn listen(fd: RawFd, backlog: i32) -> Result<()> {
    // SAFETY: plain integer arguments.
    let ret = unsafe { syscall::syscall2(nr::LISTEN, fd_arg(fd), backlog as i64 as usize) };
    syscall::cvt_unit(ret)
}

/// `accept4(fd, addr, addrlen, flags)`.
///
/// The accepted address is written into `addr`.
pub fn accept4(fd: RawFd, flags: i32, addr: &mut SockAddrBuf) -> Result<RawFd> {
    addr.len = SOCKADDR_STORAGE_SIZE as u32;
    let mut len = addr.len;
    // SAFETY: `addr.raw` is writable for 128 bytes, `len` is a valid u32.
    let ret = unsafe {
        syscall::syscall4(
            nr::ACCEPT4,
            fd_arg(fd),
            addr.raw.as_mut_ptr() as usize,
            &mut len as *mut u32 as usize,
            flags as i64 as usize,
        )
    };
    let accepted = syscall::cvt(ret)?;
    addr.len = len.min(SOCKADDR_STORAGE_SIZE as u32);
    Ok(accepted as RawFd)
}

/// `accept(fd, addr, addrlen)` (no `accept4` flags).
pub fn accept(fd: RawFd, addr: &mut SockAddrBuf) -> Result<RawFd> {
    accept4(fd, 0, addr)
}

/// `connect(fd, addr, addrlen)`.
pub fn connect(fd: RawFd, addr: &SockAddrBuf) -> Result<()> {
    // SAFETY: `addr` points to a readable buffer of `addr.len()` bytes.
    let ret = unsafe {
        syscall::syscall3(
            nr::CONNECT,
            fd_arg(fd),
            addr.raw.as_ptr() as usize,
            addr.len as usize,
        )
    };
    syscall::cvt_unit(ret)
}

/// `send(fd, buf, len, flags)`.
pub fn send(fd: RawFd, buf: &[u8], flags: u32) -> Result<usize> {
    // SAFETY: `buf` is readable for its whole length.
    let ret = unsafe {
        syscall::syscall4(
            nr::SEND,
            fd_arg(fd),
            buf.as_ptr() as usize,
            buf.len(),
            flags as usize,
        )
    };
    syscall::cvt(ret)
}

/// `recv(fd, buf, len, flags)`.
pub fn recv(fd: RawFd, buf: &mut [u8], flags: u32) -> Result<usize> {
    // SAFETY: `buf` is writable for its whole length.
    let ret = unsafe {
        syscall::syscall4(
            nr::RECV,
            fd_arg(fd),
            buf.as_mut_ptr() as usize,
            buf.len(),
            flags as usize,
        )
    };
    syscall::cvt(ret)
}

/// `sendto(fd, buf, len, flags, addr, addrlen)`.
pub fn sendto(fd: RawFd, buf: &[u8], flags: u32, addr: &SockAddrBuf) -> Result<usize> {
    // SAFETY: `buf` and `addr` are readable for their whole length.
    let ret = unsafe {
        syscall::syscall6(
            nr::SENDTO,
            fd_arg(fd),
            buf.as_ptr() as usize,
            buf.len(),
            flags as usize,
            addr.raw.as_ptr() as usize,
            addr.len as usize,
        )
    };
    syscall::cvt(ret)
}

/// `sendto` on a connected socket (`addr = NULL`).
pub fn send_connected(fd: RawFd, buf: &[u8], flags: u32) -> Result<usize> {
    // SAFETY: `buf` is readable for its whole length; no address is passed.
    let ret = unsafe {
        syscall::syscall6(
            nr::SENDTO,
            fd_arg(fd),
            buf.as_ptr() as usize,
            buf.len(),
            flags as usize,
            0,
            0,
        )
    };
    syscall::cvt(ret)
}

/// `recvfrom(fd, buf, len, flags, addr, addrlen)`.
///
/// Writes the sender address into `addr`.
pub fn recvfrom(fd: RawFd, buf: &mut [u8], flags: u32, addr: &mut SockAddrBuf) -> Result<usize> {
    addr.len = SOCKADDR_STORAGE_SIZE as u32;
    let mut len = addr.len;
    // SAFETY: `buf` is writable, `addr.raw` is writable for 128 bytes and
    // `len` is a valid `socklen_t`.
    let ret = unsafe {
        syscall::syscall6(
            nr::RECVFROM,
            fd_arg(fd),
            buf.as_mut_ptr() as usize,
            buf.len(),
            flags as usize,
            addr.raw.as_mut_ptr() as usize,
            &mut len as *mut u32 as usize,
        )
    };
    let bytes = syscall::cvt(ret)?;
    addr.len = len.min(SOCKADDR_STORAGE_SIZE as u32);
    Ok(bytes)
}

/// `recvfrom` without a sender address (`addr = NULL`).
pub fn recv_connected(fd: RawFd, buf: &mut [u8], flags: u32) -> Result<usize> {
    // SAFETY: `buf` is writable for its whole length; no address is written.
    let ret = unsafe {
        syscall::syscall6(
            nr::RECVFROM,
            fd_arg(fd),
            buf.as_mut_ptr() as usize,
            buf.len(),
            flags as usize,
            0,
            0,
        )
    };
    syscall::cvt(ret)
}

/// `getsockname(fd, addr, addrlen)`.
pub fn getsockname(fd: RawFd, addr: &mut SockAddrBuf) -> Result<()> {
    addr.len = SOCKADDR_STORAGE_SIZE as u32;
    let mut len = addr.len;
    // SAFETY: `addr.raw` is writable for 128 bytes, `len` is a valid u32.
    let ret = unsafe {
        syscall::syscall3(
            nr::GETSOCKNAME,
            fd_arg(fd),
            addr.raw.as_mut_ptr() as usize,
            &mut len as *mut u32 as usize,
        )
    };
    syscall::cvt_unit(ret)?;
    addr.len = len.min(SOCKADDR_STORAGE_SIZE as u32);
    Ok(())
}

/// `getpeername(fd, addr, addrlen)`.
pub fn getpeername(fd: RawFd, addr: &mut SockAddrBuf) -> Result<()> {
    addr.len = SOCKADDR_STORAGE_SIZE as u32;
    let mut len = addr.len;
    // SAFETY: `addr.raw` is writable for 128 bytes, `len` is a valid u32.
    let ret = unsafe {
        syscall::syscall3(
            nr::GETPEERNAME,
            fd_arg(fd),
            addr.raw.as_mut_ptr() as usize,
            &mut len as *mut u32 as usize,
        )
    };
    syscall::cvt_unit(ret)?;
    addr.len = len.min(SOCKADDR_STORAGE_SIZE as u32);
    Ok(())
}

/// `setsockopt` with a raw value buffer.
///
/// `SO_REUSEADDR`/`TCP_NODELAY` use a 4-byte `int`, `SO_RCVTIMEO`/`SO_SNDTIMEO`
/// a 16-byte `struct timeval`, `SO_LINGER` an 8-byte `struct linger`.
pub fn setsockopt(fd: RawFd, level: i32, name: i32, value: &[u8]) -> Result<()> {
    // SAFETY: `value` is readable for its whole length.
    let ret = unsafe {
        syscall::syscall5(
            nr::SETSOCKOPT,
            fd_arg(fd),
            level as i64 as usize,
            name as i64 as usize,
            value.as_ptr() as usize,
            value.len(),
        )
    };
    syscall::cvt_unit(ret)
}

/// `setsockopt` with an `int` value (`SO_REUSEADDR`, `TCP_NODELAY`, ...).
pub fn setsockopt_int(fd: RawFd, level: i32, name: i32, value: i32) -> Result<()> {
    setsockopt(fd, level, name, &value.to_ne_bytes())
}

/// `setsockopt` with a `struct timeval` (`SO_RCVTIMEO`, `SO_SNDTIMEO`).
///
/// `usec` is clamped to `0..1_000_000`.
pub fn setsockopt_timeval(fd: RawFd, level: i32, name: i32, sec: i64, usec: i64) -> Result<()> {
    let mut raw = [0u8; 16];
    raw[0..8].copy_from_slice(&sec.to_ne_bytes());
    raw[8..16].copy_from_slice(&usec.clamp(0, 999_999).to_ne_bytes());
    setsockopt(fd, level, name, &raw)
}

/// `getsockopt` with a raw value buffer; returns the value length written.
pub fn getsockopt(fd: RawFd, level: i32, name: i32, value: &mut [u8]) -> Result<usize> {
    let mut len = value.len() as u32;
    // SAFETY: `value` is writable for its whole length, `len` is a valid u32.
    let ret = unsafe {
        syscall::syscall5(
            nr::GETSOCKOPT,
            fd_arg(fd),
            level as i64 as usize,
            name as i64 as usize,
            value.as_mut_ptr() as usize,
            &mut len as *mut u32 as usize,
        )
    };
    syscall::cvt_unit(ret)?;
    Ok((len as usize).min(value.len()))
}

/// `getsockopt` with an `int` value.
pub fn getsockopt_int(fd: RawFd, level: i32, name: i32) -> Result<i32> {
    let mut value = 0i32;
    getsockopt(fd, level, name, &mut value.to_ne_bytes())?;
    Ok(value)
}

/// `getsockopt` with a `struct timeval` (`SO_RCVTIMEO`, `SO_SNDTIMEO`).
pub fn getsockopt_timeval(fd: RawFd, level: i32, name: i32) -> Result<(i64, i64)> {
    let mut raw = [0u8; 16];
    getsockopt(fd, level, name, &mut raw)?;
    let mut sec = [0u8; 8];
    sec.copy_from_slice(&raw[0..8]);
    let mut usec = [0u8; 8];
    usec.copy_from_slice(&raw[8..16]);
    Ok((i64::from_ne_bytes(sec), i64::from_ne_bytes(usec)))
}

/// `shutdown(fd, how)` with `SHUT_RD`/`SHUT_WR`/`SHUT_RDWR`.
pub fn shutdown(fd: RawFd, how: i32) -> Result<()> {
    // SAFETY: plain integer arguments.
    let ret = unsafe { syscall::syscall2(nr::SHUTDOWN, fd_arg(fd), how as i64 as usize) };
    syscall::cvt_unit(ret)
}
