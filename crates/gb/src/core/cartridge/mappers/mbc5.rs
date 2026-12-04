use super::{Mapper, MappingResult};
use crate::prelude::*;

#[derive(Default)]
pub struct Mbc5 {
    rom_banks: u16,
    is_2k_ram: bool,
    ram_banks: u8,

    ram_enable: bool,
    ram_bank: u8,
    rom_bank: u16,

    // TODO: use this idk how
    _rumble: bool,
}

impl Mbc5 {
    pub fn new(rumble: bool) -> Self {
        Self {
            _rumble: rumble,
            rom_bank: 1,
            ..Self::default()
        }
    }
}

impl Mapper for Mbc5 {
    fn init(&mut self, rom_banks: u16, ram_size: usize) {
        assert!(rom_banks <= 512);
        self.rom_banks = rom_banks;
        self.ram_banks = (ram_size / 0x2000) as u8;
        self.is_2k_ram = ram_size == 0x800;
    }

    fn map_read_rom0(&self, addr: u16) -> usize {
        addr as usize
    }

    fn map_read_romx(&self, addr: u16) -> usize {
        let addr = addr & 0x3FFF;

        let bank = self.rom_bank % self.rom_banks;

        bank as usize * 0x4000 + addr as usize
    }

    fn map_ram_read(&mut self, addr: u16) -> MappingResult {
        if !self.ram_enable {
            return MappingResult::NotMapped;
        }

        if self.is_2k_ram {
            MappingResult::Addr(addr as usize & 0x7FF)
        } else if self.ram_banks == 0 {
            MappingResult::NotMapped
        } else {
            let addr = addr & 0x1FFF;
            let bank = self.ram_bank % self.ram_banks;
            MappingResult::Addr(bank as usize * 0x2000 + addr as usize)
        }
    }

    fn map_ram_write(&mut self, addr: u16, _data: u8) -> MappingResult {
        self.map_ram_read(addr)
    }

    fn write_bank_controller_register(&mut self, addr: u16, data: u8) {
        match addr {
            0x0000..=0x1FFF => self.ram_enable = data == 0xA,
            0x2000..=0x2FFF => {
                self.rom_bank &= 0x100;
                self.rom_bank |= data as u16;
            }
            0x3000..=0x3FFF => {
                self.rom_bank &= 0xFF;
                self.rom_bank |= ((data & 1) as u16) << 8;
            }
            0x4000..=0x5FFF => {
                self.ram_bank = data & 0xF;
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod rkos_tests {
    use super::*;

    #[test]
    fn one_mib_rom_is_split_into_64_banks() {
        let mut mbc5 = Mbc5::new(false);
        mbc5.init(64, 0x8000);

        mbc5.write_bank_controller_register(0x2000, 32);
        assert_eq!(mbc5.map_read_romx(0x4000), 32 * 0x4000);
        assert_eq!(mbc5.map_read_romx(0x7FFF), 32 * 0x4000 + 0x3FFF);

        // 9-bit banks wrap inside the ROM (0xFF & 0x1FF = 255 -> 63).
        mbc5.write_bank_controller_register(0x2000, 0xFF);
        assert_eq!(mbc5.map_read_romx(0x4000), 63 * 0x4000);
        assert_eq!(mbc5.map_read_romx(0x7FFF), 64 * 0x4000 - 1);

        // RAM bank 2 maps the third 8 KiB RAM bank.
        mbc5.write_bank_controller_register(0x0000, 0x0A);
        mbc5.write_bank_controller_register(0x4000, 2);
        assert!(
            matches!(mbc5.map_ram_read(0xA000), MappingResult::Addr(addr) if addr == 2 * 0x2000)
        );
    }
}
