//! A small `libc`-compatible socket surface on top of [`rkos_sys`].
//!
//! `std`'s generic socket layer (`sys/net/connection/socket/mod.rs`) is
//! written against `libc` (`c::socket`, `c::bind`, `c::send`, `c![]`
//! structures, `getaddrinfo`, ...). On rkos there is no libc, so this module
//! provides exactly the subset that layer needs — the same names, the same
//! signatures and the same `sockaddr` layouts.
//!
//! Error convention: every function returns `>= 0` on success and `-errno` on
//! failure (the rkos syscall convention). The PAL's
//! [`cvt`](super::cvt) translates negative values into `io::Error`, so the
//! generic code keeps working unchanged.
//!
//! IPv4 is fully wired; IPv6 structures/constants exist so parsing and
//! `[::1]:80`-style addresses keep working, but the kernel reports
//! `EAFNOSUPPORT` for `AF_INET6` sockets until the network stack grows IPv6.

#![allow(non_camel_case_types)]

use crate::boxed::Box;
use crate::ffi::CStr;
use core::mem;
use core::ptr;
use core::slice;

use crate::net::{IpAddr, Ipv4Addr};
use crate::vec::Vec;

use rkos_sys::net as sysnet;
use rkos_sys::net::SockAddrBuf;

use super::sockaddr::SockAddr;

/// `AF_INET` (public: `socket/mod.rs` matches on `c::AF_INET`).
pub const AF_INET: c_int = 2;
/// `AF_INET6`.
pub const AF_INET6: c_int = 10;

pub type c_int = i32;
pub type c_uint = u32;
pub type c_char = crate::ffi::c_char;
pub type c_void = core::ffi::c_void;
pub type sa_family_t = u16;
pub type socklen_t = u32;
pub type time_t = i64;

// ---------------------------------------------------------------------------
// constants
// ---------------------------------------------------------------------------

pub const SOCK_STREAM: c_int = 1;
pub const SOCK_DGRAM: c_int = 2;
pub const SOCK_CLOEXEC: c_int = 0o2_000_000;
pub const SOCK_NONBLOCK: c_int = 0o4000;

pub const SOL_SOCKET: c_int = 1;
pub const SO_REUSEADDR: c_int = 2;
pub const SO_TYPE: c_int = 3;
pub const SO_ERROR: c_int = 4;
pub const SO_BROADCAST: c_int = 6;
pub const SO_SNDBUF: c_int = 7;
pub const SO_RCVBUF: c_int = 8;
pub const SO_KEEPALIVE: c_int = 9;
pub const SO_LINGER: c_int = 13;
pub const SO_RCVTIMEO: c_int = 20;
pub const SO_SNDTIMEO: c_int = 21;

pub const IPPROTO_IP: c_int = 0;
pub const IPPROTO_TCP: c_int = 6;
pub const IPPROTO_UDP: c_int = 17;
pub const IPPROTO_IPV6: c_int = 41;

pub const IP_TTL: c_int = 2;
pub const IP_MULTICAST_TTL: c_int = 33;
pub const IP_MULTICAST_LOOP: c_int = 34;
pub const IP_ADD_MEMBERSHIP: c_int = 35;
pub const IP_DROP_MEMBERSHIP: c_int = 36;

pub const IPV6_UNICAST_HOPS: c_int = 16;
pub const IPV6_MULTICAST_HOPS: c_int = 18;
pub const IPV6_MULTICAST_LOOP: c_int = 19;
pub const IPV6_JOIN_GROUP: c_int = 20;
pub const IPV6_LEAVE_GROUP: c_int = 21;
pub const IPV6_V6ONLY: c_int = 26;
/// Linux name for [`IPV6_JOIN_GROUP`].
pub const IPV6_ADD_MEMBERSHIP: c_int = IPV6_JOIN_GROUP;
/// Linux name for [`IPV6_LEAVE_GROUP`].
pub const IPV6_DROP_MEMBERSHIP: c_int = IPV6_LEAVE_GROUP;

