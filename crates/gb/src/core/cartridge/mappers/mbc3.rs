use super::{Mapper, MappingResult, ONE_SECOND_MAPPER_CLOCKS};
use crate::prelude::*;

fn system_time_now() -> u64 {
    crate::rtc::now_secs()
}

struct RtcRegister {
    /// A full second is ONE_SECOND_MAPPER_CLOCKS, which is synced to the bus
    sub_second: u32,

    seconds: u8,
    minutes: u8,
    hours: u8,
    days: u16,

    halt: bool,
    day_counter_carry: bool,

    last_latched_time: u64,
    latched: bool,

    current_time_secs: u64,
}

impl Default for RtcRegister {
    fn default() -> Self {
        let system_time = system_time_now();
        Self {
            seconds: 0,
            minutes: 0,
            hours: 0,
            days: 0,
            halt: false,
            day_counter_carry: false,
            last_latched_time: system_time,
            latched: false,

            sub_second: 0,
            current_time_secs: system_time,
        }
    }
}

impl RtcRegister {
    fn read_register(&mut self, index: u8) -> u8 {
        if !self.latched {
            self.update_registers();
        }

        match index {
            0 => self.seconds,
            1 => self.minutes,
            2 => self.hours,
            3 => (self.days & 0xFF) as u8,
            4 => {
                ((self.day_counter_carry as u8) << 7)
                    | ((self.halt as u8) << 6)
                    | ((self.days >> 8) & 1) as u8
            }
            // Unknown RTC register: read back an open bus.
            _ => 0xFF,
        }
    }

    fn write_register(&mut self, index: u8, data: u8) {
        let old_halt = self.halt;

        match index {
            0 => {
                self.seconds = data & 0x3F;
                self.sub_second = 0;
            }
            1 => self.minutes = data & 0x3F,
            2 => self.hours = data & 0x1F,
            3 => {
                self.days &= 0x100;
                self.days |= data as u16;
            }
            4 => {
                self.days &= 0xFF;
                self.days |= ((data & 1) as u16) << 8;
                self.halt = (data >> 6) & 1 == 1;
                self.day_counter_carry = (data >> 7) & 1 == 1;
            }
            // Unknown RTC register: ignore the write.
            _ => {}
        }

        if old_halt && !self.halt {
            self.last_latched_time = self.current_time_secs;
        }
    }

    fn set_latch(&mut self, value: bool) {
        self.latched = value;
        if !self.latched {
            self.update_registers();
        }
    }

    fn update_registers(&mut self) {
        if self.halt {
            return;
        }

        let new_time = self.current_time_secs;

        if let Some(diff) = new_time.checked_sub(self.last_latched_time) {
            if diff != 0 {
                let seconds = diff % 60;
                let minutes = (diff / 60) % 60;
                let hours = (diff / 60 / 60) % 24;
                let days = diff / 60 / 60 / 24;

                self.add_to_registers(seconds as u8, minutes as u8, hours as u8, days);
                self.last_latched_time = new_time;
            }
        } else {
            // error in subtracting time (maybe time changed to the past?)
            self.last_latched_time = new_time;
        }
    }

    fn add_to_registers(&mut self, seconds: u8, mut minutes: u8, mut hours: u8, mut days: u64) {
        self.seconds = (self.seconds + seconds) & 0x3F;
        if self.seconds == 60 {
            minutes += 1;
            self.seconds = 0;
        }

        self.minutes = (self.minutes + minutes) & 0x3F;
        if self.minutes == 60 {
            hours += 1;
            self.minutes = 0;
        }

        self.hours = (self.hours + hours) & 0x1F;
        if self.hours == 24 {
            days += 1;
            self.hours = 0;
        }

        self.days = (self.days as u64).wrapping_add(days) as u16;
        self.day_counter_carry = self.days > 0x1FF;
        self.days &= 0x1FF;
    }

    fn clock_second_part(&mut self) {
        if !self.halt {
            self.sub_second += 1;

            if self.sub_second == ONE_SECOND_MAPPER_CLOCKS {
                self.sub_second = 0;
                self.current_time_secs += 1;
            }
        }
    }
}

#[derive(Default)]
pub struct Mbc3 {
    rom_banks: u16,
    is_2k_ram: bool,
    ram_banks: u8,
    rtc_present: bool,

    /// the bank number to use in the memory [0x4000..=0x7FFF]
    rom_bank_4000: u16,
    ram_bank: u8,

    current_rtc_register: u8,

    rtc_register: RtcRegister,

    ram_block_enable: bool,
    is_reading_ram: bool,
}

impl Mbc3 {
    pub fn new(timer: bool) -> Self {
        Self {
            rtc_present: timer,
            rom_bank_4000: 1,
            ram_block_enable: true,

            ..Self::default()
        }
    }
}

