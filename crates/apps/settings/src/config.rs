//! Settings persistence and UI helpers.
//!
//! The file format, parser, validation and serializer are owned by
//! [`rkos_config`]; this module only adds the UI policy (accent presets,
//! timezone presets, display presets) and small accessors on top of
//! [`rkos_config::Settings`]. There is deliberately no second parser or
//! serializer here.

use alloc::format;
use alloc::string::String;

use rkos_config::{Settings, ThemeName};
use rkos_theme::Theme;

/// Path of the persisted settings file (same as the kernel's first choice).
pub const SETTINGS_PATH: &str = rkos_config::DISK_PATH;

/// Accent presets: `(label, 0xRRGGBB)`.
pub const ACCENTS: [(&str, u32); 6] = [
    ("Indigo", 0x7c_6c_f5),
    ("Blau", 0x4f_9c_f9),
    ("Teal", 0x26_a6_9a),
    ("Gruen", 0x4c_af_50),
    ("Orange", 0xff_b7_4d),
    ("Rot", 0xef_53_50),
];

/// Selectable framebuffer modes, in cycle order.
///
/// All values are even and inside the `rkos-config` validation range.
pub const DISPLAYS: [(u16, u16); 5] = [
    (800, 600),
    (1024, 768),
    (1280, 720),
    (1280, 800),
    (1920, 1080),
];

/// One timezone preset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimezonePreset {
    pub label: &'static str,
    pub offset_minutes: i32,
}

/// Timezone presets (labels as written to `timezone_label`).
pub const TIMEZONES: [TimezonePreset; 7] = [
    TimezonePreset {
        label: "UTC",
        offset_minutes: 0,
    },
    TimezonePreset {
        label: "CET",
        offset_minutes: 60,
    },
    TimezonePreset {
        label: "CEST",
        offset_minutes: 120,
    },
    TimezonePreset {
        label: "EST",
        offset_minutes: -300,
    },
    TimezonePreset {
        label: "PST",
        offset_minutes: -480,
    },
    TimezonePreset {
        label: "JST",
        offset_minutes: 540,
    },
    TimezonePreset {
        label: "AEST",
        offset_minutes: 600,
    },
];

/// Minimum/largest accepted UTC offset (matches real-world zones).
pub const MIN_OFFSET_MINUTES: i32 = -12 * 60;
pub const MAX_OFFSET_MINUTES: i32 = 14 * 60;

/// Parse through `rkos-config`, then snap the display pair to a UI preset.
///
/// Odd or non-preset even dimensions are clamped to the nearest preset so the
/// display row only ever shows a selectable mode.
pub fn parse_settings(text: &str) -> Settings {
    let normalized = normalize_display_keys(text);
    let mut settings = rkos_config::parse(&normalized);
    let (width, height) = snap_display(settings.display_width, settings.display_height);
    settings.display_width = width;
    settings.display_height = height;
    settings
}

/// Normalize only the two display keys before handing the text to
/// `rkos-config`.
///
/// `rkos-config` deliberately rejects odd dimensions. The UI policy wants odd
/// or non-preset values snapped to the nearest selectable preset instead, so
/// this tiny pass rewrites just those two lines; all parsing, validation and
/// serialization still lives in `rkos-config`.
fn normalize_display_keys(text: &str) -> String {
    let mut width = None;
    let mut height = None;
    for line in text.lines() {
        let line = line.trim();
        if let Some((key, value)) = line.split_once('=') {
            match key.trim() {
                "display_width" => width = value.trim().parse::<u16>().ok(),
                "display_height" => height = value.trim().parse::<u16>().ok(),
                _ => {}
            }
        }
    }
    if width.is_none() && height.is_none() {
        return String::from(text);
    }
    let (snapped_w, snapped_h) = snap_display(
        width.unwrap_or(rkos_config::DEFAULT_DISPLAY_WIDTH),
        height.unwrap_or(rkos_config::DEFAULT_DISPLAY_HEIGHT),
    );
    let mut out = String::new();
    for (index, line) in text.lines().enumerate() {
        if index > 0 {
            out.push('\n');
        }
        let trimmed = line.trim();
        if let Some((key, _)) = trimmed.split_once('=') {
            match key.trim() {
                "display_width" => {
                    out.push_str(&format!("display_width={}", snapped_w));
                    continue;
                }
                "display_height" => {
                    out.push_str(&format!("display_height={}", snapped_h));
                    continue;
                }
                _ => {}
            }
        }
        out.push_str(line);
    }
    out
}

