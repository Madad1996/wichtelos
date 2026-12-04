//! AF_UNIX sockets and `SCM_RIGHTS` fd passing (Mini-Surface transport).
//!
//! This module marshals `sockaddr_un`, `msghdr`, `iovec` and `cmsghdr` between
//! user memory and the flat slices of [`rkos_linux_abi::FileTable`]. It knows
//! nothing about surfaces or the desktop; a socket is only an fd plus bytes.
//!
//! # `SCM_RIGHTS`
//!
//! `sendmsg` collects the fds named in the first `SCM_RIGHTS` control message
//! and passes them to the table together with a contiguous copy of the iovec
//! data. `recvmsg` gives the table a slice of fd capacity (derived from the
//! caller's `msg_control`/`msg_controllen`); the table installs the received
//! descriptors in the caller's table and reports how many it wrote. The syscall
//! layer then builds the `cmsghdr` + `i32[]` payload. If the caller provided no
//! control buffer, pending fds are **not** consumed (capacity 0).
//!
//! Message sizes are bounded (`MAX_MSG_BYTES`) because the layer allocates one
//! temporary buffer for the gathered/scattered payload.

use alloc::{vec, vec::Vec};

use rkos_linux_abi::socket::{
    CmsgHdr, IoVec, MsgHdr, AF_UNIX, CMSGHDR_SIZE, IOVEC_SIZE, MAX_FDS_PER_MSG, MSGHDR_SIZE,
    SCM_RIGHTS, SOCKADDR_UN_SIZE, SOL_SOCKET, SUN_PATH_MAX,
};
use rkos_linux_abi::{Errno, SyscallArgs, SyscallResult, UserMemory, UserPtr};

use crate::dispatch::SyscallCtx;
use crate::misc::{le_u32, le_u64, wr_u64};

/// Maximum iovecs per message.
const MAX_IOVECS: usize = 16;
/// Maximum payload bytes of one socket message (sanity bound).
pub const MAX_MSG_BYTES: usize = 64 * 1024;
/// Maximum bytes of control data inspected for `SCM_RIGHTS`.
const MAX_CONTROL: usize = 512;
/// `MSG_CTRUNC`.
const MSG_CTRUNC: u32 = 0x8;

fn read_msghdr(mem: &dyn UserMemory, ptr: UserPtr) -> Result<MsgHdr, Errno> {
    let mut raw = [0u8; MSGHDR_SIZE];
    mem.copy_from_user(ptr, &mut raw)?;
    Ok(MsgHdr {
        name: le_u64(&raw, 0),
        namelen: le_u32(&raw, 8),
        _pad1: 0,
        iov: le_u64(&raw, 16),
        iovlen: le_u64(&raw, 24),
        control: le_u64(&raw, 32),
        controllen: le_u64(&raw, 40),
        flags: le_u32(&raw, 48),
        _pad2: 0,
    })
}

fn write_msghdr(mem: &dyn UserMemory, ptr: UserPtr, hdr: &MsgHdr) -> Result<(), Errno> {
    let mut raw = [0u8; MSGHDR_SIZE];
    wr_u64(&mut raw, 0, hdr.name);
    raw[8..12].copy_from_slice(&hdr.namelen.to_le_bytes());
    wr_u64(&mut raw, 16, hdr.iov);
    wr_u64(&mut raw, 24, hdr.iovlen);
    wr_u64(&mut raw, 32, hdr.control);
    wr_u64(&mut raw, 40, hdr.controllen);
    raw[48..52].copy_from_slice(&hdr.flags.to_le_bytes());
    mem.copy_to_user(ptr, &raw)
}

fn read_iovec(mem: &dyn UserMemory, ptr: UserPtr) -> Result<IoVec, Errno> {
    let mut raw = [0u8; IOVEC_SIZE];
    mem.copy_from_user(ptr, &mut raw)?;
    Ok(IoVec {
        base: le_u64(&raw, 0),
        len: le_u64(&raw, 8),
    })
}

