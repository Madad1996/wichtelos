//! Vendored Game Boy core (mizu-core 1.3.0, MIT), adapted for `no_std`.
//!
//! The public wrapper lives in `crate::api`; this module keeps the original
//! emulation entry points minus all file I/O and save-state code.

use crate::prelude::*;
use core::cell::RefCell;

use crate::cartridge::{Cartridge, CartridgeError};
use crate::cpu::Cpu;
use crate::memory::Bus;

pub use crate::joypad::JoypadButton;
pub use crate::printer::Printer;
pub use crate::serial::SerialDevice;

/// Custom configuration for the emulation inner workings.
#[derive(Debug, Default, Clone, Copy)]
pub struct GameBoyConfig {
    /// Run in DMG (original Game Boy) mode instead of CGB.
    pub is_dmg: bool,
}

impl GameBoyConfig {
    /// Size of the boot ROM expected by this mode (not loaded by rkos).
    pub fn boot_rom_len(&self) -> usize {
        if self.is_dmg {
            0x100
        } else {
            0x900
        }
    }
}

/// The emulator: CPU plus memory bus (PPU, timer, joypad, APU, cartridge).
pub struct GameBoy {
    cpu: Cpu,
    bus: Bus,
}

impl GameBoy {
    /// Build a DMG-mode emulator directly from ROM bytes (no boot ROM).
    pub fn new(rom: Vec<u8>) -> Result<Self, CartridgeError> {
        Self::new_with_config(rom, GameBoyConfig { is_dmg: true })
    }

    /// Build an emulator with an explicit configuration.
    pub fn new_with_config(rom: Vec<u8>, config: GameBoyConfig) -> Result<Self, CartridgeError> {
        let cartridge = Cartridge::from_bytes(rom)?;
        let is_color = cartridge.is_cartridge_color() && !config.is_dmg;
        let bus = Bus::new_without_boot_rom(cartridge, config);
        let cpu = Cpu::new_without_boot_rom(config, is_color);
        Ok(Self { cpu, bus })
    }

    /// Clock one PPU frame (70224 T-cycles) or until the CPU reports an
    /// illegal instruction.
    pub fn clock_for_frame(&mut self) {
        const PPU_CYCLES_PER_FRAME: u32 = 456 * 154;
        // Hard budget: a frame must never block the desktop even if the CPU
        // enters a state that reports no PPU progress.
        const MAX_STEPS_PER_FRAME: u32 = 200_000;
        let mut cycles = 0u32;
        let mut steps = 0u32;
        while cycles < PPU_CYCLES_PER_FRAME && steps < MAX_STEPS_PER_FRAME {
            steps += 1;
            match self.cpu.next_instruction(&mut self.bus) {
                Ok(_) => {}
                Err(_) => break,
            }
            cycles = cycles.saturating_add(self.bus.elapsed_ppu_cycles());
        }
    }

    /// Game title from the cartridge header.
    pub fn game_title(&self) -> &str {
        self.bus.cartridge().game_title()
    }

    /// Human-readable mapper name.
    pub fn mapper_name(&self) -> &'static str {
        self.bus.cartridge().cartridge_type_name()
    }

    /// RGB888 pixel buffer, 160x144x3 bytes.
    pub fn screen_buffer(&self) -> &[u8] {
        self.bus.screen_buffer()
    }

    /// Copy buffered APU PCM (48 kHz, stereo, interleaved `i16`) into `out`.
    pub fn take_pcm(&mut self, out: &mut [i16]) -> usize {
        self.bus.take_pcm(out)
    }

    /// Number of buffered PCM values (interleaved stereo).
    pub fn pcm_available(&self) -> usize {
        self.bus.pcm_available()
    }

    /// Stereo frames dropped because the PCM ring was full.
    pub fn pcm_dropped(&self) -> u64 {
        self.bus.pcm_dropped()
    }

    /// Write an APU register (`0xFF10..=0xFF3F`); for tests and diagnostics.
    pub fn write_audio_register(&mut self, addr: u16, value: u8) {
        self.bus.write_audio_register(addr, value);
    }

    /// Read an APU register (`0xFF10..=0xFF3F`).
    pub fn read_audio_register(&mut self, addr: u16) -> u8 {
        self.bus.read_audio_register(addr)
    }

    /// Press a joypad button.
    pub fn press_joypad(&mut self, button: JoypadButton) {
        self.bus.press_joypad(button);
    }

    /// Release a joypad button.
    pub fn release_joypad(&mut self, button: JoypadButton) {
        self.bus.release_joypad(button);
    }

    /// Connect a serial device (used for test-ROM output).
    pub fn connect_device(&mut self, device: Rc<RefCell<dyn SerialDevice>>) {
        self.bus.connect_device(device);
    }

    /// Disconnect the serial device.
    pub fn disconnect_device(&mut self) {
        self.bus.disconnect_device();
    }

    /// Byte completed by the last serial transfer (test-ROM output).
    pub fn take_serial_output(&mut self) -> Option<u8> {
        self.bus.take_serial_output()
    }
}

#[cfg(test)]
mod rkos_size_tests {
    use super::*;
    use std::println;

    #[test]
    fn core_struct_sizes() {
        println!(
            "GameBoy={} Bus={} Cpu={} Ppu={} Apu={} Cartridge={}",
            core::mem::size_of::<GameBoy>(),
            core::mem::size_of::<Bus>(),
            core::mem::size_of::<Cpu>(),
            core::mem::size_of::<crate::ppu::Ppu>(),
            core::mem::size_of::<crate::apu::Apu>(),
            core::mem::size_of::<Cartridge>(),
        );
        assert!(core::mem::size_of::<GameBoy>() < 64 * 1024);
    }
}
