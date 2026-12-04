//! Settings app for rkos: theme, accent, clock and timezone.
//!
//! The app reads and writes `/disk/rkos/settings.conf` through the same
//! `MountFs` table the terminal uses (ABI v2 payload). It contains no FAT
//! code of its own. The kernel watches the file and applies theme/timezone
//! changes; no ABI call is needed after saving.

#![cfg_attr(not(test), no_std)]
#![allow(clippy::cast_possible_truncation)]

extern crate alloc;

pub mod config;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use rkos_config::{Settings, WobbleStrength, ETC_PATH, WALLPAPER_NONE};
use rkos_de::app::{App, Canvas, KeyOutcome, Rect};
use rkos_de::theme::Palette;
use rkos_gfx::{Color, Framebuffer};
use rkos_surface_client::SurfaceBuffer;
use rkos_terminal::mount::{find_mount, Mount};
use rkos_terminal::Key;

use config::{parse_settings, SettingsExt, SETTINGS_PATH};

/// Magic of the kernel's ABI v2 mount payload (same as `apps/terminal`).
const MOUNT_PAYLOAD_MAGIC: u64 = 0x524B_4F53_4D4E_5431; // "RKOSMNT1"

const PAD: i32 = 16;
const HEADER_H: i32 = 36;
const ROW_H: i32 = 28;
const ROW_COUNT: usize = 11;

const ROW_THEME: usize = 0;
const ROW_WALLPAPER: usize = 1;
const ROW_ACCENT: usize = 2;
const ROW_CLOCK: usize = 3;
const ROW_SECONDS: usize = 4;
const ROW_TIMEZONE: usize = 5;
const ROW_DATE: usize = 6;
const ROW_DISPLAY: usize = 7;
const ROW_WOBBLE: usize = 8;
const ROW_VOLUME: usize = 9;
const ROW_SAVE: usize = 10;

const LABELS: [&str; ROW_COUNT] = [
    "Design",
    "Hintergrund",
    "Akzentfarbe",
    "Uhrzeit",
    "Sekunden",
    "Zeitzone",
    "Datum",
    "Anzeige",
    "Wackeln",
    "Lautstaerke",
    "Speichern",
];

/// Directories scanned for selectable wallpaper images (in this order).
pub const WALLPAPER_DIRS: [&str; 2] = ["/disk/wallpapers", "/etc/wallpapers"];

/// One row of the wallpaper picker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WallpaperChoice {
    /// File name shown in the settings row (`Kein` for [`WALLPAPER_NONE`]).
    pub label: String,
    /// Value persisted as `wallpaper=...`.
    pub value: String,
}

/// Whether `name` has a supported image extension.
pub fn is_image_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower.ends_with(".png") || lower.ends_with(".jpg") || lower.ends_with(".jpeg")
}

/// Last path component, for labels.
pub fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Build the picker: `Kein`, then every image in [`WALLPAPER_DIRS`], then the
/// currently configured path when it is not in those directories.
pub fn wallpaper_choices(mounts: &'static [Mount], current: &str) -> Vec<WallpaperChoice> {
    let mut choices: Vec<WallpaperChoice> = Vec::new();
    choices.push(WallpaperChoice {
        label: String::from("Kein"),
        value: String::from(WALLPAPER_NONE),
    });
    for dir in WALLPAPER_DIRS {
        let Some(mount) = find_mount(mounts, dir) else {
            continue;
        };
        let mut names = mount.fs.list(dir);
        names.sort();
        for name in names {
            if name.starts_with('.') || !is_image_name(&name) {
                continue;
            }
            let value = format!("{dir}/{name}");
            if choices.iter().any(|choice| choice.value == value) {
                continue;
            }
            choices.push(WallpaperChoice {
                label: name.clone(),
                value,
            });
        }
    }
    if current != WALLPAPER_NONE
        && !choices.iter().any(|choice| choice.value == current)
        && !current.is_empty()
    {
        choices.push(WallpaperChoice {
            label: String::from(file_name(current)),
            value: String::from(current),
        });
    }
    choices
}

