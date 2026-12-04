//! File descriptor syscalls (`openat`, `read`, `write`, `close`, ...).
//!
//! Paths are passed as NUL-terminated C strings ([`core::ffi::CStr`]), exactly
//! like the Linux ABI. The wrappers never allocate.

use core::ffi::CStr;

use crate::abi::AT_FDCWD;
use crate::errno::Result;
use crate::nr;
use crate::syscall;

/// A raw file descriptor (non-negative on success).
pub type RawFd = i32;

#[inline]
fn fd_arg(fd: RawFd) -> usize {
    fd as i64 as usize
}

/// `read(2)`: fill `buf`, returning the number of bytes read.
pub fn read(fd: RawFd, buf: &mut [u8]) -> Result<usize> {
    // SAFETY: `buf` is a valid, writable slice for the duration of the call.
    let ret = unsafe { syscall::syscall3(nr::READ, fd_arg(fd), buf.as_mut_ptr() as usize, buf.len()) };
    syscall::cvt(ret)
}

/// `write(2)`: write `buf`, returning the number of bytes written.
pub fn write(fd: RawFd, buf: &[u8]) -> Result<usize> {
    // SAFETY: `buf` is a valid, readable slice for the duration of the call.
    let ret = unsafe { syscall::syscall3(nr::WRITE, fd_arg(fd), buf.as_ptr() as usize, buf.len()) };
    syscall::cvt(ret)
}

/// `openat(2)`. `mode` is only used with `O_CREAT`.
pub fn openat(dirfd: RawFd, path: &CStr, flags: u32, mode: u32) -> Result<RawFd> {
    // SAFETY: `path` is NUL-terminated and stays alive during the call.
    let ret = unsafe {
        syscall::syscall4(
            nr::OPENAT,
            dirfd as i64 as usize,
            path.as_ptr() as usize,
            flags as usize,
            mode as usize,
        )
    };
    syscall::cvt(ret).map(|fd| fd as RawFd)
}

/// `openat(AT_FDCWD, ...)`.
pub fn open(path: &CStr, flags: u32, mode: u32) -> Result<RawFd> {
    openat(AT_FDCWD, path, flags, mode)
}

/// `close(2)`.
pub fn close(fd: RawFd) -> Result<()> {
    // SAFETY: plain fd argument.
    let ret = unsafe { syscall::syscall1(nr::CLOSE, fd_arg(fd)) };
    syscall::cvt_unit(ret)
}

/// `lseek(2)`.
pub fn lseek(fd: RawFd, offset: i64, whence: u32) -> Result<i64> {
    // SAFETY: plain fd/offset arguments.
    let ret = unsafe {
        syscall::syscall3(nr::LSEEK, fd_arg(fd), offset as usize, whence as usize)
    };
    syscall::cvt_i64(ret)
}

/// `fsync(2)`.
pub fn fsync(fd: RawFd) -> Result<()> {
    // SAFETY: plain fd argument.
    let ret = unsafe { syscall::syscall1(nr::FSYNC, fd_arg(fd)) };
    syscall::cvt_unit(ret)
}

/// `fdatasync(2)`.
pub fn fdatasync(fd: RawFd) -> Result<()> {
    // SAFETY: plain fd argument.
    let ret = unsafe { syscall::syscall1(nr::FDATASYNC, fd_arg(fd)) };
    syscall::cvt_unit(ret)
}

/// `ftruncate(2)`.
pub fn ftruncate(fd: RawFd, len: u64) -> Result<()> {
    // SAFETY: plain fd/len arguments.
    let ret = unsafe { syscall::syscall2(nr::FTRUNCATE, fd_arg(fd), len as usize) };
    syscall::cvt_unit(ret)
}

/// `newfstatat(2)`. `stat` must point to a caller-owned buffer large enough
/// for the AArch64 `struct stat` (256 bytes in rkos's ABI).
pub fn newfstatat(dirfd: RawFd, path: &CStr, stat: *mut u8, flags: u32) -> Result<()> {
    // SAFETY: `path` is NUL-terminated; `stat` points to caller-owned storage.
    let ret = unsafe {
        syscall::syscall4(
            nr::NEWFSTATAT,
            dirfd as i64 as usize,
            path.as_ptr() as usize,
            stat as usize,
            flags as usize,
        )
    };
    syscall::cvt_unit(ret)
}