pub const TCP_NODELAY: c_int = 1;

pub const SHUT_RD: c_int = 0;
pub const SHUT_WR: c_int = 1;
pub const SHUT_RDWR: c_int = 2;

pub const MSG_PEEK: c_int = 0x2;
pub const MSG_NOSIGNAL: c_int = 0x4000;

pub const EINTR: c_int = 4;
pub const EFAULT: c_int = 14;
pub const EINVAL: c_int = 22;
pub const ENOSYS: c_int = 38;
pub const EMSGSIZE: c_int = 90;
pub const EAFNOSUPPORT: c_int = 97;
pub const EISCONN: c_int = 106;
pub const EINPROGRESS: c_int = 115;

pub const AI_PASSIVE: c_int = 1;
pub const AI_CANONNAME: c_int = 2;
pub const AI_NUMERICHOST: c_int = 4;
pub const AI_NUMERICSERV: c_int = 0x400;
pub const AI_ADDRCONFIG: c_int = 32;

pub const EAI_NONAME: c_int = -2;
pub const EAI_AGAIN: c_int = -3;
pub const EAI_FAIL: c_int = -4;
pub const EAI_FAMILY: c_int = -6;
pub const EAI_SOCKTYPE: c_int = -7;
pub const EAI_SERVICE: c_int = -8;
pub const EAI_MEMORY: c_int = -10;
pub const EAI_SYSTEM: c_int = -11;
pub const EAI_OVERFLOW: c_int = -12;

// ---------------------------------------------------------------------------
// structures (Linux AArch64 layouts)
// ---------------------------------------------------------------------------

/// `struct in_addr`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct in_addr {
    pub s_addr: u32,
}

/// `struct in6_addr`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct in6_addr {
    pub s6_addr: [u8; 16],
}

/// `struct sockaddr` (opaque address header).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct sockaddr {
    pub sa_family: sa_family_t,
    pub sa_data: [u8; 14],
}

/// `struct sockaddr_in`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct sockaddr_in {
    pub sin_family: sa_family_t,
    pub sin_port: u16,
    pub sin_addr: in_addr,
    pub sin_zero: [u8; 8],
}

/// `struct sockaddr_in6`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct sockaddr_in6 {
    pub sin6_family: sa_family_t,
    pub sin6_port: u16,
    pub sin6_flowinfo: u32,
    pub sin6_addr: in6_addr,
    pub sin6_scope_id: u32,
}

/// `struct sockaddr_storage`: 128 bytes, 8-byte aligned on AArch64.
#[repr(C, align(8))]
#[derive(Clone, Copy)]
pub struct sockaddr_storage {
    pub ss_family: sa_family_t,
    __pad: [u8; 126],
}

impl Default for sockaddr_storage {
    fn default() -> Self {
        Self {
            ss_family: 0,
            __pad: [0; 126],
        }
    }
}

/// `struct addrinfo`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct addrinfo {
    pub ai_flags: c_int,
    pub ai_family: c_int,
    pub ai_socktype: c_int,
    pub ai_protocol: c_int,
    pub ai_addrlen: socklen_t,
    pub ai_addr: *mut sockaddr,
    pub ai_canonname: *mut c_char,
    pub ai_next: *mut addrinfo,
}

/// `struct timeval`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct timeval {
    pub tv_sec: time_t,
    pub tv_usec: i64,
}

/// `struct linger`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct linger {
    pub l_onoff: c_int,
    pub l_linger: c_int,
}

/// `struct ip_mreq` (IPv4 multicast join).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ip_mreq {
    pub imr_multiaddr: in_addr,
    pub imr_interface: in_addr,
}

/// `struct ipv6_mreq` (IPv6 multicast join).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ipv6_mreq {
    pub ipv6mr_multiaddr: in6_addr,
    pub ipv6mr_interface: c_uint,
}

