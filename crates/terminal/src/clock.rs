//! Clock formatting helpers for the `date`, `uptime` and `tz` commands.
//!
//! Everything here is pure (`String` in, `String` out): the platform supplies
//! the wall-clock seconds since the Unix epoch and the monotonic uptime via
//! [`crate::ShellContext`], and this module turns them into the ASCII strings
//! the shell prints. That keeps the formatting testable on the host without a
//! real-time clock or a UART.
//!
//! # Time zones
//!
//! Only fixed offsets from UTC are supported (config key
//! `utc_offset_minutes`). The short label comes from the platform
//! (`ShellContext::tz_label`, config key `timezone_label`); when it is empty a
//! label is derived from the offset for the common Central European cases
//! (`UTC`, `CET`, `CEST`). Unknown offsets are printed without a label.
use alloc::format;
use alloc::string::String;
use core::fmt::Write;

use crate::commands::DateInfo;

/// German weekday abbreviations, indexed by `(days + 4) mod 7`.
const WEEKDAYS: [&str; 7] = ["So", "Mo", "Di", "Mi", "Do", "Fr", "Sa"];

/// ASCII-only German month abbreviations (Maerz -> "Maer").
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Maer", "Apr", "Mai", "Jun", "Jul", "Aug", "Sep", "Okt", "Nov", "Dez",
];

/// Offset of the Central European Time zone in minutes (UTC+1).
pub const CET_MINUTES: i32 = 60;
/// Offset of Central European Summer Time in minutes (UTC+2).
pub const CEST_MINUTES: i32 = 120;
/// Lowest accepted offset (UTC-12:00).
pub const MIN_OFFSET_MINUTES: i32 = -12 * 60;
/// Highest accepted offset (UTC+14:00).
pub const MAX_OFFSET_MINUTES: i32 = 14 * 60;

/// Short time-zone label for a fixed offset, if one is commonly known.
///
/// Returns `None` for offsets without a conventional short label, e.g.
/// `+05:30`; `date` then prints only the numeric `(UTC+05:30)` part.
pub fn derived_label(utc_offset_minutes: i32) -> Option<&'static str> {
    match utc_offset_minutes {
        0 => Some("UTC"),
        CET_MINUTES => Some("CET"),
        CEST_MINUTES => Some("CEST"),
        _ => None,
    }
}

/// Effective label: the configured one if non-empty, else the derived one.
pub fn tz_label(utc_offset_minutes: i32, configured: &'static str) -> Option<&'static str> {
    if configured.is_empty() {
        derived_label(utc_offset_minutes)
    } else {
        Some(configured)
    }
}

/// Format a fixed offset as `+HH:MM` / `-HH:MM`.
pub fn format_offset(utc_offset_minutes: i32) -> String {
    let minutes = i64::from(utc_offset_minutes);
    let sign = if minutes < 0 { '-' } else { '+' };
    let abs = minutes.abs();
    format!("{}{:02}:{:02}", sign, abs / 60, abs % 60)
}

/// Human readable zone description, e.g. `CET (UTC+01:00)` or `(UTC+05:30)`.
pub fn format_zone(utc_offset_minutes: i32, configured: &'static str) -> String {
    let offset = format_offset(utc_offset_minutes);
    match tz_label(utc_offset_minutes, configured) {
        Some(label) => format!("{label} (UTC{offset})"),
        None => format!("(UTC{offset})"),
    }
}

/// Parse a time-zone argument: `+02:00`, `-05:30`, `+2`, `2:15`, `UTC`, `CET`.
///
/// Returns the offset in minutes east of UTC. Accepts `-12:00..=+14:00`, which
/// is the same range the config file allows.
pub fn parse_offset(text: &str) -> Option<i32> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    if text.eq_ignore_ascii_case("UTC") || text.eq_ignore_ascii_case("GMT") || text == "Z" {
        return Some(0);
    }
    if text.eq_ignore_ascii_case("CET") {
        return Some(CET_MINUTES);
    }
    if text.eq_ignore_ascii_case("CEST") {
        return Some(CEST_MINUTES);
    }

    let (sign, rest) = match text.as_bytes()[0] {
        b'+' => (1i32, &text[1..]),
        b'-' => (-1i32, &text[1..]),
        _ => (1i32, text),
    };
    let (hour_text, minute_text) = match rest.split_once(':') {
        Some((hour, minute)) => (hour, minute),
        None => (rest, "0"),
    };
    if hour_text.is_empty()
        || hour_text.len() > 2
        || minute_text.len() > 2
        || !hour_text.bytes().all(|b| b.is_ascii_digit())
        || !minute_text.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let hours: i32 = hour_text.parse().ok()?;
    let minutes: i32 = minute_text.parse().ok()?;
    if minutes > 59 {
        return None;
    }
    let total = sign * (hours * 60 + minutes);
    if !(MIN_OFFSET_MINUTES..=MAX_OFFSET_MINUTES).contains(&total) {
        return None;
    }
    Some(total)
}

