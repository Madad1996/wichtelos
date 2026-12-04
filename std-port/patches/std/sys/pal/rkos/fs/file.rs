//! `File`: an open file description backed by `rkos_sys::fs`.
//!
//! The rkos target has no `std::os::fd` (that subsystem is Unix-only in
//! libstd), so the PAL owns a raw `i32` descriptor and closes it in `Drop`.
//! When libstd later grows an `os::fd` backend for rkos, the `AsFd`/
//! `FromRawFd` impls below can be enabled by making the target
//! `target_family = "unix"`.

use crate::ffi::CStr;
use crate::fmt;
use crate::io::{self, BorrowedCursor, IoSlice, IoSliceMut, SeekFrom};
use crate::path::Path;
use crate::sys::helpers::run_path_with_cstr;

#[cfg(any(unix, target_os = "wasi"))]
use crate::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, IntoRawFd};
#[cfg(any(unix, target_os = "wasi"))]
use crate::sys::fd::FileDesc;
#[cfg(any(unix, target_os = "wasi"))]
use crate::sys::IntoInner;

use rkos_sys::fs as sysfs;

use super::attr::{FileAttr, FilePermissions, FileTimes};
use super::consts::*;
use super::errno::{cvt, enosys};
use super::open_options::OpenOptions;
use super::stat;

pub(super) type RawFd = i32;

pub struct File(pub(super) RawFd);

impl File {
    pub fn open(path: &Path, opts: &OpenOptions) -> io::Result<File> {
        run_path_with_cstr(path, &|path| File::open_c(path, opts))
    }

    pub fn open_c(path: &CStr, opts: &OpenOptions) -> io::Result<File> {
        let flags = opts.open_flags()?;
        let fd = cvt(sysfs::openat(AT_FDCWD, path, flags, opts.mode))?;
        Ok(File(fd))
    }

    pub(super) fn from_raw(fd: RawFd) -> File {
        File(fd)
    }

    pub(crate) fn fd(&self) -> RawFd {
        self.0
    }

    pub fn file_attr(&self) -> io::Result<FileAttr> {
        let mut buf = [0u8; 256];
        cvt(sysfs::fstat(self.fd(), buf.as_mut_ptr()))?;
        stat::decode(&buf)
            .map(|stat| FileAttr { stat })
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "short stat buffer"))
    }

    pub fn metadata(&self) -> io::Result<FileAttr> {
        self.file_attr()
    }

    pub fn fsync(&self) -> io::Result<()> {
        cvt(sysfs::fsync(self.fd()))
    }

    pub fn datasync(&self) -> io::Result<()> {
        cvt(sysfs::fdatasync(self.fd()))
    }

    pub fn lock(&self) -> io::Result<()> {
        // No `flock`/`fcntl` lock support in the rkos kernel yet.
        Err(enosys())
    }

    pub fn lock_shared(&self) -> io::Result<()> {
        Err(enosys())
    }

    pub fn try_lock(&self) -> Result<(), crate::fs::TryLockError> {
        Err(crate::fs::TryLockError::Error(enosys()))
    }

    pub fn try_lock_shared(&self) -> Result<(), crate::fs::TryLockError> {
        Err(crate::fs::TryLockError::Error(enosys()))
    }

    pub fn unlock(&self) -> io::Result<()> {
        Err(enosys())
    }

    pub fn truncate(&self, size: u64) -> io::Result<()> {
        cvt(sysfs::ftruncate(self.fd(), size))
    }

    pub fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        cvt(sysfs::read(self.fd(), buf))
    }

    pub fn read_vectored(&self, bufs: &mut [IoSliceMut<'_>]) -> io::Result<usize> {
        match bufs.iter_mut().find(|buf| !buf.is_empty()) {
            Some(buf) => self.read(buf),
            None => Ok(0),
        }
    }

    pub fn is_read_vectored(&self) -> bool {
        false
    }

    pub fn read_buf(&self, mut cursor: BorrowedCursor<'_, u8>) -> io::Result<()> {
        let capacity = cursor.capacity();
        let n = {
            let buf = cursor.ensure_init();
            self.read(&mut buf[..capacity])?
        };
        // SAFETY: `read` initialized exactly `n` bytes at the start.
        unsafe {
            cursor.advance(n);
        }
        Ok(())
    }

    pub fn write(&self, buf: &[u8]) -> io::Result<usize> {
        cvt(sysfs::write(self.fd(), buf))
    }

    pub fn write_vectored(&self, bufs: &[IoSlice<'_>]) -> io::Result<usize> {
        match bufs.iter().find(|buf| !buf.is_empty()) {
            Some(buf) => self.write(buf),
            None => Ok(0),
        }
    }

    pub fn is_write_vectored(&self) -> bool {
        false
    }

    pub fn flush(&self) -> io::Result<()> {
        Ok(())
    }

    pub fn seek(&self, pos: SeekFrom) -> io::Result<u64> {
        let (whence, offset) = match pos {
            SeekFrom::Start(off) => (SEEK_SET, off as i64),
            SeekFrom::End(off) => (SEEK_END, off),
            SeekFrom::Current(off) => (SEEK_CUR, off),
        };
        cvt(sysfs::lseek(self.fd(), offset, whence)).map(|off| off as u64)
    }

    pub fn size(&self) -> Option<io::Result<u64>> {
        match self.file_attr().map(|attr| attr.size()) {
            Ok(0) => None,
            result => Some(result),
        }
    }

    pub fn tell(&self) -> io::Result<u64> {
        self.seek(SeekFrom::Current(0))
    }

    pub fn duplicate(&self) -> io::Result<File> {
        cvt(sysfs::dup(self.fd())).map(File)
    }

    pub fn set_permissions(&self, perm: FilePermissions) -> io::Result<()> {
        cvt(sysfs::fchmod(self.fd(), perm.mode()))
    }

    pub fn set_times(&self, _times: FileTimes) -> io::Result<()> {
        // The kernel has no `utimensat`/`futimens` syscall yet.
        Err(enosys())
    }
}

impl Drop for File {
    fn drop(&mut self) {
        let _ = sysfs::close(self.0);
    }
}

impl fmt::Debug for File {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("File").field("fd", &self.0).finish()
    }
}

// --- libstd `os::fd` integration (only on targets that have it) ------------

#[cfg(any(unix, target_os = "wasi"))]
impl AsFd for File {
    fn as_fd(&self) -> BorrowedFd<'_> {
        // SAFETY: the descriptor is open for the lifetime of `self`.
        unsafe { BorrowedFd::borrow_raw(self.0) }
    }
}

#[cfg(any(unix, target_os = "wasi"))]
impl AsRawFd for File {
    fn as_raw_fd(&self) -> i32 {
        self.0
    }
}

#[cfg(any(unix, target_os = "wasi"))]
impl IntoRawFd for File {
    fn into_raw_fd(self) -> i32 {
        let fd = self.0;
        core::mem::forget(self);
        fd
    }
}

#[cfg(any(unix, target_os = "wasi"))]
impl FromRawFd for File {
    unsafe fn from_raw_fd(fd: i32) -> Self {
        File(fd)
    }
}

#[cfg(any(unix, target_os = "wasi"))]
impl IntoInner<FileDesc> for File {
    fn into_inner(self) -> FileDesc {
        let fd = self.0;
        core::mem::forget(self);
        // SAFETY: the descriptor was owned by `self` and is now owned by the
        // returned `FileDesc`.
        unsafe { FileDesc::from_raw_fd(fd) }
    }
}
