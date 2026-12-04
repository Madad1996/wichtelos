//! Time primitives for the rkos PAL (`std::time`).
//!
//! Both clocks come from `clock_gettime(2)`:
//!
//! * `CLOCK_MONOTONIC` (the kernel's CNTVCT-derived uptime) backs
//!   [`crate::time::Instant`]. The kernel currently reports milliseconds, so
//!   `Instant` resolution is 1 ms; the conversion keeps nanoseconds for the
//!   day the kernel exposes finer granularity.
//! * `CLOCK_REALTIME` (PL031 RTC, Unix epoch) backs [`SystemTime`]. QEMU's
//!   `virt` machine has a PL031, so the value is the host wall clock at boot.
//!
//! `SystemTime` is stored as a `Duration` since the Unix epoch, the same
//! representation as the `unsupported` fallback of upstream `std`. Times
//! before 1970 cannot be represented and saturate at the epoch; rkos has no
//! user-settable RTC, so this cannot happen in practice.
//!
//! The pure `(tv_sec, tv_nsec)` conversions live in [`conv`] so the host test
//! crate can include and test them without building `std`.

use core::num::niche_types::Nanoseconds;

use crate::io;
use crate::time::{Duration, Instant};
use rkos_sys::abi::{CLOCK_MONOTONIC, CLOCK_REALTIME};
use rkos_sys::time::{Timespec, clock_gettime};

mod conv;

/// The Unix epoch (`1970-01-01T00:00:00Z`).
pub const UNIX_EPOCH: SystemTime = SystemTime(Duration::ZERO);

/// A measurement of the system clock.
///
/// Distinct from [`Instant`]: the RTC can jump, so `sub_time` returns a
/// `Result` instead of a `Duration`.
#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Debug, Hash)]
pub struct SystemTime(Duration);

impl SystemTime {
    /// The latest representable time.
    pub const MAX: SystemTime = SystemTime(Duration::MAX);

    /// The earliest representable time (the Unix epoch).
    pub const MIN: SystemTime = SystemTime(Duration::ZERO);

    /// Build a time from a raw `(tv_sec, tv_nsec)` pair.
    ///
    /// Used by the file-system PAL for `st_atime`/`st_mtime`. Rejects a
    /// malformed `tv_nsec` and times before the Unix epoch (rkos cannot
    /// represent them), matching the Unix PAL's error contract.
    pub fn new(tv_sec: i64, tv_nsec: i64) -> io::Result<SystemTime> {
        match conv::duration_from_parts(tv_sec, tv_nsec) {
            Some(duration) => Ok(SystemTime(duration)),
            None => Err(io::const_error!(
                io::ErrorKind::InvalidData,
                "invalid timestamp"
            )),
        }
    }

    /// The current wall-clock time from `CLOCK_REALTIME`.
    ///
    /// Falls back to [`UNIX_EPOCH`] if the kernel rejects the clock; rkos
    /// always provides it (RTC if present, boot time otherwise).
    pub fn now() -> SystemTime {
        match clock_now(CLOCK_REALTIME) {
            Some(Timespec { tv_sec, tv_nsec }) => {
                match conv::duration_from_parts(tv_sec, tv_nsec) {
                    Some(duration) => SystemTime(duration),
                    None => UNIX_EPOCH,
                }
            }
            None => UNIX_EPOCH,
        }
    }

    /// `self - other`, or the absolute difference when `other` is later.
    pub fn sub_time(&self, other: &SystemTime) -> Result<Duration, Duration> {
        conv::sub_times(self.0, other.0)
    }

    /// Add a duration, or `None` on overflow.
    pub fn checked_add_duration(&self, other: &Duration) -> Option<SystemTime> {
        conv::add_duration(self.0, *other).map(SystemTime)
    }

    /// Subtract a duration, or `None` when the result would precede the epoch.
    pub fn checked_sub_duration(&self, other: &Duration) -> Option<SystemTime> {
        conv::sub_duration(self.0, *other).map(SystemTime)
    }
}

/// `Instant::now()`: the current monotonic time.
///
/// Returns a zero instant if the kernel rejects `CLOCK_MONOTONIC`; this keeps
/// the process alive instead of aborting in the clock path.
pub fn now() -> Instant {
    let Some(Timespec { tv_sec, tv_nsec }) = clock_now(CLOCK_MONOTONIC) else {
        return Instant { secs: 0, nanos: Nanoseconds::ZERO };
    };
    let (secs, nanos) = conv::monotonic_parts(tv_sec, tv_nsec);
    // SAFETY: `monotonic_parts` clamps `nanos` to `0..1_000_000_000`.
    let nanos = unsafe { Nanoseconds::new_unchecked(nanos) };
    Instant { secs, nanos }
}

/// Read one clock, treating a syscall error like "no clock".
fn clock_now(clock_id: u32) -> Option<Timespec> {
    let mut ts = Timespec::ZERO;
    match clock_gettime(clock_id, &mut ts) {
        Ok(()) => Some(ts),
        Err(_) => None,
    }
}