/// Seconds since the Unix epoch for a firmware [`DateInfo`] (treated as UTC).
///
/// Returns 0 for the "no clock" marker (year 0) and for dates before 1970.
pub fn date_info_to_epoch(info: &DateInfo) -> u64 {
    if info.year == 0 || info.month == 0 || info.day == 0 {
        return 0;
    }
    let days = days_from_civil(info.year as i64, info.month as u32, info.day as u32);
    let seconds = days * 86_400
        + i64::from(info.hour) * 3_600
        + i64::from(info.minute) * 60
        + i64::from(info.second);
    if seconds <= 0 {
        0
    } else {
        seconds as u64
    }
}

/// Convert days since the Unix epoch to `(year, month, day)` (proleptic Gregorian).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097; // [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32; // [1, 12]
    let year = if month <= 2 { year + 1 } else { year };
    (year, month, day)
}

/// Convert a civil date to days since the Unix epoch (proleptic Gregorian).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400; // [0, 399]
    let doy =
        (153 * (if month > 2 { month - 3 } else { month + 9 }) as i64 + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Local minute of the day (0..1439) for `epoch_ms`, using the fixed offset.
pub fn minute_of_day(epoch_ms: u64, utc_offset_minutes: i32) -> u32 {
    let local = epoch_ms as i64 / 1000 + i64::from(utc_offset_minutes) * 60;
    (local.rem_euclid(86_400) / 60) as u32
}

/// Format `epoch_ms` as `YYYY-MM-DD HH:MM:SS.mmm` in the configured zone.
///
/// Used by the log viewer (`rklog`); the date is proleptic Gregorian and the
/// seconds part is zero-padded.
pub fn format_timestamp_ms(epoch_ms: u64, utc_offset_minutes: i32) -> String {
    let local = (epoch_ms / 1000) as i64 + i64::from(utc_offset_minutes) * 60;
    let days = local.div_euclid(86_400);
    let seconds_of_day = local.rem_euclid(86_400) as u64;
    let (year, month, day) = civil_from_days(days);
    let hour = seconds_of_day / 3_600;
    let minute = (seconds_of_day % 3_600) / 60;
    let second = seconds_of_day % 60;
    let millis = epoch_ms % 1_000;
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}.{millis:03}")
}

