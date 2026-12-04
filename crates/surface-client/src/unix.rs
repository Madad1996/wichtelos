//! AArch64 Linux-ABI transport: AF_UNIX SOCK_SEQPACKET + memfd/mmap.
//!
//! This is the userland backend used once `/run/de.sock` exists. It has no
//! kernel dependencies, only the Linux syscall numbers from `rkos-linux-abi`.

use core::arch::asm;
use core::ptr;

use rkos_linux_abi::abi::NR;

use crate::client::Client;
use crate::transport::{Error, Fd, Shm, Transport};

const AF_UNIX: u64 = 1;
const SOCK_SEQPACKET: u64 = 5;
const SOL_SOCKET: i32 = 1;
const SCM_RIGHTS: i32 = 1;
const PROT_READ: u64 = 1;
const PROT_WRITE: u64 = 2;
const MAP_SHARED: u64 = 1;

#[repr(C)]
struct IoVec {
    base: *mut u8,
    len: usize,
}

#[repr(C)]
struct MsgHdr {
    name: *mut u8,
    namelen: u32,
    _pad0: u32,
    iov: *mut IoVec,
    iovlen: usize,
    control: *mut u8,
    controllen: usize,
    flags: i32,
    _pad1: i32,
}

#[repr(C)]
struct CmsgHdr {
    len: usize,
    level: i32,
    kind: i32,
}

#[repr(C)]
struct SockAddrUn {
    family: u16,
    path: [u8; 108],
}

unsafe fn syscall3(nr: u64, a0: u64, a1: u64, a2: u64) -> i64 {
    let ret: i64;
    unsafe {
        asm!("svc #0", in("x8") nr, inlateout("x0") a0 => ret, in("x1") a1, in("x2") a2, options(nostack));
    }
    ret
}

unsafe fn syscall6(nr: u64, a0: u64, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64) -> i64 {
    let ret: i64;
    unsafe {
        asm!("svc #0", in("x8") nr, inlateout("x0") a0 => ret, in("x1") a1, in("x2") a2, in("x3") a3, in("x4") a4, in("x5") a5, options(nostack));
    }
    ret
}

pub fn log(step: &str, value: i64) {
    let mut buf = [0u8; 96];
    let mut len = 0;
    for byte in b"surface: " { if len < buf.len() { buf[len] = *byte; len += 1; } }
    for byte in step.as_bytes() { if len < buf.len() { buf[len] = *byte; len += 1; } }
    for byte in b" ret=" { if len < buf.len() { buf[len] = *byte; len += 1; } }
    let negative = value < 0;
    let mut number = value.unsigned_abs();
    let mut digits = [0u8; 20];
    let mut count = 0;
    loop {
        digits[count] = b'0' + (number % 10) as u8;
        count += 1;
        number /= 10;
        if number == 0 { break; }
    }
    if negative && len < buf.len() { buf[len] = b'-'; len += 1; }
    while count > 0 { count -= 1; if len < buf.len() { buf[len] = digits[count]; len += 1; } }
    if len < buf.len() { buf[len] = b'\n'; len += 1; }
    unsafe {
        let _ = syscall3(NR::write, 2, buf.as_ptr() as u64, len as u64);
    }
}

fn log_errno(step: &str, result: i64) {
    let mut buf = [0u8; 96];
    let mut len = 0;
    for part in [b"surface: ".as_slice(), step.as_bytes(), b" errno="] {
        for byte in part { if len < buf.len() { buf[len] = *byte; len += 1; } }
    }
    let mut number = result.unsigned_abs();
    let mut digits = [0u8; 20];
    let mut count = 0;
    loop { digits[count] = b'0' + (number % 10) as u8; count += 1; number /= 10; if number == 0 { break; } }
    while count > 0 { count -= 1; if len < buf.len() { buf[len] = digits[count]; len += 1; } }
    if len < buf.len() { buf[len] = b'\n'; len += 1; }
    unsafe { let _ = syscall3(NR::write, 2, buf.as_ptr() as u64, len as u64); }
}

fn checked(result: i64, step: &str) -> Result<i64, Error> {
    if result < 0 {
        log(step, result);
        log_errno(step, result);
        Err(Error::Io)
    } else {
        log(step, result);
        Ok(result)
    }
}

fn check(result: i64) -> Result<i64, Error> {
    checked(result, "syscall")
}

/// AF_UNIX transport.
pub struct UnixTransport {
    socket: Fd,
}

impl UnixTransport {
    /// Connect to the compositor socket.
    pub fn connect(path: &str) -> Result<Self, Error> {
        if path.len() >= 108 {
            return Err(Error::Protocol);
        }
        let fd = checked(unsafe { syscall3(NR::socket, AF_UNIX, SOCK_SEQPACKET, 0) }, "socket")? as Fd;
        let mut address = SockAddrUn {
            family: AF_UNIX as u16,
            path: [0; 108],
        };
        address.path[..path.len()].copy_from_slice(path.as_bytes());
        let result = unsafe {
            syscall3(
                NR::connect,
                fd as u64,
                &address as *const SockAddrUn as u64,
                (2 + path.len() + 1) as u64,
            )
        };
        if result < 0 {
            log("connect", result);
            unsafe { syscall3(NR::close, fd as u64, 0, 0); }
            return Err(Error::Io);
        }
        log("connect_ok", 0);
        Ok(Self { socket: fd })
    }
}

