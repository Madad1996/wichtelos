//! Persistent settings for rkos: a tiny, dependency-free `key=value` format.
//!
//! The file format is deliberately boring:
//!
//! ```text
//! # comment
//! theme=orchis-dark
//! accent=#7aa2f7
//! wallpaper=/etc/wallpapers/berge.png
//! utc_offset_minutes=60
//! clock_24h=true
//! show_seconds=false
//! timezone_label=CET
//! some/future.key=kept
//! ```
//!
//! * one `key=value` per line, split at the first `=`,
//! * lines whose first non-space character is `#` are comments,
//! * unknown keys are preserved in [`Settings::extra`] and written back by
//!   [`to_text`], so a newer config survives an older reader,
//! * missing keys keep their [`Settings::default`] value,
//! * broken values fall back to the default and add a warning to
//!   [`ParseReport::warnings`],
//! * files are limited to [`MAX_BYTES`] (4 KiB).
//!
//! The format is intentionally not TOML/INI: it must stay readable on the
//! kernel console and implementable without any external crate.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// Maximum size of a settings file in bytes.
pub const MAX_BYTES: usize = 4096;

/// Preferred location: on the persistent FAT32 data disk.
pub const DISK_PATH: &str = "/disk/rkos/settings.conf";
/// Fallback location: in the writable root overlay.
pub const ETC_PATH: &str = "/etc/rkos/settings.conf";
/// Both locations in priority order (disk first).
pub const PATHS: [&str; 2] = [DISK_PATH, ETC_PATH];

/// Smallest accepted display width (even values only).
pub const DISPLAY_WIDTH_MIN: u16 = 320;
/// Largest accepted display width (even values only).
pub const DISPLAY_WIDTH_MAX: u16 = 3840;
/// Smallest accepted display height (even values only).
pub const DISPLAY_HEIGHT_MIN: u16 = 200;
/// Largest accepted display height (even values only).
pub const DISPLAY_HEIGHT_MAX: u16 = 2160;
/// Default display width in pixels.
pub const DEFAULT_DISPLAY_WIDTH: u16 = 1024;
/// Default display height in pixels.
pub const DEFAULT_DISPLAY_HEIGHT: u16 = 768;

/// Canonical value for "no desktop wallpaper" (theme background is drawn).
pub const WALLPAPER_NONE: &str = "none";

/// Longest accepted wallpaper path in bytes.
pub const WALLPAPER_PATH_MAX: usize = 255;

/// Selectable desktop theme.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemeName {
    OrchisDark,
    Classic,
    OrchisLight,
    /// 1-bit "System 7" look: white surfaces, black 1px chrome, dithered
    /// desktop, striped title bars and a top menu bar.
    System7,
    /// Symptom 7: the Macintosh System 7 chrome after the XFCE4/GTK3 theme by
    /// Molten Software (off-white surfaces, grey title stripes, no shadow).
    Symptom7,
}

impl ThemeName {
    /// All variants, in the order they are shown in settings UIs.
    pub const ALL: [ThemeName; 5] = [
        ThemeName::OrchisDark,
        ThemeName::Classic,
        ThemeName::OrchisLight,
        ThemeName::System7,
        ThemeName::Symptom7,
    ];

    /// Human-readable label for menus and dialogs (not serialised).
    pub const fn label(self) -> &'static str {
        match self {
            ThemeName::OrchisDark => "Orchis Dark",
            ThemeName::Classic => "Classic",
            ThemeName::OrchisLight => "Orchis Light",
            ThemeName::System7 => "System 7",
            ThemeName::Symptom7 => "Symptom 7",
        }
    }

    /// Canonical value written by [`to_text`].
    pub const fn as_str(self) -> &'static str {
        match self {
            ThemeName::OrchisDark => "orchis-dark",
            ThemeName::Classic => "classic",
            ThemeName::OrchisLight => "orchis-light",
            ThemeName::System7 => "system7",
            ThemeName::Symptom7 => "symptom7",
        }
    }

    /// Parse a theme value (case-insensitive, `-`/`_` are ignored).
    pub fn parse(value: &str) -> Option<Self> {
        let normalized: String = value
            .chars()
            .filter(|c| *c != '-' && *c != '_')
            .flat_map(|c| c.to_lowercase())
            .collect();
        match normalized.as_str() {
            "orchisdark" => Some(ThemeName::OrchisDark),
            "classic" => Some(ThemeName::Classic),
            "orchislight" => Some(ThemeName::OrchisLight),
            "system7" => Some(ThemeName::System7),
            "symptom7" => Some(ThemeName::Symptom7),
            _ => None,
        }
    }
}

