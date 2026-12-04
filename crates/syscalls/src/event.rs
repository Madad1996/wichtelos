//! `poll`/`select` syscalls (`ppoll`, `pselect6`).
//!
//! The event loop of the desktop and of every app is a `poll()` on a handful
//! of fds. This module only marshals the user structures and asks the VFS for
//! readiness ([`rkos_linux_abi::traits::File::poll`]); it has no notion of
//! windows, surfaces or input semantics.
//!
//! There is no scheduler in this layer: a blocking wait sleeps via
//! [`rkos_linux_abi::ProcessApi::sleep_ms`] and re-checks **once**. An
//! infinite timeout is therefore rounded to a 1 ms wait so the caller stays in
//! control instead of spinning forever in EL1.

use rkos_linux_abi::poll::{
    PollFd, POLLERR, POLLFD_SIZE, POLLHUP, POLLIN, POLLNVAL, POLLOUT, POLLPRI,
};
use rkos_linux_abi::{Errno, SyscallArgs, SyscallResult, UserPtr};

use crate::dispatch::SyscallCtx;
use crate::misc::{read_timespec, timespec_to_ms};

/// Maximum number of file descriptors in one `ppoll` call.
pub const MAX_POLL_FDS: usize = 64;
/// Maximum `nfds` of `pselect6` (the fd_set is 128 bytes then).
pub const MAX_SELECT_FDS: u64 = 1024;
/// Bytes in a 1024-bit `fd_set`.
const FDSET_BYTES: usize = 128;
/// Upper bound for a single blocking wait (keeps an infinite timeout alive).
const MAX_BLOCK_MS: u64 = 1000;

fn decode_pollfd(bytes: &[u8]) -> PollFd {
    let fd = i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    let events = i16::from_le_bytes([bytes[4], bytes[5]]);
    PollFd {
        fd,
        events,
        revents: 0,
    }
}

fn encode_pollfd(pollfd: &PollFd, out: &mut [u8]) {
    out[..4].copy_from_slice(&pollfd.fd.to_le_bytes());
    out[4..6].copy_from_slice(&pollfd.events.to_le_bytes());
    out[6..8].copy_from_slice(&pollfd.revents.to_le_bytes());
}

/// Current readiness of `fd` for `events`.
fn readiness(ctx: &mut SyscallCtx<'_>, fd: i32, events: u16) -> u16 {
    if fd < 0 {
        return 0;
    }
    if fd <= 2 {
        // Console: writable, readable (an empty read returns EAGAIN).
        return events & (POLLIN | POLLOUT);
    }
    match ctx.files.fd(fd) {
        Ok(file) => match file.poll(events) {
            Ok(revents) => revents & (events | POLLERR | POLLHUP | POLLNVAL),
            Err(_) => POLLERR,
        },
        Err(_) => POLLNVAL,
    }
}

fn poll_pass(ctx: &mut SyscallCtx<'_>, fds: &mut [PollFd]) -> u64 {
    let mut ready = 0u64;
    for pollfd in fds.iter_mut() {
        pollfd.revents = readiness(ctx, pollfd.fd, pollfd.events as u16) as i16;
        if pollfd.revents != 0 {
            ready += 1;
        }
    }
    ready
}

/// Read the timeout: `None` = infinite, `Some(ms)` otherwise.
fn timeout_ms(ctx: &mut SyscallCtx<'_>, ptr: UserPtr) -> Result<Option<u64>, Errno> {
    if ptr.is_null() {
        return Ok(None);
    }
    let (sec, nsec) = read_timespec(&*ctx.mem, ptr)?;
    Ok(Some(timespec_to_ms(sec, nsec)?))
}

fn wait_again(ctx: &mut SyscallCtx<'_>, timeout: Option<u64>) -> bool {
    match timeout {
        Some(0) => false,
        Some(ms) => {
            ctx.proc.sleep_ms(ms.min(MAX_BLOCK_MS));
            true
        }
        None => {
            ctx.proc.sleep_ms(1);
            true
        }
    }
}

/// `ppoll(fds, nfds, timeout, sigmask, sigsetsize)`.
///
/// `sigmask`/`sigsetsize` are accepted and ignored (no signal delivery in this
/// layer). Negative fds are ignored like in Linux; an invalid fd yields
/// `POLLNVAL` instead of an error.
pub fn ppoll(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let fds_ptr = UserPtr(args.a0);
    let nfds = args.a1;
    let timeout_ptr = UserPtr(args.a2);
    if nfds > MAX_POLL_FDS as u64 {
        return Err(Errno::Inval);
    }
    let count = nfds as usize;
    let mut fds = [PollFd::default(); MAX_POLL_FDS];
    if count > 0 {
        if fds_ptr.is_null() {
            return Err(Errno::Fault);
        }
        let mut raw = [0u8; MAX_POLL_FDS * POLLFD_SIZE];
        let bytes = count * POLLFD_SIZE;
        ctx.mem.copy_from_user(fds_ptr, &mut raw[..bytes])?;
        for index in 0..count {
            fds[index] = decode_pollfd(&raw[index * POLLFD_SIZE..(index + 1) * POLLFD_SIZE]);
        }
    }

    let mut ready = poll_pass(ctx, &mut fds[..count]);
    if ready == 0 {
        let timeout = timeout_ms(ctx, timeout_ptr)?;
        if wait_again(ctx, timeout) {
            ready = poll_pass(ctx, &mut fds[..count]);
        }
    }

    if count > 0 {
        let mut raw = [0u8; MAX_POLL_FDS * POLLFD_SIZE];
        for index in 0..count {
            encode_pollfd(
                &fds[index],
                &mut raw[index * POLLFD_SIZE..(index + 1) * POLLFD_SIZE],
            );
        }
        ctx.mem.copy_to_user(fds_ptr, &raw[..count * POLLFD_SIZE])?;
    }
    Ok(ready)
}