const _: () = assert!(mem::size_of::<sockaddr>() == 16);
const _: () = assert!(mem::size_of::<sockaddr_in>() == 16);
const _: () = assert!(mem::size_of::<sockaddr_in6>() == 28);
const _: () = assert!(mem::size_of::<sockaddr_storage>() == 128);
const _: () = assert!(mem::align_of::<sockaddr_storage>() == 8);
const _: () = assert!(mem::size_of::<timeval>() == 16);

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

fn errno(code: rkos_sys::Errno) -> c_int {
    -code.raw()
}

/// Borrow a caller `sockaddr` as an encoded address buffer.
unsafe fn addr_from_raw(addr: *const sockaddr, len: socklen_t) -> Option<SockAddrBuf> {
    let len = len as usize;
    if addr.is_null() || len < 2 || len > 128 {
        return None;
    }
    // SAFETY: the caller guarantees `addr..addr+len` is readable.
    let bytes = unsafe { slice::from_raw_parts(addr as *const u8, len) };
    SockAddrBuf::from_bytes(bytes)
}

/// Write an encoded address back to the caller's `sockaddr`/`socklen_t`.
fn addr_to_raw(addr: *mut sockaddr, len: *mut socklen_t, value: &SockAddrBuf) -> c_int {
    if addr.is_null() || len.is_null() {
        return -EFAULT;
    }
    // SAFETY: the caller guarantees a writable sockaddr of at least `*len`
    // bytes. We never write more than the caller's capacity.
    unsafe {
        let capacity = *len as usize;
        let count = value.len().min(capacity).min(128);
        ptr::copy_nonoverlapping(value.raw().as_ptr(), addr as *mut u8, count);
        *len = value.len() as socklen_t;
    }
    0
}

// ---------------------------------------------------------------------------
// socket calls
// ---------------------------------------------------------------------------

/// `socket(2)`.
pub unsafe fn socket(domain: c_int, ty: c_int, protocol: c_int) -> c_int {
    match sysnet::socket(domain, ty, protocol) {
        Ok(fd) => fd,
        Err(e) => errno(e),
    }
}

/// `bind(2)`.
pub unsafe fn bind(fd: c_int, addr: *const sockaddr, len: socklen_t) -> c_int {
    // SAFETY: caller contract for `addr`/`len`.
    let Some(value) = (unsafe { addr_from_raw(addr, len) }) else {
        return -EINVAL;
    };
    match sysnet::bind(fd, &value) {
        Ok(()) => 0,
        Err(e) => errno(e),
    }
}

/// `listen(2)`.
pub unsafe fn listen(fd: c_int, backlog: c_int) -> c_int {
    match sysnet::listen(fd, backlog) {
        Ok(()) => 0,
        Err(e) => errno(e),
    }
}

/// `accept(2)`.
pub unsafe fn accept(fd: c_int, addr: *mut sockaddr, len: *mut socklen_t) -> c_int {
    accept4(fd, addr, len, 0)
}

/// `accept4(2)`.
pub unsafe fn accept4(
    fd: c_int,
    addr: *mut sockaddr,
    len: *mut socklen_t,
    flags: c_int,
) -> c_int {
    let mut storage = SockAddrBuf::new();
    match sysnet::accept4(fd, flags, &mut storage) {
        Ok(new_fd) => {
            if !addr.is_null() && !len.is_null() {
                let _ = addr_to_raw(addr, len, &storage);
            }
            new_fd
        }
        Err(e) => errno(e),
    }
}

/// `connect(2)`.
pub unsafe fn connect(fd: c_int, addr: *const sockaddr, len: socklen_t) -> c_int {
    // SAFETY: caller contract for `addr`/`len`.
    let Some(value) = (unsafe { addr_from_raw(addr, len) }) else {
        return -EINVAL;
    };
    match sysnet::connect(fd, &value) {
        Ok(()) => 0,
        Err(e) => errno(e),
    }
}