/// Settings window application.
pub struct SettingsApp {
    config: Settings,
    selected: usize,
    mounts: &'static [Mount],
    /// Selectable wallpapers (refreshed with the config/mount table).
    wallpapers: Vec<WallpaperChoice>,
    status: Option<String>,
    status_ok: bool,
}

impl SettingsApp {
    /// Create the app without a mount table; the kernel hands one over with
    /// [`App::set_data`]. Defaults are shown until then.
    pub fn new() -> Self {
        Self {
            config: Settings::default(),
            selected: 0,
            mounts: &[],
            wallpapers: wallpaper_choices(&[], WALLPAPER_NONE),
            status: Some(String::from("Kein /disk gemountet - Defaults aktiv")),
            status_ok: false,
        }
    }

    /// Create the app over an existing mount table (kernel fallback/tests) and
    /// load the current config if the file exists.
    pub fn with_mounts(mounts: &'static [Mount]) -> Self {
        let mut app = Self {
            config: Settings::default(),
            selected: 0,
            mounts,
            wallpapers: wallpaper_choices(mounts, WALLPAPER_NONE),
            status: None,
            status_ok: true,
        };
        app.reload();
        app
    }

    /// Current configuration (for tests and kernel diagnostics).
    pub fn config(&self) -> &Settings {
        &self.config
    }

    /// Adopt settings loaded by the framework.
    pub fn set_config(&mut self, settings: Settings) {
        self.config = settings;
        self.refresh_wallpapers();
        self.status = None;
        self.status_ok = true;
    }

    /// Selectable wallpapers in cycle order.
    pub fn wallpapers(&self) -> &[WallpaperChoice] {
        &self.wallpapers
    }

    /// Re-scan [`WALLPAPER_DIRS`] (files added/removed while the app runs).
    pub fn refresh_wallpapers(&mut self) {
        self.wallpapers = wallpaper_choices(self.mounts, &self.config.wallpaper);
    }

    /// Status line text, if any.
    pub fn status(&self) -> Option<&str> {
        self.status.as_deref()
    }

    /// Whether the status describes a success.
    /// Update the status line (used by the process wrapper after a fallback save).
    pub fn set_status(&mut self, ok: bool, message: alloc::string::String) {
        self.status = Some(message);
        self.status_ok = ok;
    }

    pub fn status_ok(&self) -> bool {
        self.status_ok
    }

    /// Currently selected row (`0..ROW_COUNT`).
    pub fn selected_row(&self) -> usize {
        self.selected
    }

    /// Reload the config from the mounted `/disk`.
    pub fn reload(&mut self) {
        let Some(mount) = find_mount(self.mounts, "/disk") else {
            self.config = Settings::default();
            self.refresh_wallpapers();
            self.status = Some(String::from("Kein /disk gemountet - Defaults aktiv"));
            self.status_ok = false;
            return;
        };
        match mount.fs.read(SETTINGS_PATH) {
            Some(bytes) => match core::str::from_utf8(&bytes) {
                Ok(text) => {
                    self.config = parse_settings(text);
                    self.status = Some(String::from("Konfiguration geladen von /disk"));
                    self.status_ok = true;
                }
                Err(_) => {
                    self.status = Some(String::from("Fehler: settings.conf ist kein UTF-8"));
                    self.status_ok = false;
                }
            },
            None => {
                self.config = Settings::default();
                self.status = Some(String::from("Defaults aktiv (keine Config)"));
                self.status_ok = true;
            }
        }
        self.refresh_wallpapers();
    }