/// `fstat(2)`. `stat` must point to a caller-owned 256-byte buffer.
pub fn fstat(fd: RawFd, stat: *mut u8) -> Result<()> {
    // SAFETY: `stat` points to caller-owned storage.
    let ret = unsafe { syscall::syscall2(nr::FSTAT, fd_arg(fd), stat as usize) };
    syscall::cvt_unit(ret)
}

/// `getdents64(2)`: read directory entries into `buf`.
pub fn getdents64(fd: RawFd, buf: &mut [u8]) -> Result<usize> {
    // SAFETY: `buf` is valid writable memory during the call.
    let ret = unsafe {
        syscall::syscall3(nr::GETDENTS64, fd_arg(fd), buf.as_mut_ptr() as usize, buf.len())
    };
    syscall::cvt(ret)
}

/// `mkdirat(2)`.
pub fn mkdirat(dirfd: RawFd, path: &CStr, mode: u32) -> Result<()> {
    // SAFETY: `path` is NUL-terminated.
    let ret = unsafe {
        syscall::syscall3(
            nr::MKDIRAT,
            dirfd as i64 as usize,
            path.as_ptr() as usize,
            mode as usize,
        )
    };
    syscall::cvt_unit(ret)
}

/// `unlinkat(2)`.
pub fn unlinkat(dirfd: RawFd, path: &CStr, flags: u32) -> Result<()> {
    // SAFETY: `path` is NUL-terminated.
    let ret = unsafe {
        syscall::syscall3(
            nr::UNLINKAT,
            dirfd as i64 as usize,
            path.as_ptr() as usize,
            flags as usize,
        )
    };
    syscall::cvt_unit(ret)
}

/// `renameat(2)`.
pub fn renameat(old_dirfd: RawFd, old: &CStr, new_dirfd: RawFd, new: &CStr) -> Result<()> {
    // SAFETY: both paths are NUL-terminated.
    let ret = unsafe {
        syscall::syscall4(
            nr::RENAMEAT,
            old_dirfd as i64 as usize,
            old.as_ptr() as usize,
            new_dirfd as i64 as usize,
            new.as_ptr() as usize,
        )
    };
    syscall::cvt_unit(ret)
}

/// `readlinkat(2)`: returns the number of bytes written into `buf`.
pub fn readlinkat(dirfd: RawFd, path: &CStr, buf: &mut [u8]) -> Result<usize> {
    // SAFETY: `path` is NUL-terminated; `buf` is writable.
    let ret = unsafe {
        syscall::syscall4(
            nr::READLINKAT,
            dirfd as i64 as usize,
            path.as_ptr() as usize,
            buf.as_mut_ptr() as usize,
            buf.len(),
        )
    };
    syscall::cvt(ret)
}

/// `chdir(2)`.
pub fn chdir(path: &CStr) -> Result<()> {
    // SAFETY: `path` is NUL-terminated.
    let ret = unsafe { syscall::syscall1(nr::CHDIR, path.as_ptr() as usize) };
    syscall::cvt_unit(ret)
}

/// `getcwd(2)`: writes the NUL-terminated cwd into `buf`, returning the
/// length including the terminator (like the kernel syscall).
pub fn getcwd(buf: &mut [u8]) -> Result<usize> {
    // SAFETY: `buf` is writable.
    let ret = unsafe { syscall::syscall2(nr::GETCWD, buf.as_mut_ptr() as usize, buf.len()) };
    syscall::cvt(ret)
}

/// `ioctl(2)`. `arg` is a raw pointer-sized value (int or pointer).
pub fn ioctl(fd: RawFd, request: u32, arg: usize) -> Result<usize> {
    // SAFETY: the caller guarantees `arg` is valid for `request`.
    let ret = unsafe {
        syscall::syscall3(nr::IOCTL, fd_arg(fd), request as usize, arg)
    };
    syscall::cvt(ret)
}

/// `fcntl(2)`.
pub fn fcntl(fd: RawFd, cmd: u32, arg: usize) -> Result<usize> {
    // SAFETY: plain arguments.
    let ret = unsafe { syscall::syscall3(nr::FCNTL, fd_arg(fd), cmd as usize, arg) };
    syscall::cvt(ret)
}

/// `dup(2)`.
pub fn dup(fd: RawFd) -> Result<RawFd> {
    // SAFETY: plain fd argument.
    let ret = unsafe { syscall::syscall1(nr::DUP, fd_arg(fd)) };
    syscall::cvt(ret).map(|fd| fd as RawFd)
}

