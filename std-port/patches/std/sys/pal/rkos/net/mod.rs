//! Networking backend for the rkos std PAL.
//!
//! This module is the platform half of `std::net`: it provides [`Socket`] plus
//! the small `libc`-compatible surface in [`c`] that the generic
//! `sys/net/connection/socket/mod.rs` expects. The public types
//! (`TcpStream`, `TcpListener`, `UdpSocket`, `LookupHost`) are defined by the
//! generic std module and only delegate here.
//!
//! * [`sockaddr`] – `sockaddr_in`/`sockaddr_in6` encoding (host-tested),
//! * [`dns`] – DNS query/answer wire format (host-tested),
//! * [`hosts`] – `/etc/hosts` parsing (host-tested),
//! * [`resolve`] – lookup order and DNS transport over UDP,
//! * [`c`] – libc-compatible `socket`/`bind`/`send`/`getaddrinfo` subset.
//!
//! # Kernel state
//!
//! The kernel currently implements `AF_UNIX` sockets only. `AF_INET`/`AF_INET6`
//! fail with `EAFNOSUPPORT` (unimplemented syscalls with `ENOSYS`); [`cvt`]
//! maps both to `io::ErrorKind::Unsupported`/`Uncategorized` and no call is
//! retried behind the caller's back. Numeric address parsing, `/etc/hosts`,
//! DNS query encoding and all `sockaddr` conversions work today and are
//! covered by host tests.

pub mod c;
pub mod dns;
pub mod hosts;
pub mod resolve;
pub mod sockaddr;

use core::cmp;
use core::mem;

use crate::io::{self, BorrowedCursor, IoSlice, IoSliceMut};
use crate::net::{Shutdown, SocketAddr};
use crate::time::Duration;

use rkos_sys::abi;
use rkos_sys::fs;
use rkos_sys::net as sysnet;
use rkos_sys::net::SockAddrBuf;

use self::c as netc;

/// Length type of the `send`/`recv` calls (`size_t` on Linux).
pub type wrlen_t = usize;

/// No-op on rkos (Windows needs `WSAStartup`).
pub fn init() {}

/// Translate a raw syscall result (`>= 0` or `-errno`) into `io::Result`.
///
/// This is the rkos convention used by [`rkos_sys`]: negative values are
/// `-errno`, not the `-1` + `errno` convention of libc.
pub trait RawResult: Copy {
    /// `Err(io::Error)` for negative values, `Ok(self)` otherwise.
    fn into_io_result(self) -> io::Result<Self>;
}

impl RawResult for i32 {
    fn into_io_result(self) -> io::Result<Self> {
        if self < 0 {
            Err(io::Error::from_raw_os_error(-self))
        } else {
            Ok(self)
        }
    }
}

impl RawResult for isize {
    fn into_io_result(self) -> io::Result<Self> {
        if self < 0 {
            Err(io::Error::from_raw_os_error((-self) as i32))
        } else {
            Ok(self)
        }
    }
}

/// `cvt` for the libc-compatible [`c`] layer.
pub fn cvt<T: RawResult>(value: T) -> io::Result<T> {
    value.into_io_result()
}

/// `cvt` with `EINTR` retry (accept/connect loops).
pub fn cvt_r<T: RawResult, F: FnMut() -> T>(mut f: F) -> io::Result<T> {
    loop {
        match cvt(f()) {
            Err(ref e) if e.raw_os_error() == Some(netc::EINTR) => continue,
            other => return other,
        }
    }
}

/// Translate a `getaddrinfo` error code into `io::Result`.
pub fn cvt_gai(err: i32) -> io::Result<()> {
    if err == 0 {
        return Ok(());
    }
    // `EAI_*` codes are not errno values; std only needs a descriptive error.
    let message = match err {
        netc::EAI_NONAME => "name or service not known",
        netc::EAI_AGAIN => "temporary failure in name resolution",
        netc::EAI_MEMORY => "out of memory during name resolution",
        netc::EAI_FAMILY => "address family not supported",
        netc::EAI_SYSTEM => "system error during name resolution",
        _ => "failed to lookup address information",
    };
    Err(io::Error::new(io::ErrorKind::Uncategorized, message))
}