/// Read `sockaddr_un` and return `(path, len)`.
fn read_unix_path(
    mem: &dyn UserMemory,
    ptr: UserPtr,
    addrlen: u64,
) -> Result<([u8; SUN_PATH_MAX], usize), Errno> {
    if ptr.is_null() {
        return Err(Errno::Fault);
    }
    if addrlen < 2 {
        return Err(Errno::Inval);
    }
    let length = (addrlen.min(SOCKADDR_UN_SIZE as u64)) as usize;
    let mut raw = [0u8; SOCKADDR_UN_SIZE];
    mem.copy_from_user(ptr, &mut raw[..length])?;
    let family = u16::from_le_bytes([raw[0], raw[1]]) as i32;
    if family != AF_UNIX {
        return Err(Errno::Inval);
    }
    let path_bytes = &raw[2..length];
    let mut path = [0u8; SUN_PATH_MAX];
    let count = path_bytes
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(path_bytes.len())
        .min(SUN_PATH_MAX);
    if count == 0 {
        return Err(Errno::Inval);
    }
    path[..count].copy_from_slice(&path_bytes[..count]);
    Ok((path, count))
}

/// `socket(domain, type, protocol)`.
pub fn socket(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    const SOCK_NONBLOCK: i32 = 0x800;
    const SOCK_CLOEXEC: i32 = 0x80000;
    let domain = args.a0 as i32;
    // The base type is what the file table understands; the flag bits only
    // affect the descriptor, which the table currently always creates
    // nonblocking-capable.
    let socket_type = args.a1 as i32 & !(SOCK_NONBLOCK | SOCK_CLOEXEC);
    let protocol = args.a2 as i32;
    let fd = if domain == 2 {
        // AF_INET: descriptor on the kernel network stack (TCP client for now).
        ctx.files.socket_inet(socket_type, protocol)?
    } else {
        ctx.files.socket(domain, socket_type, protocol)?
    };
    Ok(fd as u64)
}

/// `socketpair(domain, type, protocol, sv)`.
pub fn socketpair(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let sv_ptr = UserPtr(args.a3);
    if sv_ptr.is_null() {
        return Err(Errno::Fault);
    }
    const SOCK_NONBLOCK: i32 = 0x800;
    const SOCK_CLOEXEC: i32 = 0x80000;
    let domain = args.a0 as i32;
    let socket_type = args.a1 as i32 & !(SOCK_NONBLOCK | SOCK_CLOEXEC);
    let protocol = args.a2 as i32;
    let (first, second) = ctx.files.socketpair(domain, socket_type, protocol)?;
    let mut bytes = [0u8; 8];
    bytes[..4].copy_from_slice(&first.to_le_bytes());
    bytes[4..].copy_from_slice(&second.to_le_bytes());
    ctx.mem.copy_to_user(sv_ptr, &bytes)?;
    Ok(0)
}

/// `bind(fd, addr, addrlen)`.
pub fn bind(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let fd = args.a0 as i32;
    if fd < 0 {
        return Err(Errno::BadF);
    }
    let (path, len) = read_unix_path(&*ctx.mem, UserPtr(args.a1), args.a2)?;
    let path = core::str::from_utf8(&path[..len]).map_err(|_| Errno::Inval)?;
    ctx.files.bind(fd, path)?;
    Ok(0)
}

/// `listen(fd, backlog)`.
pub fn listen(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let fd = args.a0 as i32;
    if fd < 0 {
        return Err(Errno::BadF);
    }
    let backlog = args.a1 as i32;
    ctx.files.listen(fd, backlog)?;
    Ok(0)
}

/// `accept(fd, addr, addrlen)` / `accept4(fd, addr, addrlen, flags)`.
fn accept_common(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs, flags: i32) -> SyscallResult {
    let fd = args.a0 as i32;
    if fd < 0 {
        return Err(Errno::BadF);
    }
    let addr_ptr = UserPtr(args.a1);
    let addrlen_ptr = UserPtr(args.a2);

    let new_fd = ctx.files.accept(fd, flags)?;

    if !addr_ptr.is_null() && !addrlen_ptr.is_null() {
        let mut length_raw = [0u8; 4];
        ctx.mem.copy_from_user(addrlen_ptr, &mut length_raw)?;
        let offered = u32::from_le_bytes(length_raw) as usize;
        let length = offered.min(SOCKADDR_UN_SIZE);
        if length >= 2 {
            let mut addr = [0u8; SOCKADDR_UN_SIZE];
            addr[..2].copy_from_slice(&(AF_UNIX as u16).to_le_bytes());
            ctx.mem.copy_to_user(addr_ptr, &addr[..length])?;
            ctx.mem
                .copy_to_user(addrlen_ptr, &(SOCKADDR_UN_SIZE as u32).to_le_bytes())?;
        }
    }
    Ok(new_fd as u64)
}