/// Format a wall-clock timestamp like `Mo 3. Dez 2026, 20:15:42 CET (UTC+01:00)`.
///
/// `epoch_seconds` is UTC; `utc_offset_minutes` shifts it to local time.
/// `clock_24h == false` renders `8:15:42 PM` instead of `20:15:42`.
pub fn format_date(
    epoch_seconds: u64,
    utc_offset_minutes: i32,
    clock_24h: bool,
    configured_label: &'static str,
) -> String {
    let local = epoch_seconds as i64 + i64::from(utc_offset_minutes) * 60;
    let days = local.div_euclid(86_400);
    let seconds_of_day = local.rem_euclid(86_400) as u64;
    let (year, month, day) = civil_from_days(days);
    let weekday = WEEKDAYS[((days + 4).rem_euclid(7)) as usize];
    let hour = seconds_of_day / 3_600;
    let minute = (seconds_of_day % 3_600) / 60;
    let second = seconds_of_day % 60;

    let mut out = String::new();
    let _ = write!(
        out,
        "{} {}. {} {}, ",
        weekday,
        day,
        MONTHS[(month - 1) as usize],
        year
    );
    if clock_24h {
        let _ = write!(out, "{:02}:{:02}:{:02}", hour, minute, second);
    } else {
        let (hour12, suffix) = match hour {
            0 => (12, "AM"),
            1..=11 => (hour, "AM"),
            12 => (12, "PM"),
            _ => (hour - 12, "PM"),
        };
        let _ = write!(out, "{}:{:02}:{:02} {}", hour12, minute, second, suffix);
    }
    if let Some(label) = tz_label(utc_offset_minutes, configured_label) {
        let _ = write!(out, " {}", label);
    }
    let _ = write!(out, " (UTC{})", format_offset(utc_offset_minutes));
    out
}

/// `up 5m 12s` style duration for the `uptime` command.
pub fn format_uptime(ms: u64) -> String {
    let total = ms / 1_000;
    let days = total / 86_400;
    let hours = (total % 86_400) / 3_600;
    let minutes = (total % 3_600) / 60;
    let seconds = total % 60;
    if days > 0 {
        format!("up {days}d {hours}h {minutes}m")
    } else if hours > 0 {
        format!("up {hours}h {minutes}m {seconds}s")
    } else if minutes > 0 {
        format!("up {minutes}m {seconds}s")
    } else {
        format!("up {seconds}s")
    }
}

