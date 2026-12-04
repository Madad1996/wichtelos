//! Game Boy desktop app for rkos.
//!
//! The app owns a [`rkos_gb::GameBoy`] (DMG mode with a 48 kHz stereo APU),
//! draws its 160x144 RGB frame scaled with nearest-neighbour into the client
//! rect and maps the keyboard to the eight joypad buttons. The framework
//! process drains the APU PCM once per frame and forwards it to `/dev/snd`.
//!
//! # ROM source
//!
//! App images have no filesystem access. The kernel reads the first `.gb`
//! under `/roms` from the initramfs and hands the bytes over through the ABI v2
//! `set_data` hook; [`GbApp`] copies them and starts the emulator. Without a
//! ROM the app shows a hint window instead of failing.
#![cfg_attr(not(test), no_std)]
#![allow(clippy::cast_possible_truncation)]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use rkos_de::app::{App, Canvas, KeyOutcome, Rect};
use rkos_de::theme::Palette;
use rkos_gb::{Buttons, GameBoy, SCREEN_HEIGHT, SCREEN_WIDTH};
use rkos_gfx::{Color, Framebuffer};
use rkos_terminal::Key;

const PAD: i32 = 8;
const HEADER_H: i32 = 22;
const FOOTER_H: i32 = 22;
const MAX_SCALE: i32 = 4;
/// Largest accepted ROM image.
///
/// The app links the framework's 16 MiB heap (`heap-16m`); a ROM plus the core
/// state (PPU/WRAM/ROM RAM) has to fit there. The bump allocator never frees,
/// so every ROM switch keeps the old image around.
pub const MAX_ROM_BYTES: usize = 4 * 1024 * 1024;

/// ROM directories in search order.
///
/// The writable FAT data disk (`/disk`) is the primary location since the
/// system package stopped shipping ROMs; `/roms` stays as a fallback for
/// older images and for ROMs that still arrive through the package/initramfs.
pub const ROM_DIRS: [&str; 2] = ["/disk/roms", "/roms"];

/// Pick the directory the ROM picker opens on.
///
/// A remembered directory wins only while it still contains a ROM (a stale
/// `gb_dir` like `/` would otherwise hide the real ROMs).  Otherwise the
/// first entry of [`ROM_DIRS`] with a ROM is used, and the primary directory
/// is returned when none exists.
pub fn pick_rom_dir<F>(remembered: Option<&str>, mut has_rom: F) -> String
where
    F: FnMut(&str) -> bool,
{
    if let Some(dir) = remembered {
        if !dir.is_empty() && has_rom(dir) {
            return String::from(dir);
        }
    }
    for dir in ROM_DIRS {
        if has_rom(dir) {
            return String::from(dir);
        }
    }
    String::from(ROM_DIRS[0])
}

/// Message shown when neither `/disk/roms` nor `/roms` contains a ROM.
pub fn missing_roms_message() -> String {
    format!("keine ROMs in {} oder {}", ROM_DIRS[0], ROM_DIRS[1])
}

/// Whether `name` is a `.gb`/`.gbc` ROM, ignoring case.
///
/// FAT32 8.3-only entries come back uppercase from the kernel (`TOBU.GB`),
/// while long file names keep their case (`pokemon-blau-de.gb`); the picker
/// has to accept both.
pub fn is_rom_name(name: &str) -> bool {
    let len = name.len();
    (len >= 3
        && name
            .get(len - 3..)
            .is_some_and(|ext| ext.eq_ignore_ascii_case(".gb")))
        || (len >= 4
            && name
                .get(len - 4..)
                .is_some_and(|ext| ext.eq_ignore_ascii_case(".gbc")))
}