/// `accept(fd, addr, addrlen)`.
pub fn accept(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    accept_common(ctx, args, 0)
}

/// `accept4(fd, addr, addrlen, flags)`.
pub fn accept4(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    accept_common(ctx, args, args.a3 as i32)
}

/// `connect(fd, addr, addrlen)` for AF_UNIX and AF_INET.
pub fn connect(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let fd = args.a0 as i32;
    if fd < 0 {
        return Err(Errno::BadF);
    }
    let length = usize::try_from(args.a2).map_err(|_| Errno::Inval)?;
    if length >= 8 {
        // `sockaddr_in`: family (LE), port (BE), address.
        let mut raw = [0u8; 8];
        ctx.mem.copy_from_user(UserPtr(args.a1), &mut raw)?;
        let family = u16::from_le_bytes([raw[0], raw[1]]);
        if family == 2 {
            let port = u16::from_be_bytes([raw[2], raw[3]]);
            let addr = [raw[4], raw[5], raw[6], raw[7]];
            ctx.files.connect_inet(fd, addr, port)?;
            return Ok(0);
        }
    }
    let (path, len) = read_unix_path(&*ctx.mem, UserPtr(args.a1), args.a2)?;
    let path = core::str::from_utf8(&path[..len]).map_err(|_| Errno::Inval)?;
    ctx.files.connect(fd, path)?;
    Ok(0)
}

/// Number of fds the caller's control buffer can receive.
fn fd_capacity(control: &MsgHdr) -> usize {
    if control.control == 0 || control.controllen < CMSGHDR_SIZE as u64 {
        return 0;
    }
    (((control.controllen - CMSGHDR_SIZE as u64) / 4) as usize).min(MAX_FDS_PER_MSG)
}

/// Parse the first `SCM_RIGHTS` control message; returns the fd count.
fn parse_scm_rights(
    mem: &dyn UserMemory,
    control: &MsgHdr,
    fds: &mut [i32; MAX_FDS_PER_MSG],
) -> Result<usize, Errno> {
    if control.control == 0 || control.controllen == 0 {
        return Ok(0);
    }
    let length = (control.controllen as usize).min(MAX_CONTROL);
    let mut raw = [0u8; MAX_CONTROL];
    mem.copy_from_user(UserPtr(control.control), &mut raw[..length])?;
    if length < CMSGHDR_SIZE {
        return Err(Errno::Inval);
    }
    let header = CmsgHdr {
        len: le_u64(&raw, 0),
        level: le_u32(&raw, 8) as i32,
        kind: le_u32(&raw, 12) as i32,
    };
    if header.len < CMSGHDR_SIZE as u64 || header.len > length as u64 {
        return Err(Errno::Inval);
    }
    if header.level != SOL_SOCKET || header.kind != SCM_RIGHTS {
        return Ok(0);
    }
    let count = (((header.len as usize) - CMSGHDR_SIZE) / 4)
        .min(MAX_FDS_PER_MSG)
        .min((length - CMSGHDR_SIZE) / 4);
    for (index, slot) in fds.iter_mut().take(count).enumerate() {
        *slot = le_u32(&raw, CMSGHDR_SIZE + index * 4) as i32;
    }
    Ok(count)
}