/// `HH:MM:SS` for the "no RTC" message; hours grow past 99 if needed.
pub fn format_hms(ms: u64) -> String {
    let total = ms / 1_000;
    let hours = total / 3_600;
    let minutes = (total % 3_600) / 60;
    let seconds = total % 60;
    format!("{hours:02}:{minutes:02}:{seconds:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-12-03 19:15:42 UTC, a Thursday.
    fn thursday_evening() -> u64 {
        let days = days_from_civil(2026, 12, 3);
        (days * 86_400 + 19 * 3_600 + 15 * 60 + 42) as u64
    }

    #[test]
    fn date_24h_with_cet_offset() {
        assert_eq!(
            format_date(thursday_evening(), CET_MINUTES, true, ""),
            "Do 3. Dez 2026, 20:15:42 CET (UTC+01:00)"
        );
    }

    #[test]
    fn date_12h_formats_am_pm() {
        assert_eq!(
            format_date(thursday_evening(), CET_MINUTES, false, ""),
            "Do 3. Dez 2026, 8:15:42 PM CET (UTC+01:00)"
        );
        // Midnight and noon are the two special cases.
        let midnight = (days_from_civil(2026, 12, 3) * 86_400) as u64;
        assert_eq!(
            format_date(midnight, 0, false, ""),
            "Do 3. Dez 2026, 12:00:00 AM UTC (UTC+00:00)"
        );
        let noon = midnight + 12 * 3_600;
        assert_eq!(
            format_date(noon, 0, false, ""),
            "Do 3. Dez 2026, 12:00:00 PM UTC (UTC+00:00)"
        );
    }

    #[test]
    fn date_24h_midnight_is_zero_padded() {
        let midnight = (days_from_civil(2026, 12, 3) * 86_400) as u64;
        assert_eq!(
            format_date(midnight, 0, true, ""),
            "Do 3. Dez 2026, 00:00:00 UTC (UTC+00:00)"
        );
    }

    #[test]
    fn negative_offset_can_move_the_date_to_the_previous_day() {
        // 2026-12-03 01:30 UTC is 2026-12-02 20:30 in UTC-5.
        let timestamp = (days_from_civil(2026, 12, 3) * 86_400 + 3_600 + 30 * 60) as u64;
        assert_eq!(
            format_date(timestamp, -5 * 60, true, ""),
            "Mi 2. Dez 2026, 20:30:00 (UTC-05:00)"
        );
    }

    #[test]
    fn configured_label_wins_over_the_derived_one() {
        assert_eq!(
            format_date(thursday_evening(), CET_MINUTES, true, "MEZ"),
            "Do 3. Dez 2026, 20:15:42 MEZ (UTC+01:00)"
        );
        assert_eq!(format_zone(CEST_MINUTES, "MESZ"), "MESZ (UTC+02:00)");
    }

    #[test]
    fn zone_labels_are_derived_for_central_europe() {
        assert_eq!(format_zone(0, ""), "UTC (UTC+00:00)");
        assert_eq!(format_zone(CET_MINUTES, ""), "CET (UTC+01:00)");
        assert_eq!(format_zone(CEST_MINUTES, ""), "CEST (UTC+02:00)");
        assert_eq!(format_zone(330, ""), "(UTC+05:30)");
        assert_eq!(format_offset(-330), "-05:30");
        assert_eq!(format_offset(0), "+00:00");
        assert_eq!(format_offset(90), "+01:30");
    }

    #[test]
    fn parse_offset_accepts_common_notations() {
        assert_eq!(parse_offset("+02:00"), Some(120));
        assert_eq!(parse_offset("-05:30"), Some(-330));
        assert_eq!(parse_offset("+2"), Some(120));
        assert_eq!(parse_offset("2:15"), Some(135));
        assert_eq!(parse_offset("-0:00"), Some(0));
        assert_eq!(parse_offset("UTC"), Some(0));
        assert_eq!(parse_offset("cet"), Some(60));
        assert_eq!(parse_offset("CEST"), Some(120));
        assert_eq!(parse_offset("+14:00"), Some(840));
        assert_eq!(parse_offset("-12:00"), Some(-720));
    }

    #[test]
    fn parse_offset_rejects_garbage_and_out_of_range() {
        for bad in ["", "abc", "+", "+2:60", "+14:01", "-12:01", "1:234", "++1"] {
            assert_eq!(parse_offset(bad), None, "should reject {bad:?}");
        }
    }

    #[test]
    fn uptime_duration_formats_days_hours_minutes() {
        assert_eq!(format_uptime(0), "up 0s");
        assert_eq!(format_uptime(5_000), "up 5s");
        assert_eq!(format_uptime(312_000), "up 5m 12s");
        assert_eq!(format_uptime(3_723_000), "up 1h 2m 3s");
        assert_eq!(format_uptime(90_061_000), "up 1d 1h 1m");
    }

    #[test]
    fn hms_is_zero_padded() {
        assert_eq!(format_hms(0), "00:00:00");
        assert_eq!(format_hms(312_000), "00:05:12");
        assert_eq!(format_hms(3_723_000), "01:02:03");
    }

    #[test]
    fn date_info_roundtrips_through_the_epoch_conversion() {
        let info = DateInfo {
            year: 2026,
            month: 12,
            day: 3,
            hour: 13,
            minute: 43,
            second: 7,
        };
        let epoch = date_info_to_epoch(&info);
        assert_eq!(
            format_date(epoch, 0, true, ""),
            "Do 3. Dez 2026, 13:43:07 UTC (UTC+00:00)"
        );
        // The "no clock" marker maps to 0.
        let empty = DateInfo {
            year: 0,
            month: 0,
            day: 0,
            hour: 0,
            minute: 0,
            second: 0,
        };
        assert_eq!(date_info_to_epoch(&empty), 0);
    }

    #[test]
    fn civil_dates_roundtrip_across_leap_years() {
        for (year, month, day) in [
            (1970, 1, 1),
            (2000, 2, 29),
            (2024, 2, 29),
            (2026, 12, 3),
            (1999, 12, 31),
        ] {
            let days = days_from_civil(year, month, day);
            assert_eq!(civil_from_days(days), (year, month, day));
        }
    }
}