/// `dup3(2)`.
pub fn dup3(oldfd: RawFd, newfd: RawFd, flags: u32) -> Result<RawFd> {
    // SAFETY: plain arguments.
    let ret = unsafe {
        syscall::syscall3(nr::DUP3, fd_arg(oldfd), fd_arg(newfd), flags as usize)
    };
    syscall::cvt(ret).map(|fd| fd as RawFd)
}

/// `pipe2(2)`.
pub fn pipe2(fds: &mut [RawFd; 2], flags: u32) -> Result<()> {
    // SAFETY: `fds` is a valid two-element array.
    let ret = unsafe { syscall::syscall2(nr::PIPE2, fds.as_mut_ptr() as usize, flags as usize) };
    syscall::cvt_unit(ret)
}

/// `chmod`/`fchmodat` convenience (rkos ABI: `fchmodat`).
pub fn fchmodat(dirfd: RawFd, path: &CStr, mode: u32, flags: u32) -> Result<()> {
    // SAFETY: `path` is NUL-terminated.
    let ret = unsafe {
        syscall::syscall4(
            nr::FCHMODAT,
            dirfd as i64 as usize,
            path.as_ptr() as usize,
            mode as usize,
            flags as usize,
        )
    };
    syscall::cvt_unit(ret)
}

/// `fchmod(2)`.
pub fn fchmod(fd: RawFd, mode: u32) -> Result<()> {
    // SAFETY: plain arguments.
    let ret = unsafe { syscall::syscall2(nr::FCHMOD, fd_arg(fd), mode as usize) };
    syscall::cvt_unit(ret)
}

/// `fchownat(2)`.
pub fn fchownat(dirfd: RawFd, path: &CStr, uid: u32, gid: u32, flags: u32) -> Result<()> {
    // SAFETY: `path` is NUL-terminated.
    let ret = unsafe {
        syscall::syscall5(
            nr::FCHOWNAT,
            dirfd as i64 as usize,
            path.as_ptr() as usize,
            uid as usize,
            gid as usize,
            flags as usize,
        )
    };
    syscall::cvt_unit(ret)
}

/// `fchown(2)`.
pub fn fchown(fd: RawFd, uid: u32, gid: u32) -> Result<()> {
    // SAFETY: plain arguments.
    let ret = unsafe { syscall::syscall3(nr::FCHOWN, fd_arg(fd), uid as usize, gid as usize) };
    syscall::cvt_unit(ret)
}

/// `linkat(2)`.
pub fn linkat(old_dirfd: RawFd, old: &CStr, new_dirfd: RawFd, new: &CStr, flags: u32) -> Result<()> {
    // SAFETY: both paths are NUL-terminated.
    let ret = unsafe {
        syscall::syscall5(
            nr::LINKAT,
            old_dirfd as i64 as usize,
            old.as_ptr() as usize,
            new_dirfd as i64 as usize,
            new.as_ptr() as usize,
            flags as usize,
        )
    };
    syscall::cvt_unit(ret)
}

/// `symlinkat(2)`.
pub fn symlinkat(target: &CStr, new_dirfd: RawFd, new: &CStr) -> Result<()> {
    // SAFETY: both paths are NUL-terminated.
    let ret = unsafe {
        syscall::syscall3(
            nr::SYMLINKAT,
            target.as_ptr() as usize,
            new_dirfd as i64 as usize,
            new.as_ptr() as usize,
        )
    };
    syscall::cvt_unit(ret)
}

/// `utimensat(2)` with `times = null` (set both timestamps to now).
pub fn utimensat_now(dirfd: RawFd, path: &CStr, flags: u32) -> Result<()> {
    // SAFETY: `path` is NUL-terminated; null times is allowed.
    let ret = unsafe {
        syscall::syscall4(
            nr::UTIMENSAT,
            dirfd as i64 as usize,
            path.as_ptr() as usize,
            0,
            flags as usize,
        )
    };
    syscall::cvt_unit(ret)
}

/// `faccessat(2)`.
pub fn faccessat(dirfd: RawFd, path: &CStr, mode: i32, flags: u32) -> Result<()> {
    // SAFETY: `path` is NUL-terminated.
    let ret = unsafe {
        syscall::syscall4(
            nr::FACCESSAT,
            dirfd as i64 as usize,
            path.as_ptr() as usize,
            mode as usize,
            flags as usize,
        )
    };
    syscall::cvt_unit(ret)
}