    /// Write the config to `/disk/rkos/settings.conf`, falling back to
    /// `/tmp/rkos/settings.conf` (session) and the writable overlay
    /// `/etc/rkos/settings.conf` when no data disk is mounted or writable.
    ///
    /// The shipped, read-only fallback that the DE reads when no saved config
    /// exists is `/etc/rkos/settings.default.conf`; it is never written here.
    /// The DE polls the same precedence, so every location applies live; only
    /// `/disk` survives a reboot.
    pub fn save(&mut self) -> bool {
        const TARGETS: [(&str, &str); 3] = [
            (SETTINGS_PATH, "/disk/rkos"),
            ("/tmp/rkos/settings.conf", "/tmp/rkos"),
            (ETC_PATH, "/etc/rkos"),
        ];
        let text = self.config.persisted_text();
        let mut error = String::from("Fehler: kein /disk gemountet");
        for (path, dir) in TARGETS {
            let Some(mount) = find_mount(self.mounts, path) else {
                continue;
            };
            // The ProcessMount adapter reports "exists" as a generic I/O
            // error, so a failed mkdir is not fatal: the directory may already
            // exist in the package overlay. The write decides.
            if !mount.fs.is_dir(dir) {
                let _ = mount.fs.mkdir(dir);
            }
            match mount.fs.write(path, text.as_bytes()) {
                Ok(()) => {
                    // The write goes through `Sys::write_file`, which closes
                    // the descriptor; the kernel flushes open files on close
                    // (FAT write-back cache), so no app-side flush is needed.
                    self.status = Some(alloc::format!("Gespeichert ({path})"));
                    self.status_ok = true;
                    return true;
                }
                Err(fs_error) => {
                    error = alloc::format!("Fehler: {}", fs_error.as_str());
                }
            }
        }
        self.status = Some(error);
        self.status_ok = false;
        false
    }

    /// Change the value of the selected row. Returns `true` when it changed.
    fn change(&mut self, delta: isize) -> bool {
        if self.selected == ROW_WALLPAPER {
            if !self.cycle_wallpaper(delta) {
                return false;
            }
            // Apply live: the DE polls settings.conf once per second, so the
            // selection is persisted immediately instead of waiting for `S`.
            self.save();
            return true;
        }
        match self.selected {
            ROW_THEME => self.config.cycle_theme(delta),
            ROW_ACCENT => self.config.cycle_accent(delta),
            ROW_CLOCK => self.config.toggle_clock(),
            ROW_SECONDS => self.config.toggle_seconds(),
            ROW_TIMEZONE => self.config.cycle_timezone(delta),
            ROW_DATE => self.config.toggle_date(),
            ROW_DISPLAY => self.config.cycle_display(delta),
            ROW_WOBBLE => {
                let current = WobbleStrength::ALL
                    .iter()
                    .position(|strength| *strength == self.config.wobble)
                    .unwrap_or(WobbleStrength::ALL.len() - 1);
                let next =
                    (current as isize + delta).rem_euclid(WobbleStrength::ALL.len() as isize);
                self.config.wobble = WobbleStrength::ALL[next as usize];
            }
            ROW_VOLUME => {
                let next = (self.config.volume as i32 + delta as i32 * 5).clamp(0, 100);
                self.config.volume = next as u8;
            }
            _ => return false,
        }
        self.status = None;
        true
    }

    /// Adjust the UTC offset of the timezone row by 15-minute steps.
    fn adjust_offset(&mut self, steps: i32) -> bool {
        match self.selected {
            ROW_TIMEZONE => self.config.adjust_offset(steps * 15),
            ROW_VOLUME => {
                self.config.volume =
                    (self.config.volume as i32 + steps * 5).clamp(0, 100) as u8;
            }
            _ => return false,
        }
        self.status = None;
        true
    }

    fn move_selection(&mut self, delta: isize) {
        let next = (self.selected as isize + delta).rem_euclid(ROW_COUNT as isize);
        self.selected = next as usize;
    }

    /// Cycle through the wallpaper list and update `Settings::wallpaper`.
    fn cycle_wallpaper(&mut self, delta: isize) -> bool {
        if self.wallpapers.is_empty() {
            self.refresh_wallpapers();
        }
        let current = self
            .wallpapers
            .iter()
            .position(|choice| choice.value == self.config.wallpaper)
            .unwrap_or(0);
        let length = self.wallpapers.len() as isize;
        let next = (((current as isize + delta) % length) + length) % length;
        let value = self.wallpapers[next as usize].value.clone();
        if value == self.config.wallpaper {
            return false;
        }
        self.config.wallpaper = value;
        self.status = None;
        true
    }

    /// Displayed value of one row (also used by the tests).
    pub fn row_value(&self, row: usize) -> String {
        self.value(row)
    }

