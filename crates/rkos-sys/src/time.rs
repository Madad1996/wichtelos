//! Clocks and sleeping (`clock_gettime`, `clock_nanosleep`, `nanosleep`).

use crate::errno::Result;
use crate::nr;
use crate::syscall;

/// AArch64 Linux `struct timespec` (two 64-bit fields).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Timespec {
    /// Whole seconds.
    pub tv_sec: i64,
    /// Nanoseconds (`0..1_000_000_000`).
    pub tv_nsec: i64,
}

impl Timespec {
    /// Zero time.
    pub const ZERO: Self = Self { tv_sec: 0, tv_nsec: 0 };

    /// Build from seconds and nanoseconds (no range check).
    pub const fn new(tv_sec: i64, tv_nsec: i64) -> Self {
        Self { tv_sec, tv_nsec }
    }

    /// Total nanoseconds, saturating on overflow.
    pub fn as_nanos(&self) -> i64 {
        self.tv_sec
            .saturating_mul(1_000_000_000)
            .saturating_add(self.tv_nsec)
    }
}

/// `clock_gettime(2)`.
pub fn clock_gettime(clock_id: u32, tp: &mut Timespec) -> Result<()> {
    // SAFETY: `tp` is a valid, writable Timespec.
    let ret = unsafe { syscall::syscall2(nr::CLOCK_GETTIME, clock_id as usize, tp as *mut _ as usize) };
    syscall::cvt_unit(ret)
}

/// `clock_getres(2)`.
pub fn clock_getres(clock_id: u32, tp: &mut Timespec) -> Result<()> {
    // SAFETY: `tp` is a valid, writable Timespec.
    let ret = unsafe { syscall::syscall2(nr::CLOCK_GETRES, clock_id as usize, tp as *mut _ as usize) };
    syscall::cvt_unit(ret)
}

/// `nanosleep(2)`: sleep for `req`; on `EINTR` the remainder is written to
/// `rem` when provided.
pub fn nanosleep(req: &Timespec, rem: Option<&mut Timespec>) -> Result<()> {
    let rem = match rem {
        Some(rem) => rem as *mut Timespec as usize,
        None => 0,
    };
    // SAFETY: `req` is readable; `rem` is either null or valid writable memory.
    let ret = unsafe { syscall::syscall2(nr::NANOSLEEP, req as *const _ as usize, rem) };
    syscall::cvt_unit(ret)
}

/// `clock_nanosleep(2)`.
pub fn clock_nanosleep(clock_id: u32, flags: u32, req: &Timespec, rem: Option<&mut Timespec>) -> Result<()> {
    let rem = match rem {
        Some(rem) => rem as *mut Timespec as usize,
        None => 0,
    };
    // SAFETY: `req` is readable; `rem` is either null or valid writable memory.
    let ret = unsafe {
        syscall::syscall4(
            nr::CLOCK_NANOSLEEP,
            clock_id as usize,
            flags as usize,
            req as *const _ as usize,
            rem,
        )
    };
    syscall::cvt_unit(ret)
}