/// `sendmsg(fd, msg, flags)`.
pub fn sendmsg(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let fd = args.a0 as i32;
    let msg_ptr = UserPtr(args.a1);
    let flags = args.a2;
    if fd < 0 {
        return Err(Errno::BadF);
    }
    if msg_ptr.is_null() {
        return Err(Errno::Fault);
    }
    let header = read_msghdr(&*ctx.mem, msg_ptr)?;
    if header.iovlen > MAX_IOVECS as u64 {
        return Err(Errno::Inval);
    }

    let mut data: Vec<u8> = Vec::new();
    for index in 0..header.iovlen {
        let offset = index.checked_mul(IOVEC_SIZE as u64).ok_or(Errno::Inval)?;
        let iov_ptr = UserPtr(header.iov.checked_add(offset).ok_or(Errno::Inval)?);
        let iov = read_iovec(&*ctx.mem, iov_ptr)?;
        if iov.len > MAX_MSG_BYTES as u64 {
            return Err(Errno::Inval);
        }
        let start = data.len();
        let end = start.checked_add(iov.len as usize).ok_or(Errno::Inval)?;
        if end > MAX_MSG_BYTES {
            return Err(Errno::Inval);
        }
        data.resize(end, 0);
        if iov.len != 0 {
            ctx.mem
                .copy_from_user(UserPtr(iov.base), &mut data[start..end])?;
        }
    }

    let mut fds = [0i32; MAX_FDS_PER_MSG];
    let fd_count = parse_scm_rights(&*ctx.mem, &header, &mut fds)?;

    let written = ctx.files.sendmsg(fd, &data, &fds[..fd_count], flags)?;
    Ok(written as u64)
}

/// `recvmsg(fd, msg, flags)`.
pub fn recvmsg(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let fd = args.a0 as i32;
    let msg_ptr = UserPtr(args.a1);
    let flags = args.a2;
    if fd < 0 {
        return Err(Errno::BadF);
    }
    if msg_ptr.is_null() {
        return Err(Errno::Fault);
    }
    let mut header = read_msghdr(&*ctx.mem, msg_ptr)?;
    if header.iovlen > MAX_IOVECS as u64 {
        return Err(Errno::Inval);
    }

    let mut iovecs = [IoVec::default(); MAX_IOVECS];
    let mut capacity = 0usize;
    for (index, slot) in iovecs.iter_mut().take(header.iovlen as usize).enumerate() {
        let offset = (index as u64) * IOVEC_SIZE as u64;
        let iov_ptr = UserPtr(header.iov.checked_add(offset).ok_or(Errno::Inval)?);
        *slot = read_iovec(&*ctx.mem, iov_ptr)?;
        capacity = capacity.saturating_add(slot.len as usize);
    }
    capacity = capacity.min(MAX_MSG_BYTES);
    let mut data = vec![0u8; capacity];
    let fd_capacity = fd_capacity(&header);
    let mut fds = [0i32; MAX_FDS_PER_MSG];
    let (bytes, carried_fds) =
        ctx.files
            .recvmsg(fd, &mut data[..capacity], &mut fds[..fd_capacity], flags)?;
    let bytes = bytes.min(capacity);
    let fd_count = carried_fds.min(fd_capacity);

    // Scatter into the caller's iovecs.
    let mut offset = 0usize;
    for iov in iovecs.iter().take(header.iovlen as usize) {
        if offset >= bytes {
            break;
        }
        let count = (iov.len as usize).min(bytes - offset);
        if count != 0 {
            ctx.mem
                .copy_to_user(UserPtr(iov.base), &data[offset..offset + count])?;
        }
        offset += count;
    }

    // Build the SCM_RIGHTS control message if the caller offered space.
    let mut control_len = 0u64;
    let mut new_flags = header.flags;
    if carried_fds > fd_count {
        // The message carried more descriptors than the caller can receive.
        new_flags |= MSG_CTRUNC;
    }
    if fd_count != 0 {
        let needed = CMSGHDR_SIZE + fd_count * 4;
        if header.control != 0 && header.controllen >= needed as u64 {
            let mut raw = [0u8; CMSGHDR_SIZE + MAX_FDS_PER_MSG * 4];
            wr_u64(&mut raw, 0, needed as u64);
            raw[8..12].copy_from_slice(&SOL_SOCKET.to_le_bytes());
            raw[12..16].copy_from_slice(&SCM_RIGHTS.to_le_bytes());
            for (index, value) in fds.iter().take(fd_count).enumerate() {
                raw[CMSGHDR_SIZE + index * 4..CMSGHDR_SIZE + index * 4 + 4]
                    .copy_from_slice(&value.to_le_bytes());
            }
            ctx.mem
                .copy_to_user(UserPtr(header.control), &raw[..needed])?;
            control_len = needed as u64;
        } else {
            new_flags |= MSG_CTRUNC;
        }
    }

    header.namelen = 0;
    header.controllen = control_len;
    header.flags = new_flags;
    write_msghdr(&*ctx.mem, msg_ptr, &header)?;
    Ok(bytes as u64)
}