fn fdset_bit(set: &[u8], fd: u64) -> bool {
    let word = (fd / 64) as usize;
    let bit = fd % 64;
    let base = word * 8;
    u64::from_le_bytes([
        set[base],
        set[base + 1],
        set[base + 2],
        set[base + 3],
        set[base + 4],
        set[base + 5],
        set[base + 6],
        set[base + 7],
    ]) & (1u64 << bit)
        != 0
}

fn fdset_set(set: &mut [u8], fd: u64) {
    let word = (fd / 64) as usize;
    let bit = fd % 64;
    let base = word * 8;
    let mut value = u64::from_le_bytes([
        set[base],
        set[base + 1],
        set[base + 2],
        set[base + 3],
        set[base + 4],
        set[base + 5],
        set[base + 6],
        set[base + 7],
    ]);
    value |= 1u64 << bit;
    set[base..base + 8].copy_from_slice(&value.to_le_bytes());
}

#[allow(clippy::too_many_arguments)]
fn select_pass(
    ctx: &mut SyscallCtx<'_>,
    nfds: u64,
    read_in: &[u8],
    write_in: &[u8],
    except_in: &[u8],
    read_out: &mut [u8],
    write_out: &mut [u8],
    except_out: &mut [u8],
) -> u64 {
    let mut ready = 0u64;
    for fd in 0..nfds {
        let mut any = false;
        if fdset_bit(read_in, fd) && readiness(ctx, fd as i32, POLLIN) & POLLIN != 0 {
            fdset_set(read_out, fd);
            any = true;
        }
        if fdset_bit(write_in, fd) && readiness(ctx, fd as i32, POLLOUT) & POLLOUT != 0 {
            fdset_set(write_out, fd);
            any = true;
        }
        if fdset_bit(except_in, fd) && readiness(ctx, fd as i32, POLLPRI) & POLLPRI != 0 {
            fdset_set(except_out, fd);
            any = true;
        }
        if any {
            ready += 1;
        }
    }
    ready
}

/// `pselect6(nfds, readfds, writefds, exceptfds, timeout, sigmask)`.
///
/// `sigmask` is a pointer to `{sigset, sigsetsize}` and is ignored. Returns the
/// number of ready descriptors with the ready bits set in the returned sets.
pub fn pselect6(ctx: &mut SyscallCtx<'_>, args: &SyscallArgs) -> SyscallResult {
    let nfds = args.a0;
    let read_ptr = UserPtr(args.a1);
    let write_ptr = UserPtr(args.a2);
    let except_ptr = UserPtr(args.a3);
    let timeout_ptr = UserPtr(args.a4);
    if nfds > MAX_SELECT_FDS {
        return Err(Errno::Inval);
    }
    let bytes = (nfds.div_ceil(64) as usize).saturating_mul(8);
    let mut read_in = [0u8; FDSET_BYTES];
    let mut write_in = [0u8; FDSET_BYTES];
    let mut except_in = [0u8; FDSET_BYTES];
    if !read_ptr.is_null() {
        ctx.mem.copy_from_user(read_ptr, &mut read_in[..bytes])?;
    }
    if !write_ptr.is_null() {
        ctx.mem.copy_from_user(write_ptr, &mut write_in[..bytes])?;
    }
    if !except_ptr.is_null() {
        ctx.mem
            .copy_from_user(except_ptr, &mut except_in[..bytes])?;
    }

    let mut read_out = [0u8; FDSET_BYTES];
    let mut write_out = [0u8; FDSET_BYTES];
    let mut except_out = [0u8; FDSET_BYTES];
    let mut ready = select_pass(
        ctx,
        nfds,
        &read_in[..bytes],
        &write_in[..bytes],
        &except_in[..bytes],
        &mut read_out[..bytes],
        &mut write_out[..bytes],
        &mut except_out[..bytes],
    );
    if ready == 0 {
        let timeout = timeout_ms(ctx, timeout_ptr)?;
        if wait_again(ctx, timeout) {
            ready = select_pass(
                ctx,
                nfds,
                &read_in[..bytes],
                &write_in[..bytes],
                &except_in[..bytes],
                &mut read_out[..bytes],
                &mut write_out[..bytes],
                &mut except_out[..bytes],
            );
        }
    }

    if !read_ptr.is_null() {
        ctx.mem.copy_to_user(read_ptr, &read_out[..bytes])?;
    }
    if !write_ptr.is_null() {
        ctx.mem.copy_to_user(write_ptr, &write_out[..bytes])?;
    }
    if !except_ptr.is_null() {
        ctx.mem.copy_to_user(except_ptr, &except_out[..bytes])?;
    }
    Ok(ready)
}
