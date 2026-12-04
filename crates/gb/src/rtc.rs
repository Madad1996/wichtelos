//! Host time source for MBC3 real-time clocks.
//!
//! The emulator core is `no_std`; the platform (app or test) supplies the
//! clock with [`set_ms`]. Without a source the RTC simply stays at zero.

use core::sync::atomic::{AtomicU64, Ordering};

static NOW_MS: AtomicU64 = AtomicU64::new(0);

/// Update the millisecond clock used by MBC3 RTC registers.
pub fn set_ms(ms: u64) {
    NOW_MS.store(ms, Ordering::Relaxed);
}

/// Current clock in milliseconds (zero when the platform set none).
pub fn now_ms() -> u64 {
    NOW_MS.load(Ordering::Relaxed)
}

/// Current clock in whole seconds.
pub fn now_secs() -> u64 {
    now_ms() / 1000
}