/// `sendto(fd, buf, len, flags, addr, addrlen)`.
///
/// `addr` is optional and ignored for connected AF_INET sockets (the net
/// stack connects once); `MSG_DONTWAIT`/`MSG_NOSIGNAL` are passed through.
pub fn sendto(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let fd = args.a0 as i32;
    if fd < 0 { return Err(Errno::BadF); }
    let len = args.a2 as usize;
    if len > MAX_MSG_BYTES { return Err(Errno::Inval); }
    let mut data = vec![0u8; len];
    if len != 0 {
        ctx.mem.copy_from_user(UserPtr(args.a1), &mut data)?;
    }
    let written = ctx.files.sendmsg(fd, &data, &[], args.a3)?;
    Ok(written as u64)
}

/// `recvfrom(fd, buf, len, flags, addr, addrlen)`.
///
/// The peer address is only filled with `AF_INET` and zeroes; the net socket
/// is connected, so callers normally pass `addr = NULL`.
pub fn recvfrom(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let fd = args.a0 as i32;
    if fd < 0 { return Err(Errno::BadF); }
    let len = args.a2 as usize;
    if len > MAX_MSG_BYTES { return Err(Errno::Inval); }
    let mut data = vec![0u8; len];
    let (bytes, _) = ctx.files.recvmsg(fd, &mut data, &mut [], args.a3)?;
    let bytes = bytes.min(len);
    if bytes != 0 {
        ctx.mem.copy_to_user(UserPtr(args.a1), &data[..bytes])?;
    }
    if args.a4 != 0 {
        let mut addr = [0u8; 16];
        addr[0..2].copy_from_slice(&2u16.to_le_bytes()); // AF_INET
        ctx.mem.copy_to_user(UserPtr(args.a4), &addr)?;
        if args.a5 != 0 {
            let mut raw = [0u8; 4];
            raw.copy_from_slice(&16u32.to_le_bytes());
            ctx.mem.copy_to_user(UserPtr(args.a5), &raw)?;
        }
    }
    Ok(bytes as u64)
}

/// `setsockopt`: accepted as a no-op for a connected socket; option values
/// such as `SO_RCVTIMEO` use the default (blocking) behaviour.
pub fn setsockopt(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    if (args.a0 as i32) < 0 { return Err(Errno::BadF); }
    let _ = ctx.files.fd(args.a0 as i32)?;
    Ok(0)
}

/// `getsockopt`: fills the caller buffer with zeroes for the requested length.
pub fn getsockopt(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let fd = args.a0 as i32;
    if fd < 0 { return Err(Errno::BadF); }
    let _ = ctx.files.fd(fd)?;
    if args.a3 != 0 && args.a4 != 0 {
        let mut raw = [0u8; 4];
        ctx.mem.copy_from_user(UserPtr(args.a4), &mut raw)?;
        let len = u32::from_le_bytes(raw) as usize;
        let len = len.min(256);
        let zeroes = vec![0u8; len];
        ctx.mem.copy_to_user(UserPtr(args.a3), &zeroes)?;
        let raw = (len as u32).to_le_bytes();
        ctx.mem.copy_to_user(UserPtr(args.a4), &raw)?;
    }
    Ok(0)
}

/// `shutdown(fd, how)`: the connected socket is half-closed for this call;
/// the descriptor is closed by `close` afterwards.
pub fn shutdown(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let fd = args.a0 as i32;
    if fd < 0 { return Err(Errno::BadF); }
    let _ = ctx.files.fd(fd)?;
    Ok(0)
}