/// `send(2)`.
pub unsafe fn send(fd: c_int, buf: *const c_void, len: usize, flags: c_int) -> isize {
    if buf.is_null() && len != 0 {
        return -EFAULT as isize;
    }
    // SAFETY: the caller guarantees `buf..buf+len` is readable.
    let bytes = unsafe { slice::from_raw_parts(buf as *const u8, len) };
    match sysnet::send(fd, bytes, flags as u32) {
        Ok(n) => n as isize,
        Err(e) => errno(e) as isize,
    }
}

/// `recv(2)`.
pub unsafe fn recv(fd: c_int, buf: *mut c_void, len: usize, flags: c_int) -> isize {
    if buf.is_null() && len != 0 {
        return -EFAULT as isize;
    }
    // SAFETY: the caller guarantees `buf..buf+len` is writable.
    let bytes = unsafe { slice::from_raw_parts_mut(buf as *mut u8, len) };
    match sysnet::recv(fd, bytes, flags as u32) {
        Ok(n) => n as isize,
        Err(e) => errno(e) as isize,
    }
}

/// `sendto(2)`; a null `addr` means "connected socket".
pub unsafe fn sendto(
    fd: c_int,
    buf: *const c_void,
    len: usize,
    flags: c_int,
    addr: *const sockaddr,
    addrlen: socklen_t,
) -> isize {
    if buf.is_null() && len != 0 {
        return -EFAULT as isize;
    }
    // SAFETY: the caller guarantees the buffers.
    let bytes = unsafe { slice::from_raw_parts(buf as *const u8, len) };
    let result = if addr.is_null() {
        sysnet::send_connected(fd, bytes, flags as u32)
    } else {
        // SAFETY: caller contract for `addr`/`addrlen`.
        match unsafe { addr_from_raw(addr, addrlen) } {
            Some(value) => sysnet::sendto(fd, bytes, flags as u32, &value),
            None => return -EINVAL as isize,
        }
    };
    match result {
        Ok(n) => n as isize,
        Err(e) => errno(e) as isize,
    }
}

/// `recvfrom(2)`; a null `addr` discards the sender address.
pub unsafe fn recvfrom(
    fd: c_int,
    buf: *mut c_void,
    len: usize,
    flags: c_int,
    addr: *mut sockaddr,
    addrlen: *mut socklen_t,
) -> isize {
    if buf.is_null() && len != 0 {
        return -EFAULT as isize;
    }
    // SAFETY: the caller guarantees the buffers.
    let bytes = unsafe { slice::from_raw_parts_mut(buf as *mut u8, len) };
    if addr.is_null() || addrlen.is_null() {
        return match sysnet::recv_connected(fd, bytes, flags as u32) {
            Ok(n) => n as isize,
            Err(e) => errno(e) as isize,
        };
    }
    let mut storage = SockAddrBuf::new();
    match sysnet::recvfrom(fd, bytes, flags as u32, &mut storage) {
        Ok(n) => {
            let _ = addr_to_raw(addr, addrlen, &storage);
            n as isize
        }
        Err(e) => errno(e) as isize,
    }
}

/// `getsockname(2)`.
pub unsafe fn getsockname(fd: c_int, addr: *mut sockaddr, len: *mut socklen_t) -> c_int {
    let mut storage = SockAddrBuf::new();
    match sysnet::getsockname(fd, &mut storage) {
        Ok(()) => addr_to_raw(addr, len, &storage),
        Err(e) => errno(e),
    }
}

/// `getpeername(2)`.
pub unsafe fn getpeername(fd: c_int, addr: *mut sockaddr, len: *mut socklen_t) -> c_int {
    let mut storage = SockAddrBuf::new();
    match sysnet::getpeername(fd, &mut storage) {
        Ok(()) => addr_to_raw(addr, len, &storage),
        Err(e) => errno(e),
    }
}