fn errno_to_io(errno: rkos_sys::Errno) -> io::Error {
    io::Error::from_raw_os_error(errno.raw())
}

/// An owned socket file descriptor.
///
/// `std::os::fd` does not exist on rkos (the target is not `unix`), so this
/// type owns the raw descriptor directly and closes it on drop.
pub struct Socket(i32);

impl Socket {
    /// Create a socket of `family` and `ty` (with `CLOEXEC` when the kernel
    /// honours it).
    pub fn new(family: i32, ty: i32) -> io::Result<Socket> {
        let fd = cvt(unsafe { netc::socket(family, ty | netc::SOCK_CLOEXEC, 0) })?;
        Ok(Socket(fd))
    }

    /// The raw descriptor.
    pub fn as_raw(&self) -> i32 {
        self.0
    }

    /// The raw descriptor (std-internal alias used by some call sites).
    pub fn as_raw_fd(&self) -> i32 {
        self.0
    }

    /// `connect(2)`, retrying on `EINTR` and treating `EISCONN` as success.
    pub fn connect(&self, addr: &SocketAddr) -> io::Result<()> {
        let value = encode_addr(addr);
        loop {
            let result = unsafe {
                netc::connect(
                    self.0,
                    value.raw().as_ptr() as *const netc::sockaddr,
                    value.len() as netc::socklen_t,
                )
            };
            if result == -netc::EINTR {
                continue;
            }
            if result == -netc::EISCONN || result == 0 {
                return Ok(());
            }
            return Err(io::Error::from_raw_os_error(-result));
        }
    }

