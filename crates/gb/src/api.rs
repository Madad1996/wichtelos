//! Public, dependency-free Game Boy API for rkos.
//!
//! The upstream core renders into an RGB888 buffer and exposes joypad press /
//! release calls. This wrapper adds the small, stable API the desktop app and
//! the host tests use: a plain button state, a per-frame buffer, a frame
//! counter and captured serial output.

use crate::cartridge::CartridgeError;
use crate::emulator::GameBoy as InnerGameBoy;
use crate::joypad::JoypadButton;
use crate::prelude::*;

/// Screen width of a DMG in pixels.
pub const SCREEN_WIDTH: usize = 160;
/// Screen height of a DMG in pixels.
pub const SCREEN_HEIGHT: usize = 144;
/// Bytes per pixel in [`GameBoy::run_frame`]'s buffer (RGB888).
pub const BYTES_PER_PIXEL: usize = 3;

/// Errors when constructing a [`GameBoy`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GbError {
    /// The ROM header or cartridge type is invalid.
    Cartridge(CartridgeError),
}

impl GbError {
    /// Short ASCII description.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Cartridge(error) => error.as_str(),
        }
    }
}

impl core::fmt::Display for GbError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl From<CartridgeError> for GbError {
    fn from(error: CartridgeError) -> Self {
        Self::Cartridge(error)
    }
}

/// Joypad state fed to the emulator.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Buttons {
    pub up: bool,
    pub down: bool,
    pub left: bool,
    pub right: bool,
    pub a: bool,
    pub b: bool,
    pub start: bool,
    pub select: bool,
}

impl Buttons {
    /// All buttons released.
    pub const RELEASED: Self = Self {
        up: false,
        down: false,
        left: false,
        right: false,
        a: false,
        b: false,
        start: false,
        select: false,
    };

    /// No button pressed.
    pub const fn new() -> Self {
        Self::RELEASED
    }

    /// Convert one button to a bit index (stable for tests).
    pub const fn bits(self) -> u8 {
        (self.right as u8)
            | ((self.left as u8) << 1)
            | ((self.up as u8) << 2)
            | ((self.down as u8) << 3)
            | ((self.a as u8) << 4)
            | ((self.b as u8) << 5)
            | ((self.select as u8) << 6)
            | ((self.start as u8) << 7)
    }

    fn apply_to(self, gameboy: &mut InnerGameBoy) {
        let mut set = |pressed: bool, button: JoypadButton| {
            if pressed {
                gameboy.press_joypad(button);
            } else {
                gameboy.release_joypad(button);
            }
        };
        set(self.up, JoypadButton::Up);
        set(self.down, JoypadButton::Down);
        set(self.left, JoypadButton::Left);
        set(self.right, JoypadButton::Right);
        set(self.a, JoypadButton::A);
        set(self.b, JoypadButton::B);
        set(self.start, JoypadButton::Start);
        set(self.select, JoypadButton::Select);
    }
}

/// A running DMG emulator.
pub struct GameBoy {
    inner: InnerGameBoy,
    buttons: Buttons,
    frame_count: u64,
    serial_last: Option<u8>,
    rtc_source: Option<fn() -> u64>,
}

impl GameBoy {
    /// Create a DMG emulator from ROM bytes.
    ///
    /// The header is validated; a malformed or unsupported ROM returns an
    /// error and never panics.
    pub fn new(rom: Vec<u8>) -> Result<Self, GbError> {
        if rom.len() < 0x150 {
            return Err(GbError::Cartridge(CartridgeError::InvalidRomSize(
                rom.len(),
            )));
        }
        let mut inner = InnerGameBoy::new(rom)?;
        let released = Buttons::RELEASED;
        released.apply_to(&mut inner);
        Ok(Self {
            inner,
            buttons: released,
            frame_count: 0,
            serial_last: None,
            rtc_source: None,
        })
    }

    /// Replace the joypad state. Only changed buttons touch the core.
    pub fn set_buttons(&mut self, buttons: Buttons) {
        if buttons == self.buttons {
            return;
        }
        let old = self.buttons;
        let mut set = |pressed_old: bool, pressed_new: bool, button: JoypadButton| {
            if pressed_old != pressed_new {
                if pressed_new {
                    self.inner.press_joypad(button);
                } else {
                    self.inner.release_joypad(button);
                }
            }
        };
        set(old.up, buttons.up, JoypadButton::Up);
        set(old.down, buttons.down, JoypadButton::Down);
        set(old.left, buttons.left, JoypadButton::Left);
        set(old.right, buttons.right, JoypadButton::Right);
        set(old.a, buttons.a, JoypadButton::A);
        set(old.b, buttons.b, JoypadButton::B);
        set(old.start, buttons.start, JoypadButton::Start);
        set(old.select, buttons.select, JoypadButton::Select);
        self.buttons = buttons;
    }

    /// Current joypad state.
    pub fn buttons(&self) -> Buttons {
        self.buttons
    }

    /// Clock exactly one frame and return its RGB888 buffer (160x144x3).
    ///
    /// The returned slice is valid until the next call. The same ROM with the
    /// same button sequence produces byte-identical frames.
    pub fn run_frame(&mut self) -> &[u8] {
        if let Some(source) = self.rtc_source {
            crate::rtc::set_ms(source());
        }
        self.buttons.apply_to(&mut self.inner);
        self.inner.clock_for_frame();
        self.frame_count = self.frame_count.wrapping_add(1);
        if let Some(byte) = self.inner.take_serial_output() {
            self.serial_last = Some(byte);
        }
        // The PPU's own buffer is valid until the next `run_frame` call.
        self.inner.screen_buffer()
    }

    /// Number of frames clocked so far.
    pub fn frame_count(&self) -> u64 {
        self.frame_count
    }

    /// Last byte completed on the serial link (test-ROM output).
    pub fn serial_output(&self) -> Option<u8> {
        self.serial_last
    }

    /// Copy buffered APU PCM into `out`: interleaved stereo `i16` at 48 kHz.
    ///
    /// Returns the number of `i16` values written (always even). The buffer is
    /// drained by the caller once per emulated frame; unread samples stay in
    /// the APU's 8 KiB ring and are dropped only when it overflows.
    pub fn take_pcm(&mut self, out: &mut [i16]) -> usize {
        self.inner.take_pcm(out)
    }

    /// Number of buffered PCM values (interleaved stereo).
    pub fn pcm_available(&self) -> usize {
        self.inner.pcm_available()
    }

    /// Stereo frames dropped because the caller did not drain fast enough.
    pub fn pcm_dropped(&self) -> u64 {
        self.inner.pcm_dropped()
    }

    /// Write an APU register (`0xFF10..=0xFF3F`).
    pub fn write_audio_register(&mut self, addr: u16, value: u8) {
        self.inner.write_audio_register(addr, value);
    }

    /// Read an APU register (`0xFF10..=0xFF3F`).
    pub fn read_audio_register(&mut self, addr: u16) -> u8 {
        self.inner.read_audio_register(addr)
    }

    /// Install a millisecond clock used by MBC3 RTC registers.
    pub fn set_rtc_ms(&mut self, source: fn() -> u64) {
        self.rtc_source = Some(source);
    }

    /// Game title from the cartridge header.
    pub fn title(&self) -> &str {
        self.inner.game_title()
    }

    /// Mapper name (`ROM-only`, `MBC1`, ...).
    pub fn mapper(&self) -> &'static str {
        self.inner.mapper_name()
    }

    /// Dimensions of the frame buffer.
    pub const fn screen_size(&self) -> (usize, usize) {
        (SCREEN_WIDTH, SCREEN_HEIGHT)
    }
}