    fn value(&self, row: usize) -> String {
        match row {
            ROW_THEME => String::from(self.config.theme_label()),
            ROW_WALLPAPER => {
                if self.config.wallpaper == WALLPAPER_NONE {
                    String::from("Kein")
                } else {
                    String::from(file_name(&self.config.wallpaper))
                }
            }
            ROW_ACCENT => alloc::format!(
                "{} {}",
                self.config.accent_label(),
                self.config.accent_hex()
            ),
            ROW_CLOCK => String::from(if self.config.clock_24h { "24h" } else { "12h" }),
            ROW_SECONDS => String::from(if self.config.show_seconds {
                "an"
            } else {
                "aus"
            }),
            ROW_TIMEZONE => self.config.timezone_display(),
            ROW_DATE => String::from(if self.config.show_date() {
                "an*"
            } else {
                "aus*"
            }),
            ROW_DISPLAY => self.config.display_label(),
            ROW_WOBBLE => String::from(self.config.wobble.label()),
            ROW_VOLUME => alloc::format!("{}%", self.config.volume),
            _ => String::new(),
        }
    }

    fn draw_row(&self, canvas: &mut Canvas<'_>, palette: &Palette, row: usize, y: i32) {
        let width = canvas.width();
        let selected = row == self.selected;
        if selected {
            canvas.fill(
                PAD - 6,
                y - 3,
                (width - 2 * PAD + 12).max(0),
                ROW_H - 2,
                palette.menu,
            );
            canvas.fill(PAD - 6, y - 3, 3, ROW_H - 2, palette.accent);
        }
        canvas.text(
            PAD,
            y,
            LABELS[row],
            if selected {
                palette.text
            } else {
                palette.text_dim
            },
        );
        let value_x = PAD + 140;
        if row == ROW_ACCENT {
            canvas.fill(
                value_x - 22,
                y + 2,
                14,
                14,
                Color::from_rgb32(self.config.accent_color()),
            );
            canvas.border(value_x - 22, y + 2, 14, 14, palette.border);
        }
        canvas.text(value_x, y, &self.value(row), palette.text);
        if selected {
            let right = width - PAD - 12;
            canvas.text(width - PAD - 34, y, "<", palette.accent);
            canvas.text(right, y, ">", palette.accent);
        }
    }

    /// Render into a shared-memory surface (surface protocol; no kernel
    /// framebuffer involved). Keeps the same drawing code as [`App::draw`].
    pub fn render(&mut self, surface: &mut SurfaceBuffer, palette: &Palette) {
        let width = surface.width() as i32;
        let height = surface.height() as i32;
        let Some(mut framebuffer) = surface.framebuffer() else {
            return;
        };
        let mut canvas = Canvas::new(&mut framebuffer, Rect::new(0, 0, width, height));
        canvas.clear(palette.window);
        if width > 0 && height > 0 {
            self.draw_settings(&mut canvas, palette);
        }
    }