    /// Wait until a non-blocking `connect` completed or `timeout` expired.
    ///
    /// rkos has no `poll` yet, so this polls `SO_ERROR`/`getpeername` with a
    /// 1 ms sleep. Both calls are cheap; the loop is bounded by `timeout`.
    pub fn poll_connected(&self, timeout: Duration) -> io::Result<()> {
        if timeout.is_zero() {
            return Err(io::Error::ZERO_TIMEOUT);
        }
        let start = crate::time::Instant::now();
        loop {
            if let Some(err) = self.take_error()? {
                return Err(err);
            }
            let mut storage = netc::sockaddr_storage::default();
            let mut len = mem::size_of::<netc::sockaddr_storage>() as netc::socklen_t;
            let connected = unsafe {
                netc::getpeername(
                    self.0,
                    &mut storage as *mut _ as *mut netc::sockaddr,
                    &mut len,
                )
            } == 0;
            if connected {
                return Ok(());
            }
            if start.elapsed() >= timeout {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "connection timed out",
                ));
            }
            let delay = rkos_sys::time::Timespec::new(0, 1_000_000);
            let _ = rkos_sys::time::nanosleep(&delay, None);
            let _ = rkos_sys::process::sched_yield();
        }
    }

    /// `accept(2)`/`accept4(2)` into the caller's `sockaddr_storage`.
    pub fn accept(
        &self,
        storage: *mut netc::sockaddr,
        len: *mut netc::socklen_t,
    ) -> io::Result<Socket> {
        let fd = unsafe { netc::accept4(self.0, storage, len, netc::SOCK_CLOEXEC) };
        let fd = if fd >= 0 {
            fd
        } else if fd == -netc::ENOSYS {
            // Kernel without accept4: plain accept, CLOEXEC is a no-op.
            cvt_r(|| unsafe { netc::accept(self.0, storage, len) })?
        } else {
            return Err(io::Error::from_raw_os_error(-fd));
        };
        Ok(Socket(fd))
    }

    /// `dup(2)` (the duplicate is close-on-exec when supported).
    pub fn duplicate(&self) -> io::Result<Socket> {
        let fd = fs::dup(self.0).map_err(errno_to_io)?;
        // Best effort: rkos fd tables are per process, but keep libc semantics.
        let _ = fs::fcntl(fd, abi::F_SETFD, abi::FD_CLOEXEC as usize);
        Ok(Socket(fd))
    }

    /// `send(2)` with flags.
    pub fn send_with_flags(&self, buf: &[u8], flags: i32) -> io::Result<usize> {
        let len = cmp::min(buf.len(), isize::MAX as usize);
        let ret = cvt(unsafe {
            netc::send(
                self.0,
                buf.as_ptr() as *const netc::c_void,
                len,
                flags,
            )
        })?;
        Ok(ret as usize)
    }

    fn recv_with_flags(&self, mut buf: BorrowedCursor<'_, u8>, flags: i32) -> io::Result<()> {
        let ret = cvt(unsafe {
            netc::recv(
                self.0,
                buf.as_mut().as_mut_ptr() as *mut netc::c_void,
                buf.capacity(),
                flags,
            )
        })?;
        // SAFETY: `recv` reported that it initialised `ret` bytes of the
        // cursor's unfilled area.
        unsafe { buf.advance(ret as usize) };
        Ok(())
    }

    /// `recv(2)`.
    pub fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        let mut buf = crate::io::BorrowedBuf::from(buf);
        self.recv_with_flags(buf.unfilled(), 0)?;
        Ok(buf.len())
    }

    /// `recv(2, MSG_PEEK)`.
    pub fn peek(&self, buf: &mut [u8]) -> io::Result<usize> {
        let mut buf = crate::io::BorrowedBuf::from(buf);
        self.recv_with_flags(buf.unfilled(), netc::MSG_PEEK)?;
        Ok(buf.len())
    }

    /// `recv` into a `BorrowedCursor`.
    pub fn read_buf(&self, buf: BorrowedCursor<'_, u8>) -> io::Result<()> {
        self.recv_with_flags(buf, 0)
    }

    /// `readv` replacement: fills the first non-empty buffer.
    pub fn read_vectored(&self, bufs: &mut [IoSliceMut<'_>]) -> io::Result<usize> {
        for buf in bufs {
            if !buf.is_empty() {
                return self.read(buf);
            }
        }
        Ok(0)
    }

    /// rkos does not implement `readv(2)`.
    pub fn is_read_vectored(&self) -> bool {
        false
    }

    fn recv_from_with_flags(
        &self,
        buf: &mut [u8],
        flags: i32,
    ) -> io::Result<(usize, SocketAddr)> {
        let mut storage = mem::MaybeUninit::<netc::sockaddr_storage>::uninit();
        let mut addrlen = mem::size_of::<netc::sockaddr_storage>() as netc::socklen_t;
        let n = cvt(unsafe {
            netc::recvfrom(
                self.0,
                buf.as_mut_ptr() as *mut netc::c_void,
                buf.len(),
                flags,
                storage.as_mut_ptr() as *mut netc::sockaddr,
                &mut addrlen,
            )
        })?;
        // SAFETY: on success `recvfrom` initialised `addrlen` bytes.
        let raw = unsafe {
            core::slice::from_raw_parts(storage.as_ptr() as *const u8, addrlen as usize)
        };
        let addr = sockaddr::decode_socket_addr(raw, addrlen as usize)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid socket address"))?;
        Ok((n as usize, addr))
    }

    /// `recvfrom(2)`.
    pub fn recv_from(&self, buf: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        self.recv_from_with_flags(buf, 0)
    }

    /// `recvfrom(2, MSG_PEEK)`.
    pub fn peek_from(&self, buf: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        self.recv_from_with_flags(buf, netc::MSG_PEEK)
    }

    /// `send(2)` with `MSG_NOSIGNAL`.
    pub fn write(&self, buf: &[u8]) -> io::Result<usize> {
        let len = cmp::min(buf.len(), isize::MAX as usize);
        let ret = cvt(unsafe {
            netc::send(
                self.0,
                buf.as_ptr() as *const netc::c_void,
                len,
                netc::MSG_NOSIGNAL,
            )
        })?;
        Ok(ret as usize)
    }

    /// `writev` replacement: writes the first non-empty buffer.
    pub fn write_vectored(&self, bufs: &[IoSlice<'_>]) -> io::Result<usize> {
        for buf in bufs {
            if !buf.is_empty() {
                return self.write(buf);
            }
        }
        Ok(0)
    }

    /// rkos does not implement `writev(2)`.
    pub fn is_write_vectored(&self) -> bool {
        false
    }

    /// `setsockopt(SO_RCVTIMEO/SO_SNDTIMEO)`; `None` clears the timeout.
    pub fn set_timeout(&self, dur: Option<Duration>, kind: i32) -> io::Result<()> {
        let timeout = match dur {
            Some(dur) => {
                if dur.is_zero() {
                    return Err(io::Error::ZERO_TIMEOUT);
                }
                let secs = dur.as_secs().min(core::i64::MAX as u64) as i64;
                let mut tv = netc::timeval {
                    tv_sec: secs,
                    tv_usec: dur.subsec_micros() as i64,
                };
                if tv.tv_sec == 0 && tv.tv_usec == 0 {
                    tv.tv_usec = 1;
                }
                tv
            }
            None => netc::timeval {
                tv_sec: 0,
                tv_usec: 0,
            },
        };
        let ret = unsafe {
            netc::setsockopt(
                self.0,
                netc::SOL_SOCKET,
                kind,
                &timeout as *const _ as *const netc::c_void,
                mem::size_of::<netc::timeval>() as netc::socklen_t,
            )
        };
        cvt(ret).map(|_| ())
    }

    /// `getsockopt(SO_RCVTIMEO/SO_SNDTIMEO)`.
    pub fn timeout(&self, kind: i32) -> io::Result<Option<Duration>> {
        let mut tv = mem::MaybeUninit::<netc::timeval>::zeroed();
        let mut len = mem::size_of::<netc::timeval>() as netc::socklen_t;
        let ret = unsafe {
            netc::getsockopt(
                self.0,
                netc::SOL_SOCKET,
                kind,
                tv.as_mut_ptr() as *mut netc::c_void,
                &mut len,
            )
        };
        cvt(ret)?;
        // SAFETY: the call succeeded and filled the timeval.
        let tv = unsafe { tv.assume_init() };
        if tv.tv_sec == 0 && tv.tv_usec == 0 {
            Ok(None)
        } else {
            Ok(Some(Duration::new(
                tv.tv_sec as u64,
                (tv.tv_usec as u32) * 1000,
            )))
        }
    }

    /// `shutdown(2)`.
    pub fn shutdown(&self, how: Shutdown) -> io::Result<()> {
        let how = match how {
            Shutdown::Read => netc::SHUT_RD,
            Shutdown::Write => netc::SHUT_WR,
            Shutdown::Both => netc::SHUT_RDWR,
        };
        cvt(unsafe { netc::shutdown(self.0, how) }).map(|_| ())
    }

    /// `setsockopt(SO_LINGER)`.
    pub fn set_linger(&self, dur: Option<Duration>) -> io::Result<()> {
        let linger = match dur {
            None => netc::linger {
                l_onoff: 0,
                l_linger: 0,
            },
            Some(dur) => netc::linger {
                l_onoff: 1,
                l_linger: cmp::min(dur.as_secs(), i32::MAX as u64) as i32,
            },
        };
        let ret = unsafe {
            netc::setsockopt(
                self.0,
                netc::SOL_SOCKET,
                netc::SO_LINGER,
                &linger as *const _ as *const netc::c_void,
                mem::size_of::<netc::linger>() as netc::socklen_t,
            )
        };
        cvt(ret).map(|_| ())
    }

    /// `getsockopt(SO_LINGER)`.
    pub fn linger(&self) -> io::Result<Option<Duration>> {
        let mut linger = mem::MaybeUninit::<netc::linger>::zeroed();
        let mut len = mem::size_of::<netc::linger>() as netc::socklen_t;
        let ret = unsafe {
            netc::getsockopt(
                self.0,
                netc::SOL_SOCKET,
                netc::SO_LINGER,
                linger.as_mut_ptr() as *mut netc::c_void,
                &mut len,
            )
        };
        cvt(ret)?;
        // SAFETY: the call succeeded and filled the linger struct.
        let linger = unsafe { linger.assume_init() };
        if linger.l_onoff == 0 {
            Ok(None)
        } else {
            Ok(Some(Duration::from_secs(linger.l_linger.max(0) as u64)))
        }
    }

    fn get_int(&self, level: i32, name: i32) -> io::Result<i32> {
        let mut value = mem::MaybeUninit::<i32>::zeroed();
        let mut len = mem::size_of::<i32>() as netc::socklen_t;
        let ret = unsafe {
            netc::getsockopt(
                self.0,
                level,
                name,
                value.as_mut_ptr() as *mut netc::c_void,
                &mut len,
            )
        };
        cvt(ret)?;
        // SAFETY: the call succeeded and filled the int.
        Ok(unsafe { value.assume_init() })
    }

    fn set_int(&self, level: i32, name: i32, value: i32) -> io::Result<()> {
        let ret = unsafe {
            netc::setsockopt(
                self.0,
                level,
                name,
                &value as *const _ as *const netc::c_void,
                mem::size_of::<i32>() as netc::socklen_t,
            )
        };
        cvt(ret).map(|_| ())
    }

    /// `setsockopt(SO_KEEPALIVE)`.
    pub fn set_keepalive(&self, keepalive: bool) -> io::Result<()> {
        self.set_int(netc::SOL_SOCKET, netc::SO_KEEPALIVE, keepalive as i32)
    }

    /// `getsockopt(SO_KEEPALIVE)`.
    pub fn keepalive(&self) -> io::Result<bool> {
        Ok(self.get_int(netc::SOL_SOCKET, netc::SO_KEEPALIVE)? != 0)
    }

    /// `setsockopt(TCP_NODELAY)`.
    pub fn set_nodelay(&self, nodelay: bool) -> io::Result<()> {
        self.set_int(netc::IPPROTO_TCP, netc::TCP_NODELAY, nodelay as i32)
    }

    /// `getsockopt(TCP_NODELAY)`.
    pub fn nodelay(&self) -> io::Result<bool> {
        Ok(self.get_int(netc::IPPROTO_TCP, netc::TCP_NODELAY)? != 0)
    }

    /// `getsockopt(SO_ERROR)`; a non-zero value is consumed and returned.
    pub fn take_error(&self) -> io::Result<Option<io::Error>> {
        let code = unsafe {
            let mut value = mem::MaybeUninit::<i32>::zeroed();
            let mut len = mem::size_of::<i32>() as netc::socklen_t;
            let ret = netc::getsockopt(
                self.0,
                netc::SOL_SOCKET,
                netc::SO_ERROR,
                value.as_mut_ptr() as *mut netc::c_void,
                &mut len,
            );
            cvt(ret).map(|_| value.assume_init())
        }?;
        if code == 0 {
            Ok(None)
        } else {
            Ok(Some(io::Error::from_raw_os_error(code)))
        }
    }

    /// `fcntl(F_SETFL, O_NONBLOCK)` / clear.
    pub fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        let flags = fs::fcntl(self.0, abi::F_GETFL, 0).map_err(errno_to_io)? as i32;
        let flags = if nonblocking {
            flags | abi::O_NONBLOCK as i32
        } else {
            flags & !(abi::O_NONBLOCK as i32)
        };
        fs::fcntl(self.0, abi::F_SETFL, flags as usize).map_err(errno_to_io)?;
        Ok(())
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        let _ = fs::close(self.0);
    }
}

fn encode_addr(addr: &SocketAddr) -> SockAddrBuf {
    let mut raw = [0u8; 128];
    let len = sockaddr::encode_socket_addr(addr, &mut raw);
    SockAddrBuf::from_bytes(&raw[..len]).expect("sockaddr fits into 128 bytes")
}