/// UI extensions over the shared [`Settings`] record.
pub trait SettingsExt {
    fn theme_name(&self) -> &'static str;
    fn theme_label(&self) -> &'static str;
    fn cycle_theme(&mut self, delta: isize);

    fn accent_color(&self) -> u32;
    fn accent_index(&self) -> usize;
    fn accent_label(&self) -> &'static str;
    fn accent_hex(&self) -> String;
    fn cycle_accent(&mut self, delta: isize);

    fn toggle_clock(&mut self);
    fn toggle_seconds(&mut self);

    /// App-local date flag, stored in `Settings::extra` until `rkos-config`
    /// grows a real `show_date` field.
    fn show_date(&self) -> bool;
    fn set_show_date(&mut self, value: bool);
    fn toggle_date(&mut self);

    fn timezone_display(&self) -> String;
    fn cycle_timezone(&mut self, delta: isize);
    fn adjust_offset(&mut self, delta_minutes: i32);

    fn display_label(&self) -> String;
    fn display_index(&self) -> Option<usize>;
    fn cycle_display(&mut self, delta: isize);
    fn set_display(&mut self, width: u16, height: u16);

    /// Serialize through `rkos-config`, normalizing the accent and ensuring the
    /// app-local `show_date` key is written.
    fn persisted_text(&self) -> String;
}

impl SettingsExt for Settings {
    fn theme_name(&self) -> &'static str {
        self.theme.as_str()
    }

    fn theme_label(&self) -> &'static str {
        self.theme.label()
    }

    fn cycle_theme(&mut self, delta: isize) {
        let current = ThemeName::ALL
            .iter()
            .position(|name| *name == self.theme)
            .unwrap_or(0);
        self.theme = ThemeName::ALL[wrap(current as isize + delta, ThemeName::ALL.len())];
    }

    fn accent_color(&self) -> u32 {
        self.accent.unwrap_or_else(|| {
            Theme::from_name(self.theme.as_str(), None, 10)
                .accent
                .to_hex()
        })
    }

    fn accent_index(&self) -> usize {
        let rgb = self.accent_color();
        ACCENTS
            .iter()
            .position(|(_, candidate)| *candidate == rgb)
            .unwrap_or(0)
    }

    fn accent_label(&self) -> &'static str {
        let rgb = self.accent_color();
        ACCENTS
            .iter()
            .find(|(_, candidate)| *candidate == rgb)
            .map(|(label, _)| *label)
            .unwrap_or("Custom")
    }

    fn accent_hex(&self) -> String {
        format!("#{:06x}", self.accent_color() & 0x00ff_ffff)
    }

    fn cycle_accent(&mut self, delta: isize) {
        let index = self.accent_index();
        self.accent = Some(ACCENTS[wrap(index as isize + delta, ACCENTS.len())].1);
    }

    fn toggle_clock(&mut self) {
        self.clock_24h = !self.clock_24h;
    }

    fn toggle_seconds(&mut self) {
        self.show_seconds = !self.show_seconds;
    }

    fn show_date(&self) -> bool {
        self.extra
            .iter()
            .find(|(key, _)| key == "show_date" || key == "date")
            .and_then(|(_, value)| parse_bool(value))
            .unwrap_or(false)
    }

    fn set_show_date(&mut self, value: bool) {
        self.extra
            .retain(|(key, _)| key != "show_date" && key != "date");
        self.extra.push((
            String::from("show_date"),
            String::from(if value { "1" } else { "0" }),
        ));
    }

    fn toggle_date(&mut self) {
        let next = !self.show_date();
        self.set_show_date(next);
    }

    fn timezone_display(&self) -> String {
        format!(
            "{} {}",
            self.timezone_label,
            format_offset(self.utc_offset_minutes)
        )
    }

    fn cycle_timezone(&mut self, delta: isize) {
        let current = TIMEZONES
            .iter()
            .position(|preset| {
                preset.label == self.timezone_label
                    && preset.offset_minutes == self.utc_offset_minutes
            })
            .or_else(|| {
                TIMEZONES
                    .iter()
                    .position(|preset| preset.offset_minutes == self.utc_offset_minutes)
            })
            .unwrap_or(0);
        let preset = TIMEZONES[wrap(current as isize + delta, TIMEZONES.len())];
        self.timezone_label = String::from(preset.label);
        self.utc_offset_minutes = preset.offset_minutes;
    }

    fn adjust_offset(&mut self, delta_minutes: i32) {
        self.utc_offset_minutes =
            (self.utc_offset_minutes + delta_minutes).clamp(MIN_OFFSET_MINUTES, MAX_OFFSET_MINUTES);
    }

    fn display_label(&self) -> String {
        format!("{}x{}", self.display_width, self.display_height)
    }

    fn display_index(&self) -> Option<usize> {
        DISPLAYS.iter().position(|(width, height)| {
            *width == self.display_width && *height == self.display_height
        })
    }

    fn cycle_display(&mut self, delta: isize) {
        let current = self.display_index().unwrap_or(0);
        let (width, height) = DISPLAYS[wrap(current as isize + delta, DISPLAYS.len())];
        self.display_width = width;
        self.display_height = height;
    }

    fn set_display(&mut self, width: u16, height: u16) {
        (self.display_width, self.display_height) = snap_display(width, height);
    }

    fn persisted_text(&self) -> String {
        let mut copy = self.clone();
        if copy.accent.is_none() {
            copy.accent = Some(self.accent_color());
        }
        if !copy.extra.iter().any(|(key, _)| key == "show_date") {
            copy.extra.push((
                String::from("show_date"),
                String::from(if self.show_date() { "1" } else { "0" }),
            ));
        }
        rkos_config::to_text(&copy)
    }
}