/// Jelly-wobble strength while dragging desktop windows (`wobble=`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WobbleStrength {
    Off,
    Light,
    Normal,
    Strong,
    Extreme,
    Wild,
    Mega,
    Maximum,
}

impl WobbleStrength {
    /// All variants in cycle order (`off` first).
    pub const ALL: [WobbleStrength; 8] = [
        WobbleStrength::Off,
        WobbleStrength::Light,
        WobbleStrength::Normal,
        WobbleStrength::Strong,
        WobbleStrength::Extreme,
        WobbleStrength::Wild,
        WobbleStrength::Mega,
        WobbleStrength::Maximum,
    ];

    /// Human-readable label for the settings app (not serialised).
    pub const fn label(self) -> &'static str {
        match self {
            WobbleStrength::Off => "Aus",
            WobbleStrength::Light => "Leicht",
            WobbleStrength::Normal => "Normal",
            WobbleStrength::Strong => "Stark",
            WobbleStrength::Extreme => "Extrem",
            WobbleStrength::Wild => "Wild",
            WobbleStrength::Mega => "Mega",
            WobbleStrength::Maximum => "Maximum",
        }
    }

    /// Canonical value written by [`to_text`].
    pub const fn as_str(self) -> &'static str {
        match self {
            WobbleStrength::Off => "off",
            WobbleStrength::Light => "light",
            WobbleStrength::Normal => "normal",
            WobbleStrength::Strong => "strong",
            WobbleStrength::Extreme => "extreme",
            WobbleStrength::Wild => "wild",
            WobbleStrength::Mega => "mega",
            WobbleStrength::Maximum => "maximum",
        }
    }

    /// Impulse/amplitude scale passed to the DE (`0.0` = off).
    pub const fn scale(self) -> f32 {
        match self {
            WobbleStrength::Off => 0.0,
            WobbleStrength::Light => 0.8,
            WobbleStrength::Normal => 1.5,
            WobbleStrength::Strong => 3.0,
            WobbleStrength::Extreme => 5.0,
            WobbleStrength::Wild => 7.0,
            WobbleStrength::Mega => 9.0,
            WobbleStrength::Maximum => 11.0,
        }
    }

    /// Parse a strength value (case-insensitive). `true`/`on`/`1` map to
    /// [`WobbleStrength::Strong`] and `false`/`off`/`0` to
    /// [`WobbleStrength::Off`], so older `wobble=true|false` files keep working.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_lowercase().as_str() {
            "off" | "false" | "0" | "no" | "aus" => Some(WobbleStrength::Off),
            "light" | "leicht" => Some(WobbleStrength::Light),
            "normal" => Some(WobbleStrength::Normal),
            "strong" | "stark" | "true" | "1" | "on" | "yes" => Some(WobbleStrength::Strong),
            "extreme" | "extrem" => Some(WobbleStrength::Extreme),
            "wild" => Some(WobbleStrength::Wild),
            "mega" => Some(WobbleStrength::Mega),
            "maximum" | "max" => Some(WobbleStrength::Maximum),
            _ => None,
        }
    }
}

impl Default for WobbleStrength {
    fn default() -> Self {
        WobbleStrength::Strong
    }
}

