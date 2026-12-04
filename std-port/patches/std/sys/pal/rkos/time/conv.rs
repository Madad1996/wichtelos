//! Pure time conversions shared by the rkos PAL and the host tests.
//!
//! This module deliberately depends only on `core::time::Duration` so the
//! host test crate (`std-port/host-tests`) can include the file verbatim and
//! exercise the same code that is compiled into `std`.
//!
//! rkos reports all clocks as `(tv_sec, tv_nsec)` from `clock_gettime(2)`.
//! The kernel currently derives them from milliseconds, so `tv_nsec` is
//! always a multiple of 1_000_000; the conversion does not assume that.

use core::time::Duration;

/// Nanoseconds per second (same value as `std::time`).
pub const NANOS_PER_SEC: i64 = 1_000_000_000;

/// Convert a `(seconds, nanoseconds)` pair to a `Duration`.
///
/// Returns `None` for a malformed timespec (`tv_nsec` outside
/// `0..1_000_000_000`) and for a time before the Unix epoch (`tv_sec < 0`),
/// which `std::time::SystemTime` cannot represent on rkos.
pub fn duration_from_parts(secs: i64, nanos: i64) -> Option<Duration> {
    if !(0..NANOS_PER_SEC).contains(&nanos) || secs < 0 {
        return None;
    }
    Some(Duration::new(secs as u64, nanos as u32))
}

/// Convert a `Duration` back to `(seconds, nanoseconds)`.
///
/// `tv_sec` saturates at `i64::MAX` (a `Duration` may hold up to `u64::MAX`
/// seconds). rkos clocks never reach that range, but a saturating conversion
/// keeps `SystemTime::MAX` usable.
pub fn parts_from_duration(duration: Duration) -> (i64, i64) {
    let secs = i64::try_from(duration.as_secs()).unwrap_or(i64::MAX);
    (secs, i64::from(duration.subsec_nanos()))
}

/// `self - other` for two time points.
///
/// Returns the (non-negative) difference on success and the absolute
/// difference on failure, matching `std::time::SystemTime::sub_time`.
pub fn sub_times(a: Duration, b: Duration) -> Result<Duration, Duration> {
    match a.checked_sub(b) {
        Some(difference) => Ok(difference),
        None => Err(b - a),
    }
}

/// Add a duration to a time point, saturating at `Duration::MAX`.
pub fn add_duration(time: Duration, delta: Duration) -> Option<Duration> {
    time.checked_add(delta)
}

/// Subtract a duration from a time point, saturating at the epoch.
pub fn sub_duration(time: Duration, delta: Duration) -> Option<Duration> {
    time.checked_sub(delta)
}

/// A monotonic `(seconds, nanoseconds)` value from a raw timespec.
///
/// Used for `Instant`: slightly out-of-range nanoseconds are clamped instead
/// of panicking, so a broken kernel clock cannot abort a process.
pub fn monotonic_parts(secs: i64, nanos: i64) -> (i64, u32) {
    let nanos = if nanos < 0 {
        0
    } else if nanos >= NANOS_PER_SEC {
        (NANOS_PER_SEC - 1) as u32
    } else {
        nanos as u32
    };
    (secs, nanos)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timespec_round_trip() {
        let duration = duration_from_parts(1_700_000_000, 123_456_789).unwrap();
        assert_eq!(duration, Duration::new(1_700_000_000, 123_456_789));
        assert_eq!(parts_from_duration(duration), (1_700_000_000, 123_456_789));
    }

    #[test]
    fn rejects_invalid_timespec() {
        assert_eq!(duration_from_parts(1, 1_000_000_000), None);
        assert_eq!(duration_from_parts(1, -1), None);
        assert_eq!(duration_from_parts(-1, 0), None, "pre-epoch is not representable");
    }

    #[test]
    fn system_time_difference_is_signed() {
        let earlier = Duration::from_secs(10);
        let later = Duration::from_secs(12);
        assert_eq!(sub_times(later, earlier), Ok(Duration::from_secs(2)));
        assert_eq!(sub_times(earlier, later), Err(Duration::from_secs(2)));
    }

    #[test]
    fn duration_arithmetic_matches_std() {
        let base = Duration::new(1_700_000_000, 900_000_000);
        let delta = Duration::from_millis(250);
        assert_eq!(
            add_duration(base, delta),
            Some(Duration::new(1_700_000_001, 150_000_000))
        );
        assert_eq!(sub_duration(base, delta), Some(Duration::new(1_700_000_000, 650_000_000)));
        assert_eq!(sub_duration(Duration::from_secs(1), Duration::from_secs(2)), None);
    }

    #[test]
    fn instant_parts_clamp() {
        assert_eq!(monotonic_parts(3, 42), (3, 42));
        assert_eq!(monotonic_parts(3, -5), (3, 0));
        assert_eq!(monotonic_parts(3, NANOS_PER_SEC + 5), (3, 999_999_999));
    }

    #[test]
    fn max_parts_saturate() {
        let (secs, nanos) = parts_from_duration(Duration::MAX);
        assert_eq!(secs, i64::MAX);
        assert_eq!(nanos, 999_999_999);
    }
}