/// ROM entries of a directory listing.
///
/// Input is `(name, is_dir)`; the result keeps the names of non-directories
/// whose extension is `.gb`/`.gbc` (case-insensitive), in listing order.
pub fn rom_names<'a, I>(entries: I) -> Vec<&'a str>
where
    I: IntoIterator<Item = (&'a str, bool)>,
{
    entries
        .into_iter()
        .filter(|(name, is_dir)| !is_dir && is_rom_name(name))
        .map(|(name, _)| name)
        .collect()
}

/// Frames a key press stays held (key events are press-only in the ABI).
const HOLD_FRAMES: u8 = 6;

const BTN_UP: usize = 0;
const BTN_DOWN: usize = 1;
const BTN_LEFT: usize = 2;
const BTN_RIGHT: usize = 3;
const BTN_A: usize = 4;
const BTN_B: usize = 5;
const BTN_START: usize = 6;
const BTN_SELECT: usize = 7;
const BUTTON_COUNT: usize = 8;

/// Game Boy window application.
pub struct GbApp {
    gameboy: Option<GameBoy>,
    title: String,
    error: Option<String>,
    source: &'static str,
    paused: bool,
    holds: [u8; BUTTON_COUNT],
    frame: Vec<u8>,
    frame_count: u64,
}

impl GbApp {
    /// Create the app without a ROM; the kernel supplies one via `set_data`.
    pub fn new() -> Self {
        Self {
            gameboy: None,
            title: String::from("GameBoy"),
            error: Some(String::from("keine ROM unter /roms")),
            source: "none",
            paused: false,
            holds: [0; BUTTON_COUNT],
            frame: vec![0; SCREEN_WIDTH * SCREEN_HEIGHT * 3],
            frame_count: 0,
        }
    }

    /// Create the app from arbitrary ROM bytes (tests, embedded fallback).
    pub fn with_rom(rom: Vec<u8>, source: &'static str) -> Self {
        let mut app = Self::new();
        app.load_rom(rom, source);
        app
    }

    /// Replace the running ROM (e.g. `/roms/tobu.gb` from the initramfs).
    ///
    /// Returns `false` (and keeps the app usable, showing the error) when the
    /// image is invalid.
    pub fn load_rom(&mut self, rom: Vec<u8>, source: &'static str) -> bool {
        self.source = source;
        if rom.is_empty() {
            self.gameboy = None;
            self.error = Some(String::from("keine ROM unter /roms"));
            self.title = String::from("GameBoy (kein ROM)");
            return false;
        }
        if rom.len() > MAX_ROM_BYTES {
            self.gameboy = None;
            self.error = Some(format!(
                "ROM zu gross ({} KiB, max {} KiB)",
                rom.len() / 1024,
                MAX_ROM_BYTES / 1024
            ));
            self.title = String::from("GameBoy (ROM zu gross)");
            return false;
        }
        match GameBoy::new(rom) {
            Ok(gameboy) => {
                self.title = format!("GameBoy: {}", gameboy.title());
                self.gameboy = Some(gameboy);
                self.error = None;
                self.frame_count = 0;
                self.paused = false;
                self.holds = [0; BUTTON_COUNT];
                true
            }
            Err(error) => {
                self.gameboy = None;
                self.error = Some(String::from(error.as_str()));
                self.title = String::from("GameBoy (kein ROM)");
                false
            }
        }
    }

    /// Whether a valid ROM is running.
    pub fn is_loaded(&self) -> bool {
        self.gameboy.is_some()
    }

    /// Last error message, if loading failed.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Where the current ROM came from (`embedded`, `/roms/tobu.gb`, ...).
    pub fn source(&self) -> &'static str {
        self.source
    }

    /// Whether the emulator is paused.
    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Frames advanced so far.
    pub fn frame_count(&self) -> u64 {
        self.frame_count
    }

    /// Last byte written over the serial link.
    pub fn serial_output(&self) -> Option<u8> {
        self.gameboy.as_ref().and_then(GameBoy::serial_output)
    }

    /// Copy the APU's buffered PCM (interleaved stereo `i16`, 48 kHz) into
    /// `out`; returns the number of `i16` values written.
    ///
    /// Called once per drawn frame by the process; the core ring drops samples
    /// instead of blocking when the consumer falls behind.
    pub fn take_pcm(&mut self, out: &mut [i16]) -> usize {
        self.gameboy
            .as_mut()
            .map_or(0, |gameboy| gameboy.take_pcm(out))
    }

    /// Buffered PCM values waiting for [`take_pcm`](Self::take_pcm).
    pub fn pcm_available(&self) -> usize {
        self.gameboy
            .as_ref()
            .map_or(0, GameBoy::pcm_available)
    }

    /// Stereo frames the core dropped because the PCM ring was full.
    pub fn pcm_dropped(&self) -> u64 {
        self.gameboy.as_ref().map_or(0, GameBoy::pcm_dropped)
    }

    fn press(&mut self, index: usize) {
        if index < BUTTON_COUNT {
            self.holds[index] = HOLD_FRAMES;
        }
    }

    fn current_buttons(&self) -> Buttons {
        let mut buttons = Buttons::RELEASED;
        buttons.up = self.holds[BTN_UP] > 0;
        buttons.down = self.holds[BTN_DOWN] > 0;
        buttons.left = self.holds[BTN_LEFT] > 0;
        buttons.right = self.holds[BTN_RIGHT] > 0;
        buttons.a = self.holds[BTN_A] > 0;
        buttons.b = self.holds[BTN_B] > 0;
        buttons.start = self.holds[BTN_START] > 0;
        buttons.select = self.holds[BTN_SELECT] > 0;
        buttons
    }

    fn apply_buttons(&mut self) {
        let buttons = self.current_buttons();
        if let Some(gameboy) = self.gameboy.as_mut() {
            gameboy.set_buttons(buttons);
        }
    }

    fn tick_holds(&mut self) {
        for hold in self.holds.iter_mut() {
            *hold = hold.saturating_sub(1);
        }
        self.apply_buttons();
    }

    fn advance_frame(&mut self) {
        if let Some(gameboy) = self.gameboy.as_mut() {
            let frame = gameboy.run_frame();
            self.frame.clear();
            self.frame.extend_from_slice(frame);
        }
        self.frame_count = self.frame_count.wrapping_add(1);
        self.tick_holds();
    }

    fn draw_message(&self, canvas: &mut Canvas<'_>, palette: &Palette) {
        canvas.text(
            PAD,
            PAD + HEADER_H,
            "Kein Game-Boy-ROM geladen.",
            palette.warn,
        );
        canvas.text(
            PAD,
            PAD + HEADER_H + 20,
            "Erwartet: /roms/tobu.gb (DMG, MBC1/ROM-only).",
            palette.text_dim,
        );
        if let Some(error) = self.error.as_deref() {
            canvas.text(PAD, PAD + HEADER_H + 40, error, palette.text_dim);
        }
        canvas.text(
            PAD,
            PAD + HEADER_H + 68,
            "ROM ins Initramfs unter /roms/ legen und Fenster neu oeffnen.",
            palette.text_dim,
        );
    }

    fn draw_frame(&mut self, canvas: &mut Canvas<'_>, palette: &Palette) {
        let width = canvas.width();
        let height = canvas.height();
        let avail_w = (width - 2 * PAD).max(0);
        let avail_h = (height - 2 * PAD - HEADER_H - FOOTER_H).max(0);
        let scale = (avail_w / SCREEN_WIDTH as i32)
            .min(avail_h / SCREEN_HEIGHT as i32)
            .clamp(1, MAX_SCALE);
        let img_w = SCREEN_WIDTH as i32 * scale;
        let img_h = SCREEN_HEIGHT as i32 * scale;
        let x = ((width - img_w) / 2).max(0);
        let y = PAD + HEADER_H;

        let frame = core::mem::take(&mut self.frame);
        for sy in 0..SCREEN_HEIGHT {
            let row = &frame[sy * SCREEN_WIDTH * 3..(sy + 1) * SCREEN_WIDTH * 3];
            let mut sx = 0usize;
            while sx < SCREEN_WIDTH {
                let srgb = &row[sx * 3..sx * 3 + 3];
                let mut run = 1usize;
                while sx + run < SCREEN_WIDTH {
                    let other = &row[(sx + run) * 3..(sx + run) * 3 + 3];
                    if other != srgb {
                        break;
                    }
                    run += 1;
                }
                let color = Color::rgb(srgb[0], srgb[1], srgb[2]);
                canvas.fill(
                    x + sx as i32 * scale,
                    y + sy as i32 * scale,
                    run as i32 * scale,
                    scale,
                    color,
                );
                sx += run;
            }
        }
        self.frame = frame;

        canvas.border(x - 2, y - 2, img_w + 4, img_h + 4, palette.border);

        // Header with title, mapper and pause marker.
        canvas.text(
            PAD,
            PAD,
            &format!(
                "{}  [{}]",
                self.title,
                self.gameboy.as_ref().map_or("?", GameBoy::mapper)
            ),
            palette.accent,
        );
        let status = if self.paused { "PAUSE" } else { "60 Hz" };
        let status_x = width - PAD - status.len() as i32 * 8;
        canvas.text(
            status_x.max(PAD),
            PAD,
            status,
            if self.paused {
                palette.warn
            } else {
                palette.text_dim
            },
        );

        // Footer with controls and frame counter.
        let footer_y = height - PAD - 16;
        if footer_y > y + img_h {
            canvas.text(
                PAD,
                footer_y,
                "Pfeile  Z=A  X=B  Enter=Start  Bksp=Select  Esc=Pause",
                palette.text_dim,
            );
        }
        let counter = format!("#{}", self.frame_count);
        let counter_x = width - PAD - counter.len() as i32 * 8;
        if counter_x > PAD {
            canvas.text(counter_x, y + img_h + 4, &counter, palette.text_dim);
        }
    }
}

