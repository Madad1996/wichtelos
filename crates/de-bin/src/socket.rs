//! AF_UNIX `SOCK_SEQPACKET` server for `/run/de.sock`.
//!
//! The platform-independent [`crate::surface_server::SurfaceServer`] owns the
//! protocol logic; this module only accepts clients and moves byte messages +
//! `SCM_RIGHTS` fds. It is compiled only into the AArch64 `de.elf` binary.

use alloc::vec::Vec;
use core::arch::asm;
use core::ptr;

use rkos_surface::wire::Event;

use rkos_linux_abi::abi::NR;

const AF_UNIX: u64 = 1;
const SOCK_SEQPACKET: u64 = 5;
const SOCK_NONBLOCK: u64 = 0x800;
const SOL_SOCKET: i32 = 1;
const SCM_RIGHTS: i32 = 1;
const MSG_DONTWAIT: u64 = 0x40;
// Surface wire messages are small; 64 KiB per recv exhausted the DE bump
// allocator (no free), which showed up as "de: panic: memory allocation ...".
const MAX_MSG: usize = 4096;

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

fn check(value: i64) -> Option<i64> {
    (value >= 0).then_some(value)
}

/// Listening `/run/de.sock` socket.
pub struct Server {
    listen: i32,
}

impl Server {
    pub fn bind() -> Result<Self, &'static str> {
        let fd = check(unsafe { syscall3(NR::socket, AF_UNIX, SOCK_SEQPACKET | SOCK_NONBLOCK, 0) })
            .ok_or("socket failed")? as i32;
        let path = b"/run/de.sock";
        let mut address = SockAddrUn {
            family: AF_UNIX as u16,
            path: [0; 108],
        };
        address.path[..path.len()].copy_from_slice(path);
        let bound = check(unsafe {
            syscall3(
                NR::bind,
                fd as u64,
                &address as *const SockAddrUn as u64,
                (2 + path.len() + 1) as u64,
            )
        });
        if bound.is_none() || check(unsafe { syscall3(NR::listen, fd as u64, 8, 0) }).is_none() {
            unsafe {
                syscall3(NR::close, fd as u64, 0, 0);
            }
            return Err("bind/listen /run/de.sock failed");
        }
        Ok(Self { listen: fd })
    }

    /// Accept one pending client (nonblocking).
    pub fn accept(&mut self) -> Option<Client> {
        let fd = unsafe { syscall6(NR::accept4, self.listen as u64, 0, 0, SOCK_NONBLOCK, 0, 0) };
        let fd = check(fd)? as i32;
        Some(Client {
            fd,
            closed: false,
            buffer: [0; MAX_MSG],
            send_buffer: Vec::new(),
        })
    }
}

/// One accepted client connection.
pub struct Client {
    fd: i32,
    closed: bool,
    /// Reused receive buffer. The DE bump allocator never frees, so allocating
    /// this (or a `Vec`) per `recv` drained the heap even while every client
    /// was idle; keep one buffer per connection instead.
    buffer: [u8; MAX_MSG],
    /// Reused encode buffer for `send_event` (no per-event allocation).
    send_buffer: Vec<u8>,
}

impl Client {
    /// Receive one whole wire message and an optional `SCM_RIGHTS` fd.
    ///
    /// The returned slice points into the client's reusable receive buffer;
    /// it is valid until the next call on this `Client`. No allocation happens
    /// per message (or per idle poll).
    pub fn recv(&mut self) -> Option<(&[u8], Option<i32>)> {
        let mut control = [0u64; 8];
        let mut iov = IoVec {
            base: self.buffer.as_mut_ptr(),
            len: self.buffer.len(),
        };
        let mut hdr = MsgHdr {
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
        let received = unsafe {
            syscall3(
                NR::recvmsg,
                self.fd as u64,
                &mut hdr as *mut MsgHdr as u64,
                MSG_DONTWAIT,
            )
        };
        let length = match check(received) {
            Some(0) => {
                self.closed = true;
                return None;
            }
            None => return None,
            Some(length) => (length as usize).min(self.buffer.len()),
        };
        let mut received_fd = None;
        if hdr.controllen >= 20 {
            unsafe {
                let header = ptr::read(control.as_ptr() as *const CmsgHdr);
                if header.level == SOL_SOCKET && header.kind == SCM_RIGHTS {
                    received_fd = Some(ptr::read(
                        (control.as_ptr() as *const u8).add(16) as *const i32
                    ));
                }
            }
        }
        Some((&self.buffer[..length], received_fd))
    }

    /// Encode and send one event, reusing this client's send buffer.
    pub fn send_event(&mut self, event: &Event) -> bool {
        let mut bytes = core::mem::take(&mut self.send_buffer);
        event.encode_into(&mut bytes);
        let sent = self.send(&bytes);
        self.send_buffer = bytes;
        sent
    }

    /// Send one wire message.
    pub fn send(&mut self, bytes: &[u8]) -> bool {
        let mut iov = IoVec {
            base: bytes.as_ptr() as *mut u8,
            len: bytes.len(),
        };
        let mut hdr = MsgHdr {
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
        let result = unsafe {
            syscall3(
                NR::sendmsg,
                self.fd as u64,
                &mut hdr as *mut MsgHdr as u64,
                0,
            )
        };
        check(result).is_some()
    }

    /// True once `recv` observed EOF (client closed the socket).
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// Close the connection fd exactly once.
    pub fn close(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        unsafe {
            syscall3(NR::close, self.fd as u64, 0, 0);
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.close();
    }
}