impl core::fmt::Display for WobbleStrength {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl core::fmt::Display for ThemeName {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// All persisted settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub theme: ThemeName,
    /// Accent colour as `0xRRGGBB`; `None` means "theme default".
    pub accent: Option<u32>,
    /// Screen width in pixels, even, `320..=3840`.
    pub display_width: u16,
    /// Screen height in pixels, even, `200..=2160`.
    pub display_height: u16,
    /// Minutes east of UTC, `-720..=840`.
    pub utc_offset_minutes: i32,
    pub clock_24h: bool,
    pub show_seconds: bool,
    /// Master volume in percent, `0..=100`.
    pub volume: u8,
    /// Desktop wallpaper: an absolute path (`/etc/wallpapers/x.png`,
    /// `/disk/wallpapers/x.jpg`) or [`WALLPAPER_NONE`] for the theme
    /// background. Never empty.
    pub wallpaper: String,
    /// Short timezone label, e.g. `CET`.
    pub timezone_label: String,
    /// Jelly-wobble strength while dragging windows (`wobble=`).
    pub wobble: WobbleStrength,
    /// Unknown key/value pairs, preserving a newer file across a roundtrip.
    pub extra: Vec<(String, String)>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: ThemeName::OrchisDark,
            accent: None,
            display_width: DEFAULT_DISPLAY_WIDTH,
            display_height: DEFAULT_DISPLAY_HEIGHT,
            utc_offset_minutes: 60,
            clock_24h: true,
            show_seconds: false,
            volume: 70,
            wallpaper: String::from(WALLPAPER_NONE),
            timezone_label: String::from("UTC"),
            wobble: WobbleStrength::Strong,
            extra: Vec::new(),
        }
    }
}

/// Diagnostics from a parse run. `parse(text)` discards them; use
/// [`parse_with_report`] when the caller wants to log them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParseReport {
    pub warnings: Vec<String>,
}

impl ParseReport {
    pub fn is_ok(&self) -> bool {
        self.warnings.is_empty()
    }
}

/// Parse a settings file, discarding warnings.
///
/// This is the simple entry point. Use [`parse_with_report`] if the caller
/// wants to log broken lines.
pub fn parse(text: &str) -> Settings {
    parse_with_report(text).0
}

/// Parse a settings file and collect warnings for broken/ignored data.
pub fn parse_with_report(text: &str) -> (Settings, ParseReport) {
    let mut settings = Settings::default();
    let mut report = ParseReport::default();
    let mut consumed = 0usize;

    for line in text.lines() {
        if consumed + line.len() > MAX_BYTES {
            report.warnings.push(format!(
                "file exceeds {} bytes; remaining lines ignored",
                MAX_BYTES
            ));
            break;
        }
        consumed += line.len() + 1;
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = match line.split_once('=') {
            Some((key, value)) => (key.trim(), value.trim()),
            None => {
                report
                    .warnings
                    .push(format!("ignoring line without '=': {line}"));
                continue;
            }
        };
        if key.is_empty() {
            report
                .warnings
                .push(format!("ignoring line with empty key: {line}"));
            continue;
        }
        match key {
            "theme" => match ThemeName::parse(value) {
                Some(theme) => settings.theme = theme,
                None => report
                    .warnings
                    .push(format!("invalid theme '{value}', using default")),
            },
            "accent" => match parse_accent(value) {
                Ok(accent) => settings.accent = accent,
                Err(()) => report
                    .warnings
                    .push(format!("invalid accent '{value}', using default")),
            },
            "display_width" => match parse_dimension(value, DISPLAY_WIDTH_MIN, DISPLAY_WIDTH_MAX) {
                Some(width) => settings.display_width = width,
                None => report.warnings.push(format!(
                    "invalid display_width '{value}' (even {}..={}), using default",
                    DISPLAY_WIDTH_MIN, DISPLAY_WIDTH_MAX
                )),
            },
            "display_height" => {
                match parse_dimension(value, DISPLAY_HEIGHT_MIN, DISPLAY_HEIGHT_MAX) {
                    Some(height) => settings.display_height = height,
                    None => report.warnings.push(format!(
                        "invalid display_height '{value}' (even {}..={}), using default",
                        DISPLAY_HEIGHT_MIN, DISPLAY_HEIGHT_MAX
                    )),
                }
            }
            "utc_offset_minutes" => match value.parse::<i32>() {
                Ok(minutes) if (-720..=840).contains(&minutes) => {
                    settings.utc_offset_minutes = minutes;
                }
                Ok(minutes) => report.warnings.push(format!(
                    "utc_offset_minutes {minutes} outside -720..=840, using default"
                )),
                Err(_) => report.warnings.push(format!(
                    "invalid utc_offset_minutes '{value}', using default"
                )),
            },
            "clock_24h" => match parse_bool(value) {
                Some(value) => settings.clock_24h = value,
                None => report
                    .warnings
                    .push(format!("invalid clock_24h '{value}', using default")),
            },
            "show_seconds" => match parse_bool(value) {
                Some(value) => settings.show_seconds = value,
                None => report
                    .warnings
                    .push(format!("invalid show_seconds '{value}', using default")),
            },
            "volume" => match value.parse::<u8>() {
                Ok(volume) if volume <= 100 => settings.volume = volume,
                Ok(volume) => report.warnings.push(format!(
                    "volume {volume} outside 0..=100, using default"
                )),
                Err(_) => report
                    .warnings
                    .push(format!("invalid volume '{value}', using default")),
            },
            "wallpaper" => match parse_wallpaper(value) {
                Some(path) => settings.wallpaper = path,
                None => report.warnings.push(format!(
                    "invalid wallpaper '{value}', using default (absolute path or none)"
                )),
            },
            "timezone_label" => {
                if value.is_empty() {
                    report
                        .warnings
                        .push(String::from("empty timezone_label, using default"));
                } else {
                    settings.timezone_label = String::from(value);
                }
            }
            "wobble" => match WobbleStrength::parse(value) {
                Some(wobble) => settings.wobble = wobble,
                None => report.warnings.push(format!(
                    "invalid wobble '{value}' (off|light|normal|strong|extreme), using default"
                )),
            },
            _ => settings
                .extra
                .push((String::from(key), String::from(value))),
        }
    }

    // Canonical order makes `parse(&to_text(&settings)) == settings` true even
    // if the source file listed the unknown keys differently.
    settings.extra.sort_by(|left, right| left.0.cmp(&right.0));
    (settings, report)
}

