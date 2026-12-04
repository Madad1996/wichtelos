//! Taskbar clock formatting for the desktop process.
//!
//! The kernel used to format the clock (`kernel::settings::format_clock`); in
//! phase C this is desktop policy and lives here. Input is the wall clock from
//! `clock_gettime(CLOCK_REALTIME)` (or `None` without an RTC) plus the upload
//! settings parsed from the VFS config file.

use alloc::format;
use alloc::string::String;
use rkos_config::Settings;

/// Format the taskbar clock.
///
/// * `unix_seconds` - wall clock; `None` falls back to `up Ns` (no RTC).
/// * `uptime_ms` - monotonic time, used for the fallback.
///
/// The layouts match the previous kernel formatting exactly: `17:06`,
/// `17:06:13`, `5:06 PM`, `5:06:13 PM`.
pub fn format_clock(unix_seconds: Option<u64>, uptime_ms: u64, settings: &Settings) -> String {
    let Some(unix_seconds) = unix_seconds else {
        return format!("up {}s", uptime_ms / 1000);
    };
    if unix_seconds == 0 {
        // No RTC wired yet: show an explicit placeholder, not 01:00.
        return String::from("--:--");
    }
    let local = unix_seconds as i64 + settings.utc_offset_minutes as i64 * 60;
    let seconds_of_day = local.rem_euclid(86_400) as u32;
    let hour = seconds_of_day / 3600;
    let minute = (seconds_of_day / 60) % 60;
    let second = seconds_of_day % 60;
    if settings.clock_24h {
        if settings.show_seconds {
            format!("{hour:02}:{minute:02}:{second:02}")
        } else {
            format!("{hour:02}:{minute:02}")
        }
    } else {
        let hour12 = match hour % 12 {
            0 => 12,
            value => value,
        };
        let suffix = if hour < 12 { "AM" } else { "PM" };
        if settings.show_seconds {
            format!("{hour12}:{minute:02}:{second:02} {suffix}")
        } else {
            format!("{hour12}:{minute:02} {suffix}")
        }
    }
}

/// Format the short date shown next to the clock in the System 7 menu bar.
///
/// Returns an empty string when there is no wall clock (no RTC) or the clock is
/// still at the epoch placeholder. The format is the German short form with a
/// two-letter weekday, e.g. `Do 03.12.`.
pub fn format_date(unix_seconds: Option<u64>, settings: &Settings) -> String {
    let Some(unix_seconds) = unix_seconds else {
        return String::new();
    };
    if unix_seconds == 0 {
        return String::new();
    }
    let local = unix_seconds as i64 + settings.utc_offset_minutes as i64 * 60;
    let days = local.div_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let weekday = (days + 4).rem_euclid(7) as usize;
    const NAMES: [&str; 7] = ["So", "Mo", "Di", "Mi", "Do", "Fr", "Sa"];
    let _ = year;
    format!("{} {day:02}.{month:02}.", NAMES[weekday])
}

/// Days since 1970-01-01 -> `(year, month, day)` (Howard Hinnant's algorithm).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rkos_config::Settings;

    fn settings(offset: i32, clock_24h: bool, seconds: bool) -> Settings {
        Settings {
            utc_offset_minutes: offset,
            clock_24h,
            show_seconds: seconds,
            ..Settings::default()
        }
    }

    #[test]
    fn formats_24h_and_12h_like_the_kernel() {
        // 2025-01-01T16:09:52Z
        let epoch = 1_735_747_792u64;
        assert_eq!(
            format_clock(Some(epoch), 0, &settings(0, true, false)),
            "16:09"
        );
        assert_eq!(
            format_clock(Some(epoch), 0, &settings(0, true, true)),
            "16:09:52"
        );
        assert_eq!(
            format_clock(Some(epoch), 0, &settings(0, false, false)),
            "4:09 PM"
        );
        assert_eq!(
            format_clock(Some(epoch), 0, &settings(0, false, true)),
            "4:09:52 PM"
        );
        assert_eq!(
            format_clock(Some(0), 0, &settings(0, false, false)),
            "--:--"
        );
    }

    #[test]
    fn applies_the_utc_offset() {
        let epoch = 1_735_747_792u64; // 16:09:52 UTC
        assert_eq!(
            format_clock(Some(epoch), 0, &settings(60, true, false)),
            "17:09"
        );
        assert_eq!(
            format_clock(Some(epoch), 0, &settings(-300, true, false)),
            "11:09"
        );
        assert_eq!(
            format_clock(Some(epoch), 0, &settings(90, false, false)),
            "5:39 PM"
        );
    }

    #[test]
    fn formats_the_system7_date() {
        let epoch = 1_735_747_792u64; // 2025-01-01T16:09:52Z, a Wednesday
        assert_eq!(
            format_date(Some(epoch), &settings(0, true, false)),
            "Mi 01.01."
        );
        // The UTC offset can move the date to the next day.
        assert_eq!(
            format_date(Some(epoch + 8 * 3600), &settings(0, true, false)),
            "Do 02.01."
        );
        assert_eq!(
            format_date(Some(epoch), &settings(60, true, false)),
            "Mi 01.01."
        );
        assert_eq!(format_date(None, &Settings::default()), "");
        assert_eq!(format_date(Some(0), &Settings::default()), "");
    }

    #[test]
    fn zero_epoch_shows_a_placeholder() {
        assert_eq!(format_clock(Some(0), 0, &Settings::default()), "--:--");
    }

    #[test]
    fn falls_back_to_uptime_without_an_rtc() {
        assert_eq!(
            format_clock(None, 12_400, &settings(60, true, false)),
            "up 12s"
        );
        assert_eq!(format_clock(None, 0, &Settings::default()), "up 0s");
    }
}