impl Default for GbApp {
    fn default() -> Self {
        Self::new()
    }
}

impl App for GbApp {
    fn title(&self) -> &str {
        &self.title
    }

    fn preferred_size(&self) -> (i32, i32) {
        (520, 520)
    }

    fn draw(&mut self, fb: &mut Framebuffer, rect: Rect, palette: &Palette) {
        let mut canvas = Canvas::new(fb, rect);
        canvas.clear(palette.window);
        if canvas.width() <= 0 || canvas.height() <= 0 {
            return;
        }
        if self.gameboy.is_none() {
            canvas.text(PAD, PAD, "GameBoy", palette.accent);
            self.draw_message(&mut canvas, palette);
            return;
        }
        if !self.paused {
            self.advance_frame();
        }
        self.draw_frame(&mut canvas, palette);
    }

    fn key(&mut self, key: Key) -> KeyOutcome {
        if self.gameboy.is_none() {
            return KeyOutcome::Ignored;
        }
        match key {
            Key::Escape => {
                self.paused = !self.paused;
                KeyOutcome::Handled
            }
            Key::Up => {
                self.press(BTN_UP);
                KeyOutcome::Handled
            }
            Key::Down => {
                self.press(BTN_DOWN);
                KeyOutcome::Handled
            }
            Key::Left => {
                self.press(BTN_LEFT);
                KeyOutcome::Handled
            }
            Key::Right => {
                self.press(BTN_RIGHT);
                KeyOutcome::Handled
            }
            Key::Char('z') | Key::Char('Z') => {
                self.press(BTN_A);
                KeyOutcome::Handled
            }
            Key::Char('x') | Key::Char('X') => {
                self.press(BTN_B);
                KeyOutcome::Handled
            }
            Key::Enter => {
                self.press(BTN_START);
                KeyOutcome::Handled
            }
            Key::Backspace => {
                self.press(BTN_SELECT);
                KeyOutcome::Handled
            }
            // Leave WM shortcuts (Tab, F-keys, Ctrl+D) alone.
            _ => KeyOutcome::Ignored,
        }
    }

    fn resize(&mut self, _width: i32, _height: i32) {}

    fn wants_animation(&self) -> bool {
        self.gameboy.is_some() && !self.paused
    }

    fn set_data(&mut self, data: &[u8]) {
        if !data.is_empty() {
            self.load_rom(data.to_vec(), "initramfs");
        }
    }
}