/// `setsockopt(2)` with a raw value.
pub unsafe fn setsockopt(
    fd: c_int,
    level: c_int,
    name: c_int,
    value: *const c_void,
    len: socklen_t,
) -> c_int {
    let len = len as usize;
    if (value.is_null() && len != 0) || len > 256 {
        return -EINVAL;
    }
    // SAFETY: the caller guarantees `value..value+len` is readable.
    let bytes = unsafe { slice::from_raw_parts(value as *const u8, len) };
    match sysnet::setsockopt(fd, level, name, bytes) {
        Ok(()) => 0,
        Err(e) => errno(e),
    }
}

/// `getsockopt(2)` with a raw value.
pub unsafe fn getsockopt(
    fd: c_int,
    level: c_int,
    name: c_int,
    value: *mut c_void,
    len: *mut socklen_t,
) -> c_int {
    if value.is_null() || len.is_null() {
        return -EFAULT;
    }
    // SAFETY: the caller guarantees `*len` bytes are writable at `value`.
    unsafe {
        let capacity = *len as usize;
        if capacity == 0 || capacity > 256 {
            return -EINVAL;
        }
        let bytes = slice::from_raw_parts_mut(value as *mut u8, capacity);
        match sysnet::getsockopt(fd, level, name, bytes) {
            Ok(n) => {
                *len = n as socklen_t;
                0
            }
            Err(e) => errno(e),
        }
    }
}

/// `shutdown(2)`.
pub unsafe fn shutdown(fd: c_int, how: c_int) -> c_int {
    match sysnet::shutdown(fd, how) {
        Ok(()) => 0,
        Err(e) => errno(e),
    }
}

// ---------------------------------------------------------------------------
// getaddrinfo replacement
// ---------------------------------------------------------------------------

fn sockaddr_for(ip: IpAddr) -> (sockaddr_storage, socklen_t) {
    let mut storage = sockaddr_storage::default();
    let mut raw = [0u8; 128];
    let len = SockAddr::from_socket_addr(crate::net::SocketAddr::new(ip, 0))
        .encode(&mut raw)
        .unwrap_or(0);
    // SAFETY: `storage` is exactly 128 bytes and writable.
    unsafe {
        ptr::copy_nonoverlapping(raw.as_ptr(), &mut storage as *mut _ as *mut u8, 128);
    }
    (storage, len as socklen_t)
}

fn push_addrinfo(
    head: &mut *mut addrinfo,
    tail: &mut *mut addrinfo,
    ip: IpAddr,
    family: c_int,
    socktype: c_int,
    protocol: c_int,
) {
    let (storage, addrlen) = sockaddr_for(ip);
    let real_family = if ip.is_ipv4() { AF_INET } else { AF_INET6 };
    let addr = Box::into_raw(Box::new(storage));
    let node = addrinfo {
        ai_flags: 0,
        ai_family: if family == 0 { real_family } else { family },
        ai_socktype: socktype,
        ai_protocol: protocol,
        ai_addrlen: addrlen,
        ai_addr: addr as *mut sockaddr,
        ai_canonname: ptr::null_mut(),
        ai_next: ptr::null_mut(),
    };
    let node = Box::into_raw(Box::new(node));
    if head.is_null() {
        *head = node;
    } else {
        // SAFETY: `tail` points to the previous node's `ai_next` slot.
        unsafe { (**tail).ai_next = node };
    }
    *tail = node;
}