/// Format a signed UTC offset as `+HH:MM` / `-HH:MM`.
pub fn format_offset(minutes: i32) -> String {
    let sign = if minutes < 0 { '-' } else { '+' };
    let absolute = minutes.unsigned_abs();
    format!("{}{:02}:{:02}", sign, absolute / 60, absolute % 60)
}

/// Nearest display preset by width+height distance (ties keep preset order).
///
/// The result is always an even, in-range preset.
pub fn snap_display(width: u16, height: u16) -> (u16, u16) {
    let mut best = DISPLAYS[0];
    let mut best_distance = u32::MAX;
    for &(candidate_w, candidate_h) in DISPLAYS.iter() {
        let distance =
            u32::from(width.abs_diff(candidate_w)) + u32::from(height.abs_diff(candidate_h));
        if distance < best_distance {
            best_distance = distance;
            best = (candidate_w, candidate_h);
        }
    }
    best
}

fn parse_bool(value: &str) -> Option<bool> {
    match value {
        "1" | "true" | "on" | "ja" => Some(true),
        "0" | "false" | "off" | "nein" => Some(false),
        _ => None,
    }
}

fn wrap(value: isize, len: usize) -> usize {
    let len = len as isize;
    (((value % len) + len) % len) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_come_from_rkos_config() {
        let settings = Settings::default();
        assert_eq!(settings.theme, ThemeName::OrchisDark);
        assert_eq!(settings.display_width, 1024);
        assert_eq!(settings.display_height, 768);
        assert_eq!(settings.timezone_label, "UTC");
        assert!(!settings.show_date());
    }

    #[test]
    fn to_text_roundtrip_keeps_display_and_date() {
        let mut settings = Settings::default();
        settings.cycle_display(2); // 1280x800
        settings.set_show_date(true);
        let text = settings.persisted_text();
        assert!(text.contains("display_width=1280\n"), "{text}");
        assert!(text.contains("display_height=800\n"), "{text}");
        assert!(text.contains("show_date=1\n"), "{text}");
        let parsed = parse_settings(&text);
        assert_eq!(parsed.display_width, 1280);
        assert_eq!(parsed.display_height, 800);
        assert!(parsed.show_date());
    }

    #[test]
    fn old_file_without_display_keys_uses_defaults() {
        let parsed = parse_settings("theme=classic\ntimezone_label=CET\n");
        assert_eq!((parsed.display_width, parsed.display_height), (1024, 768));
    }

    #[test]
    fn odd_or_unknown_dimensions_snap_to_the_nearest_even_preset() {
        assert_eq!(snap_display(1000, 700), (1024, 768));
        assert_eq!(snap_display(1290, 790), (1280, 800));
        assert_eq!(snap_display(1920, 1200), (1920, 1080));
        assert_eq!(snap_display(999, 601), (1024, 768));
        // rkos-config rejects odd values and falls back to its defaults; the
        // app still shows a valid preset.
        let parsed = parse_settings("display_width=1001\ndisplay_height=701\n");
        assert_eq!((parsed.display_width, parsed.display_height), (1024, 768));
        let parsed = parse_settings("display_width=1279\ndisplay_height=719\n");
        assert_eq!((parsed.display_width, parsed.display_height), (1280, 720));
    }
}