/// Render settings in the canonical, sorted format.
///
/// Comments explain each known key; unknown keys are appended under a
/// "preserved keys" comment. The result is capped at [`MAX_BYTES`] on a line
/// boundary, so it can always be written back through a 4 KiB config file.
pub fn to_text(settings: &Settings) -> String {
    let mut out = String::new();
    out.push_str("# rkos settings -- one key=value per line, # starts a comment\n");
    out.push_str("# theme: orchis-dark | classic | orchis-light | system7 | symptom7\n");
    out.push_str("# accent: #RRGGBB, 0xRRGGBB or none\n");
    out.push_str("# utc_offset_minutes: minutes east of UTC (-720..=840)\n");
    out.push_str("# clock_24h: true | false\n");
    out.push_str("# show_seconds: true | false\n");
    out.push_str("# volume: master volume in percent (0..=100)\n");
    out.push_str("# wallpaper: absolute PNG/JPEG path or none\n");
    out.push_str("# display_width: even screen width in pixels (320..=3840)\n");
    out.push_str("# display_height: even screen height in pixels (200..=2160)\n");
    out.push_str("# timezone_label: short label, e.g. CET\n");
    out.push_str("# wobble: off | light | normal | strong | extreme | wild | mega | maximum\n");

    let accent = match settings.accent {
        Some(value) => format!("#{:06x}", value & 0x00ff_ffff),
        None => String::from("none"),
    };
    let mut entries: Vec<(&str, String)> = alloc::vec![
        ("accent", accent),
        (
            "clock_24h",
            if settings.clock_24h {
                String::from("true")
            } else {
                String::from("false")
            }
        ),
        (
            "show_seconds",
            if settings.show_seconds {
                String::from("true")
            } else {
                String::from("false")
            }
        ),
        ("display_height", format!("{}", settings.display_height)),
        ("display_width", format!("{}", settings.display_width)),
        ("volume", format!("{}", settings.volume)),
        ("theme", String::from(settings.theme.as_str())),
        ("timezone_label", sanitize_value(&settings.timezone_label)),
        (
            "utc_offset_minutes",
            format!("{}", settings.utc_offset_minutes)
        ),
        ("wallpaper", sanitize_value(&settings.wallpaper)),
        ("wobble", String::from(settings.wobble.as_str())),
    ];
    entries.sort_by(|left, right| left.0.cmp(right.0));
    for (key, value) in entries {
        out.push_str(key);
        out.push('=');
        out.push_str(&value);
        out.push('\n');
    }

    let mut extra: Vec<&(String, String)> = settings
        .extra
        .iter()
        .filter(|(key, _)| !is_known_key(key) && !key.is_empty())
        .collect();
    extra.sort_by(|left, right| left.0.cmp(&right.0));
    if !extra.is_empty() {
        out.push_str("# preserved unknown keys\n");
        for (key, value) in extra {
            out.push_str(&sanitize_key(key));
            out.push('=');
            out.push_str(&sanitize_value(value));
            out.push('\n');
        }
    }
    truncate_to_limit(out)
}

