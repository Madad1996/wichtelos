//! Virtual `OwnedFd` for the host PAL tests.
//!
//! The `rkos-sys` mock hands out its own descriptor numbers, which are not
//! host descriptors. Wrapping those numbers in `std::os::fd::OwnedFd` would
//! close an unrelated host fd, so the shim owns them and closes them through
//! `rkos_sys::fs::close` instead.

use crate::io;
use rkos_sys::fs as sysfs;

pub use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, IntoRawFd, RawFd};

pub struct OwnedFd(RawFd);

impl OwnedFd {
    pub fn try_clone(&self) -> io::Result<Self> {
        sysfs::dup(self.0).map(Self).map_err(|e| io::Error::from_raw_os_error(e.raw()))
    }
}

impl AsRawFd for OwnedFd {
    fn as_raw_fd(&self) -> RawFd {
        self.0
    }
}

impl AsFd for OwnedFd {
    fn as_fd(&self) -> BorrowedFd<'_> {
        // SAFETY: the mock descriptor is never used as a host fd; the borrow
        // is only handed to code that asks for it and is not exercised here.
        unsafe { BorrowedFd::borrow_raw(self.0) }
    }
}

impl IntoRawFd for OwnedFd {
    fn into_raw_fd(self) -> RawFd {
        let fd = self.0;
        core::mem::forget(self);
        fd
    }
}

impl FromRawFd for OwnedFd {
    unsafe fn from_raw_fd(fd: RawFd) -> Self {
        Self(fd)
    }
}

impl Drop for OwnedFd {
    fn drop(&mut self) {
        let _ = sysfs::close(self.0);
    }
}