impl Transport for UnixTransport {
    fn send(&mut self, bytes: &[u8], fd: Option<Fd>) -> Result<(), Error> {
        let mut iov = IoVec {
            base: bytes.as_ptr() as *mut u8,
            len: bytes.len(),
        };
        let mut control = [0u64; 3];
        let mut http = MsgHdr {
            name: ptr::null_mut(),
            namelen: 0,
            _pad0: 0,
            iov: &mut iov,
            iovlen: 1,
            control: ptr::null_mut(),
            controllen: 0,
            flags: 0,
            _pad1: 0,
        };
        if let Some(fd) = fd {
            let header = CmsgHdr {
                len: 16 + 4,
                level: SOL_SOCKET,
                kind: SCM_RIGHTS,
            };
            // SAFETY: `control` is 24 bytes and aligned; the cmsg header and fd
            // fit in it.
            unsafe {
                ptr::write(control.as_mut_ptr() as *mut CmsgHdr, header);
                ptr::write((control.as_mut_ptr() as *mut u8).add(16) as *mut i32, fd);
            }
            http.control = control.as_mut_ptr() as *mut u8;
            http.controllen = 24;
        }
        let result = unsafe {
            syscall3(
                NR::sendmsg,
                self.socket as u64,
                &mut http as *mut MsgHdr as u64,
                0,
            )
        };
        if result < 0 {
            log(if fd.is_some() { "sendmsg_fd" } else { "sendmsg" }, result);
            Err(Error::Io)
        } else {
            log(if fd.is_some() { "sendmsg_fd" } else { "sendmsg" }, result);
            Ok(())
        }
    }

    fn recv(&mut self, buffer: &mut [u8]) -> Result<Option<(usize, Option<Fd>)>, Error> {
        let mut iov = IoVec {
            base: buffer.as_mut_ptr(),
            len: buffer.len(),
        };
        let mut control = [0u64; 8];
        let mut http = MsgHdr {
            name: ptr::null_mut(),
            namelen: 0,
            _pad0: 0,
            iov: &mut iov,
            iovlen: 1,
            control: control.as_mut_ptr() as *mut u8,
            controllen: 64,
            flags: 0,
            _pad1: 0,
        };
        let result = unsafe {
            syscall3(
                NR::recvmsg,
                self.socket as u64,
                &mut http as *mut MsgHdr as u64,
                0,
            )
        };
        if result == -11 {
            // EAGAIN on the non-blocking accepted socket: no event pending.
            return Ok(None);
        }
        if result < 0 {
            log("recvmsg", result);
            return Err(Error::Io);
        }
        let len = result as usize;
        log("recvmsg", len as i64);
        if len == 0 {
            return Err(Error::Closed);
        }
        let mut received_fd = None;
        if http.controllen >= 20 {
            // SAFETY: the kernel wrote a cmsg header plus one int into
            // `control`; the buffer is larger than the minimum.
            unsafe {
                let header = ptr::read(control.as_ptr() as *const CmsgHdr);
                if header.level == SOL_SOCKET && header.kind == SCM_RIGHTS {
                    received_fd = Some(ptr::read((control.as_ptr() as *const u8).add(16) as *const i32));
                }
            }
        }
        Ok(Some((len, received_fd)))
    }

    fn create_shm(&mut self, len: usize) -> Result<Shm, Error> {
        // The kernel maps page-rounded lengths; the memfd must be at least
        // that large or file_mmap rejects the mapping with EINVAL.
        let len = (len + 4095) & !4095;
        let name = b"rkos-surface\0";
        let fd = match checked(unsafe { syscall3(NR::memfd_create, name.as_ptr() as u64, 0, 0) }, "memfd") {
            Ok(fd) => fd as Fd,
            Err(_) => return Err(Error::Io),
        };
        if checked(unsafe { syscall3(NR::ftruncate, fd as u64, len as u64, 0) }, "ftruncate").is_err() {
            unsafe {
                syscall3(NR::close, fd as u64, 0, 0);
            }
            return Err(Error::Io);
        }
        log("mmap_len", len as i64);
        let ptr = unsafe {
            syscall6(
                NR::mmap,
                0,
                len as u64,
                PROT_READ | PROT_WRITE,
                MAP_SHARED,
                fd as u64,
                0,
            )
        };
        if ptr < 0 || ptr == 0 {
            log("mmap", ptr);
            log_errno("mmap", ptr);
            unsafe {
                syscall3(NR::close, fd as u64, 0, 0);
            }
            return Err(Error::Io);
        }
        log("mmap_ok", ptr);
        Ok(Shm::new(ptr as *mut u8, len, fd))
    }

    fn set_nonblocking(&mut self) -> Result<(), Error> {
        // F_SETFL = 4, O_NONBLOCK = 0o4000.
        let result = unsafe { syscall3(NR::fcntl, self.socket as u64, 4, 0o4000) };
        if result < 0 { Err(Error::Io) } else { Ok(()) }
    }
    fn set_blocking(&mut self) -> Result<(), Error> {
        // F_SETFL = 4, flags = 0 (clear O_NONBLOCK).
        let result = unsafe { syscall3(NR::fcntl, self.socket as u64, 4, 0) };
        if result < 0 { Err(Error::Io) } else { Ok(()) }
    }

    fn release_shm(&mut self, shm: Shm) {
        unsafe {
            syscall3(NR::munmap, shm.ptr as u64, shm.len as u64, 0);
            syscall3(NR::close, shm.fd as u64, 0, 0);
        }
    }
}

impl Drop for UnixTransport {
    fn drop(&mut self) {
        unsafe {
            syscall3(NR::close, self.socket as u64, 0, 0);
        }
    }
}

/// Connect to the compositor at `/run/de.sock` (or a custom path).
pub fn connect(path: &str) -> Result<Client<UnixTransport>, Error> {
    Client::connect(UnixTransport::connect(path)?, "rkos-app")
}
