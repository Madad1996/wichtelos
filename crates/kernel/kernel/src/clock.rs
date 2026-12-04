//! Wall-clock and uptime services.
//!
//! [`init`] snapshots the PL031 RTC (when present) and `CNTPCT_EL0`; afterwards
//! [`now_epoch`] derives the current Unix time from the counter delta and
//! [`uptime_ms`] the time since boot. Without an RTC the epoch base is 0, so
//! the clock reports "seconds since boot" instead of a wall-clock date.
//!
//! The shell's `date` command gets a real date through
//! [`date_info`] (installed as `ShellContext::now`); `uptime` keeps using the
//! [`rkos_terminal::TextIo::uptime_ms`] backend.
use alloc::format;
use alloc::string::String;

use rkos_terminal::commands::DateInfo;

use crate::arch;
use crate::drivers::pl031::{Pl031, PL031_BASE};

struct ClockState {
    initialized: bool,
    has_rtc: bool,
    epoch_base: u64,
    counter_base: u64,
    frequency: u64,
}

static mut STATE: ClockState = ClockState {
    initialized: false,
    has_rtc: false,
    epoch_base: 0,
    counter_base: 0,
    frequency: 0,
};

fn state() -> &'static mut ClockState {
    // SAFETY: the kernel is single-threaded; the clock state is only touched
    // from boot and the shell/desktop main loops, never from an IRQ.
    unsafe { &mut *core::ptr::addr_of_mut!(STATE) }
}

/// Snapshot the RTC and the generic counter once, early in the boot.
pub fn init() {
    let counter_base = arch::cntpct();
    let frequency = arch::cntfrq();
    let rtc = Pl031::init();
    let (epoch_base, has_rtc) = match rtc {
        Some(rtc) => (rtc.read_epoch(), true),
        None => (0, false),
    };

    let state = state();
    state.initialized = true;
    state.has_rtc = has_rtc;
    state.epoch_base = epoch_base;
    state.counter_base = counter_base;
    state.frequency = frequency;

    if has_rtc {
        crate::kprintln!(
            "clock: PL031 @{:#x}, epoch={} ({} s seit 1970)",
            PL031_BASE,
            epoch_base,
            epoch_base
        );
    } else {
        crate::kprintln!("clock: keine RTC, nur Uptime");
    }
}

/// `true` when a PL031 was found.
pub fn has_rtc() -> bool {
    state().has_rtc
}

/// Current Unix time in seconds (RTC base + counter delta). Without an RTC
/// this is the number of seconds since boot.
pub fn now_epoch() -> u64 {
    let state = state();
    if !state.initialized {
        return 0;
    }
    let delta = arch::cntpct().saturating_sub(state.counter_base);
    let seconds = if state.frequency > 0 {
        delta / state.frequency
    } else {
        0
    };
    state.epoch_base.saturating_add(seconds)
}

/// Milliseconds since boot (counter based).
pub fn uptime_ms() -> u64 {
    let state = state();
    if !state.initialized || state.frequency == 0 {
        return 0;
    }
    let delta = arch::cntpct().saturating_sub(state.counter_base);
    ((delta as u128 * 1000) / state.frequency as u128) as u64
}

/// Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
fn civil_from_days(days: i64) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    (year as i32, month as u32, day as u32)
}

/// Local time in the fixed `offset_minutes` timezone.
///
/// Returns `(hour, minute, second, day_of_month)`.
pub fn local_time(offset_minutes: i32) -> (u8, u8, u8, u32) {
    let epoch = now_epoch() as i64 + offset_minutes as i64 * 60;
    let days = epoch.div_euclid(86_400);
    let seconds = epoch.rem_euclid(86_400);
    let (_, _, day) = civil_from_days(days);
    (
        (seconds / 3600) as u8,
        ((seconds / 60) % 60) as u8,
        (seconds % 60) as u8,
        day,
    )
}

/// Local calendar date `(year, month, day)` in `offset_minutes`.
pub fn local_date(offset_minutes: i32) -> (i32, u32, u32) {
    let epoch = now_epoch() as i64 + offset_minutes as i64 * 60;
    civil_from_days(epoch.div_euclid(86_400))
}

/// `HH:MM` (24 h) or `H:MM AM/PM` (12 h) for the fixed offset.
pub fn format_hm(offset_minutes: i32, clock_24h: bool) -> String {
    let (hour, minute, _, _) = local_time(offset_minutes);
    if clock_24h {
        format!("{:02}:{:02}", hour, minute)
    } else {
        let hour12 = match hour % 12 {
            0 => 12,
            value => value,
        };
        let suffix = if hour < 12 { "AM" } else { "PM" };
        format!("{}:{:02} {}", hour12, minute, suffix)
    }
}

/// `DateInfo` for the shell's `date` command (UTC, offset 0).
pub fn date_info() -> DateInfo {
    let (year, month, day) = local_date(0);
    let (hour, minute, second, _) = local_time(0);
    DateInfo {
        year: year.max(0) as u16,
        month: month as u8,
        day: day as u8,
        hour,
        minute,
        second,
    }
}