fn is_known_key(key: &str) -> bool {
    matches!(
        key,
        "theme"
            | "accent"
            | "utc_offset_minutes"
            | "clock_24h"
            | "show_seconds"
            | "timezone_label"
            | "display_width"
            | "display_height"
            | "volume"
            | "wallpaper"
            | "wobble"
    )
}

/// `None` for an invalid wallpaper value.
///
/// Accepted: [`WALLPAPER_NONE`] (case-insensitive) or an absolute path of at
/// most [`WALLPAPER_PATH_MAX`] bytes without control characters. The value is
/// only configuration, not an authority check; the DE opens the path through
/// the VFS.
fn parse_wallpaper(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    if value.eq_ignore_ascii_case(WALLPAPER_NONE) {
        return Some(String::from(WALLPAPER_NONE));
    }
    if value.len() > WALLPAPER_PATH_MAX
        || !value.starts_with('/')
        || value.chars().any(|c| c.is_control() || c == '\n' || c == '\r')
    {
        return None;
    }
    Some(String::from(value))
}

fn parse_dimension(value: &str, min: u16, max: u16) -> Option<u16> {
    let value = value.parse::<u16>().ok()?;
    if !(min..=max).contains(&value) || !value.is_multiple_of(2) {
        return None;
    }
    Some(value)
}

fn parse_bool(value: &str) -> Option<bool> {
    match value.to_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// `Ok(None)` means "use the theme default"; `Err(())` is a broken value.
fn parse_accent(value: &str) -> Result<Option<u32>, ()> {
    let value = value.trim();
    if value.is_empty() || value.eq_ignore_ascii_case("none") {
        return Ok(None);
    }
    let digits = if let Some(rest) = value.strip_prefix('#') {
        rest
    } else if let Some(rest) = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
    {
        rest
    } else {
        return Err(());
    };
    if digits.len() != 6 || !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(());
    }
    u32::from_str_radix(digits, 16).map(Some).map_err(|_| ())
}

fn sanitize_value(value: &str) -> String {
    value
        .chars()
        .map(|c| {
            if c == '\n' || c == '\r' || c == '\0' {
                ' '
            } else {
                c
            }
        })
        .collect()
}

fn sanitize_key(key: &str) -> String {
    key.chars()
        .map(|c| {
            if c == '\n' || c == '\r' || c == '=' || c == '#' || c == '\0' {
                '_'
            } else {
                c
            }
        })
        .collect()
}

/// Keep the output within [`MAX_BYTES`], cutting on a line boundary.
fn truncate_to_limit(mut text: String) -> String {
    if text.len() <= MAX_BYTES {
        return text;
    }
    let mut cut = MAX_BYTES;
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    // Prefer the last complete line; if there is none, cut at the boundary.
    if let Some(newline) = text.as_bytes()[..cut]
        .iter()
        .rposition(|&byte| byte == b'\n')
    {
        cut = newline + 1;
    }
    text.truncate(cut);
    text
}