/// `getaddrinfo(3)` replacement.
///
/// `service` is ignored (std always resolves the port separately); `node`
/// supports numeric addresses, `/etc/hosts`, `localhost` and the DNS stub.
pub unsafe fn getaddrinfo(
    node: *const c_char,
    service: *const c_char,
    hints: *const addrinfo,
    res: *mut *mut addrinfo,
) -> c_int {
    if res.is_null() {
        return EAI_FAIL;
    }
    // SAFETY: `res` is writable per contract.
    unsafe { *res = ptr::null_mut() };

    let (family, socktype, protocol, flags) = if hints.is_null() {
        (0, SOCK_STREAM, 0, 0)
    } else {
        // SAFETY: caller passes a valid hints struct or null.
        unsafe {
            (
                (*hints).ai_family,
                (*hints).ai_socktype,
                (*hints).ai_protocol,
                (*hints).ai_flags,
            )
        }
    };
    if family != 0 && family != AF_INET && family != AF_INET6 {
        return EAI_FAMILY;
    }
    if !service.is_null() && flags & AI_NUMERICSERV == 0 {
        // A named service would need /etc/services; not part of the stub.
        return EAI_SERVICE;
    }

    let mut ips: Vec<IpAddr> = Vec::new();
    if node.is_null() {
        let ip = if flags & AI_PASSIVE != 0 {
            IpAddr::V4(Ipv4Addr::UNSPECIFIED)
        } else {
            IpAddr::V4(Ipv4Addr::LOCALHOST)
        };
        ips.push(ip);
    } else {
        // SAFETY: `node` is a NUL-terminated string per contract.
        let Ok(host) = unsafe { CStr::from_ptr(node as *const core::ffi::c_char) }.to_str() else {
            return EAI_NONAME;
        };
        if flags & AI_NUMERICHOST != 0 {
            match host.parse::<IpAddr>() {
                Ok(ip) => ips.push(ip),
                Err(_) => return EAI_NONAME,
            }
        } else {
            match super::resolve::lookup_ips(host) {
                Ok(found) => ips = found,
                Err(e) => {
                    return match e.kind() {
                        crate::io::ErrorKind::TimedOut => EAI_AGAIN,
                        crate::io::ErrorKind::NotFound => EAI_NONAME,
                        _ => EAI_FAIL,
                    }
                }
            }
        }
    }

    let mut head: *mut addrinfo = ptr::null_mut();
    let mut tail: *mut addrinfo = ptr::null_mut();
    let mut count = 0usize;
    for ip in ips {
        let matches = match ip {
            IpAddr::V4(_) => family == 0 || family == AF_INET,
            IpAddr::V6(_) => family == 0 || family == AF_INET6,
        };
        if !matches {
            continue;
        }
        push_addrinfo(&mut head, &mut tail, ip, family, socktype, protocol);
        count += 1;
    }
    if count == 0 {
        return EAI_NONAME;
    }
    // SAFETY: `res` is writable per contract.
    unsafe { *res = head };
    0
}

/// `freeaddrinfo(3)`.
pub unsafe fn freeaddrinfo(mut res: *mut addrinfo) {
    // SAFETY: `res` was produced by [`getaddrinfo`] (or is null).
    unsafe {
        while !res.is_null() {
            let node = Box::from_raw(res);
            if !node.ai_addr.is_null() {
                drop(Box::from_raw(node.ai_addr as *mut sockaddr_storage));
            }
            res = node.ai_next;
        }
    }
}

/// `gai_strerror(3)`.
pub fn gai_strerror(code: c_int) -> *const c_char {
    let text: &'static [u8] = match code {
        EAI_NONAME => b"Name or service not known\0",
        EAI_AGAIN => b"Temporary failure in name resolution\0",
        EAI_FAIL => b"Non-recoverable failure in name resolution\0",
        EAI_FAMILY => b"Address family not supported\0",
        EAI_SOCKTYPE => b"Socket type not supported\0",
        EAI_SERVICE => b"Service not supported\0",
        EAI_MEMORY => b"Out of memory\0",
        EAI_SYSTEM => b"System error\0",
        EAI_OVERFLOW => b"Buffer overflow\0",
        _ => b"Unknown error\0",
    };
    text.as_ptr()
}