impl Mbc3 {
    fn map_ram(&self, addr: u16) -> MappingResult {
        if self.ram_banks == 0 {
            MappingResult::NotMapped
        } else if self.is_2k_ram {
            MappingResult::Addr(addr as usize & 0x7FF)
        } else {
            let addr = addr & 0x1FFF;
            let bank = self.ram_bank % self.ram_banks;

            MappingResult::Addr(bank as usize * 0x2000 + addr as usize)
        }
    }

    fn rtc_read(&mut self) -> u8 {
        // 0xFF = no RTC register selected (bank register 0xD..=0xF).
        if self.current_rtc_register > 4 {
            return 0xFF;
        }
        self.rtc_register.read_register(self.current_rtc_register)
    }

    fn rtc_write(&mut self, data: u8) {
        if self.current_rtc_register <= 4 {
            self.rtc_register
                .write_register(self.current_rtc_register, data);
        }
    }
}

impl Mapper for Mbc3 {
    fn init(&mut self, rom_banks: u16, ram_size: usize) {
        assert!(rom_banks <= 256);
        self.rom_banks = rom_banks;
        self.ram_banks = (ram_size / 0x2000) as u8;
        self.is_2k_ram = ram_size == 0x800;
    }

    fn map_read_rom0(&self, addr: u16) -> usize {
        addr as usize
    }

    fn map_read_romx(&self, addr: u16) -> usize {
        let addr = addr & 0x3FFF;

        let bank = self.rom_bank_4000 % self.rom_banks;

        bank as usize * 0x4000 + addr as usize
    }

    fn map_ram_read(&mut self, addr: u16) -> MappingResult {
        if self.ram_block_enable {
            if self.is_reading_ram {
                self.map_ram(addr)
            } else if self.rtc_present {
                MappingResult::Value(self.rtc_read())
            } else {
                MappingResult::NotMapped
            }
        } else {
            MappingResult::NotMapped
        }
    }

    fn map_ram_write(&mut self, addr: u16, data: u8) -> MappingResult {
        if self.ram_block_enable {
            if self.is_reading_ram {
                self.map_ram(addr)
            } else {
                if self.rtc_present {
                    self.rtc_write(data);
                }

                MappingResult::NotMapped
            }
        } else {
            MappingResult::NotMapped
        }
    }

    fn write_bank_controller_register(&mut self, addr: u16, data: u8) {
        match addr {
            0x0000..=0x1FFF => self.ram_block_enable = data & 0xF == 0xA,
            0x2000..=0x3FFF => {
                self.rom_bank_4000 = data as u16;
                if self.rom_bank_4000 == 0 {
                    self.rom_bank_4000 = 1;
                }
            }
            0x4000..=0x5FFF => {
                let data = data & 0xF;
                // 0x0..=0x3: RAM bank. 0x8..=0xC: RTC register. The remaining
                // values select nothing on real hardware; reads return 0xFF.
                // The upstream crate asserted here (FIXME), which turned a
                // game writing an unused bank into a process panic.
                match data {
                    0..=3 => {
                        self.is_reading_ram = true;
                        self.ram_bank = data;
                    }
                    0x8..=0xC => {
                        self.is_reading_ram = false;
                        self.current_rtc_register = data - 0x8;
                    }
                    _ => {
                        self.is_reading_ram = false;
                        self.current_rtc_register = 0xFF;
                    }
                }
            }
            0x6000..=0x7FFF => {
                if self.rtc_present {
                    self.rtc_register.set_latch(data & 1 == 1);
                }
            }
            _ => {}
        }
    }

    fn clock(&mut self) {
        self.rtc_register.clock_second_part();
    }
}

#[cfg(test)]
mod rkos_tests {
    use super::*;

    fn mbc3_with_rtc() -> Mbc3 {
        let mut mbc3 = Mbc3::new(true);
        mbc3.init(64, 0x2000);
        mbc3.write_bank_controller_register(0x0000, 0x0A);
        mbc3
    }

    #[test]
    fn unused_bank_register_values_do_not_panic() {
        let mut mbc3 = mbc3_with_rtc();
        // Unused RAM banks 4..=7 and unused RTC registers 0xD..=0xF used to
        // trip the upstream `assert!`, killing the app. They must read 0xFF
        // and ignore writes.
        for value in [0x04, 0x05, 0x06, 0x07, 0x0D, 0x0E, 0x0F] {
            mbc3.write_bank_controller_register(0x4000, value);
            assert!(
                matches!(mbc3.map_ram_read(0xA000), MappingResult::Value(0xFF)),
                "bank register {value:#x}"
            );
            let _ = mbc3.map_ram_write(0xA000, 0x42);
        }
        // Valid RTC registers still work after an invalid selection.
        mbc3.write_bank_controller_register(0x4000, 0x08);
        assert!(matches!(mbc3.map_ram_read(0xA000), MappingResult::Value(_)));
        mbc3.write_bank_controller_register(0x4000, 0x0C);
        assert!(matches!(mbc3.map_ram_read(0xA000), MappingResult::Value(_)));
        let _ = mbc3.map_ram_write(0xA000, 1);
    }
}
