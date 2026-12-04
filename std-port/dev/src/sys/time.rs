//! Stand-in for `std::sys::time::SystemTime`.

use crate::io;
use crate::time::{Duration, SystemTime as StdSystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SystemTime(pub StdSystemTime);

impl SystemTime {
    pub fn new(sec: i64, nsec: i64) -> io::Result<Self> {
        let secs = sec.unsigned_abs();
        let nanos = if nsec < 0 { 0 } else { (nsec as u32).min(999_999_999) };
        let delta = Duration::new(secs, nanos);
        let time = if sec >= 0 {
            UNIX_EPOCH.checked_add(delta)
        } else {
            UNIX_EPOCH.checked_sub(delta)
        };
        time.map(Self).ok_or_else(|| io::Error::from_raw_os_error(75 /* EOVERFLOW */))
    }

    pub fn now() -> io::Result<Self> {
        Ok(Self(StdSystemTime::now()))
    }
}