    fn draw_settings(&mut self, canvas: &mut Canvas<'_>, palette: &Palette) {
        let width = canvas.width();
        let height = canvas.height();
        canvas.text(PAD, PAD, "Einstellungen", palette.accent);
        let source = if self.mounts.is_empty() {
            "kein /disk"
        } else {
            SETTINGS_PATH
        };
        if width > 360 {
            let x = width - PAD - source.len() as i32 * 8;
            canvas.text(x, PAD + 2, source, palette.text_dim);
        }
        canvas.fill(PAD, HEADER_H, (width - 2 * PAD).max(0), 1, palette.border);

        let rows_y = HEADER_H + 16;
        for row in 0..=ROW_VOLUME {
            self.draw_row(canvas, palette, row, rows_y + row as i32 * ROW_H);
        }

        let save_y = rows_y + ROW_COUNT as i32 * ROW_H;
        canvas.fill(
            PAD,
            save_y - 10,
            (width - 2 * PAD).max(0),
            1,
            palette.border,
        );
        let selected = self.selected == ROW_SAVE;
        let button_w = 180;
        let button_h = 28;
        canvas.fill(
            PAD,
            save_y,
            button_w,
            button_h,
            if selected {
                palette.accent
            } else {
                palette.menu
            },
        );
        canvas.border(PAD, save_y, button_w, button_h, palette.border);
        canvas.text(
            PAD + 16,
            save_y + 6,
            "[ Speichern ]",
            if selected {
                palette.window
            } else {
                palette.text
            },
        );
        if width > 360 {
            canvas.text(PAD + button_w + 16, save_y + 6, "S", palette.text_dim);
        }

        let status_y = save_y + button_h + 14;
        if let Some(status) = self.status.as_deref() {
            let color = if self.status_ok {
                palette.success
            } else {
                palette.warn
            };
            canvas.text(PAD, status_y, status, color);
        }

        let footer_y = height - PAD - 16;
        if footer_y > status_y + 50 {
            canvas.text(
                PAD,
                footer_y - 32,
                "Aufloesung wirkt sofort (ramfb); GOP ist fest.",
                palette.text_dim,
            );
        }
        if footer_y > status_y + 34 {
            canvas.text(
                PAD,
                footer_y - 16,
                "* Datum wird derzeit nur von der App gespeichert (Kernel folgt).",
                palette.text_dim,
            );
        }
        if footer_y > status_y + 18 {
            canvas.text(
                PAD,
                footer_y,
                "Up/Down: Zeile  Left/Right: Wert  Enter: aendern  S: speichern  +/-: 15 min / 5%",
                palette.text_dim,
            );
        }
    }
}

impl Default for SettingsApp {
    fn default() -> Self {
        Self::new()
    }
}

impl App for SettingsApp {
    fn title(&self) -> &str {
        "Einstellungen"
    }

    fn preferred_size(&self) -> (i32, i32) {
        (620, 510)
    }

    fn draw(&mut self, fb: &mut Framebuffer, rect: Rect, palette: &Palette) {
        let mut canvas = Canvas::new(fb, rect);
        canvas.clear(palette.window);
        if canvas.width() <= 0 || canvas.height() <= 0 {
            return;
        }
        self.draw_settings(&mut canvas, palette);
    }

    fn key(&mut self, key: Key) -> KeyOutcome {
        match key {
            Key::Up => {
                self.move_selection(-1);
                KeyOutcome::Handled
            }
            Key::Down => {
                self.move_selection(1);
                KeyOutcome::Handled
            }
            Key::Left => {
                self.change(-1);
                KeyOutcome::Handled
            }
            Key::Right => {
                self.change(1);
                KeyOutcome::Handled
            }
            Key::Enter => {
                if self.selected == ROW_SAVE {
                    self.save();
                } else {
                    self.change(1);
                }
                KeyOutcome::Handled
            }
            Key::Char('s') | Key::Char('S') => {
                self.save();
                KeyOutcome::Handled
            }
            Key::Char('+') => {
                self.adjust_offset(1);
                KeyOutcome::Handled
            }
            Key::Char('-') => {
                self.adjust_offset(-1);
                KeyOutcome::Handled
            }
            // Leave WM shortcuts (Tab, F-keys, Ctrl+D) alone.
            _ => KeyOutcome::Ignored,
        }
    }

    fn resize(&mut self, _width: i32, _height: i32) {}

    fn set_data(&mut self, data: &[u8]) {
        // ABI v2 mount payload: magic, initramfs ptr/len, mount table ptr/len.
        if data.len() == 40
            && u64::from_le_bytes(data[0..8].try_into().unwrap()) == MOUNT_PAYLOAD_MAGIC
        {
            let mounts_ptr = u64::from_le_bytes(data[24..32].try_into().unwrap());
            let mounts_len = u64::from_le_bytes(data[32..40].try_into().unwrap()) as usize;
            if mounts_ptr != 0 && mounts_len > 0 && mounts_len <= 32 {
                // SAFETY: the kernel's mount table is a `'static` array and the
                // `Mount` layout is shared through `rkos_terminal`.
                self.mounts =
                    unsafe { core::slice::from_raw_parts(mounts_ptr as *const Mount, mounts_len) };
                self.selected = 0;
                self.reload();
            }
        }
    }
}
