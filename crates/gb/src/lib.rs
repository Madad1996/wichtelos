//! `rkos-gb`: a dependency-free Game Boy (DMG) emulator core for rkos.
//!
//! The emulation core is a `no_std` + `alloc` port of `mizu-core` 1.3.0
//! (MIT, <https://github.com/Amjad50/mizu>). File I/O, save states and all
//! external crates were removed; see `THIRD_PARTY.md` for the exact diff.
#![no_std]
#![allow(unused_imports)]
// The vendored core keeps helpers (CGB paths, save-state leftovers) that the
// DMG-only wrapper does not call.
#![allow(dead_code)]

#[macro_use]
extern crate alloc;
#[cfg(test)]
extern crate std;

/// `bitflags` replacement used by the vendored core.
#[macro_use]
pub mod bitflags;
/// Pure cartridge-header parser (ROM detection before loading).
pub mod header;
/// Host-controlled real-time clock for MBC3.
pub mod rtc;

pub(crate) mod prelude {
    pub use alloc::boxed::Box;
    pub use alloc::collections::VecDeque;
    pub use alloc::rc::Rc;
    pub use alloc::string::{String, ToString};
    pub use alloc::vec::Vec;
}

mod core;

// Keep the original `crate::<module>` paths of the vendored core working.
pub(crate) use core::{apu, cartridge, cpu, emulator, joypad, memory, ppu, printer, serial, timer};

mod api;

pub use api::{Buttons, GameBoy, GbError, BYTES_PER_PIXEL, SCREEN_HEIGHT, SCREEN_WIDTH};
pub use cartridge::CartridgeError;
pub use emulator::GameBoyConfig;
pub use header::{Mapper, RomHeader, HEADER_LEN};
pub use joypad::JoypadButton;
pub use serial::SerialDevice;

/// APU output sample rate (48 kHz stereo `i16`).
pub use apu::SAMPLE_RATE as AUDIO_SAMPLE_RATE;
/// Re-export of the (optional) Game Boy printer device.
pub use printer::Printer;
