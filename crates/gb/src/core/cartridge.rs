use crate::prelude::*;
mod error;
mod mappers;

pub use error::CartridgeError;

use mappers::{Mapper, MapperType, MappingResult};

pub(crate) const NINTENDO_LOGO_DATA: &[u8; 48] = &[
    0xce, 0xed, 0x66, 0x66, 0xcc, 0x0d, 0x00, 0x0b, 0x03, 0x73, 0x00, 0x83, 0x00, 0x0c, 0x00, 0x0d,
    0x00, 0x08, 0x11, 0x1f, 0x88, 0x89, 0x00, 0x0e, 0xdc, 0xcc, 0x6e, 0xe6, 0xdd, 0xdd, 0xd9, 0x99,
    0xbb, 0xbb, 0x67, 0x63, 0x6e, 0x0e, 0xec, 0xcc, 0xdd, 0xdc, 0x99, 0x9f, 0xbb, 0xb9, 0x33, 0x3e,
];

#[derive(Debug, PartialEq)]
enum TargetDevice {
    Dmg,
    Color,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct CartridgeType {
    mapper_type: MapperType,
    ram: bool,
    battery: bool,
}

impl CartridgeType {
    fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0 => Some(Self {
                mapper_type: MapperType::NoMapper,
                ram: false,
                battery: false,
            }),
            1 => Some(Self {
                mapper_type: MapperType::Mbc1 { multicart: false },
                ram: false,
                battery: false,
            }),
            2 => Some(Self {
                mapper_type: MapperType::Mbc1 { multicart: false },
                ram: true,
                battery: false,
            }),
            3 => Some(Self {
                mapper_type: MapperType::Mbc1 { multicart: false },
                ram: true,
                battery: true,
            }),
            5 => Some(Self {
                mapper_type: MapperType::Mbc2,
                ram: false,
                battery: false,
            }),
            6 => Some(Self {
                mapper_type: MapperType::Mbc2,
                ram: true,
                battery: true,
            }),
            8 => Some(Self {
                mapper_type: MapperType::NoMapper,
                ram: true,
                battery: false,
            }),
            9 => Some(Self {
                mapper_type: MapperType::NoMapper,
                ram: true,
                battery: true,
            }),
            0xB => Some(Self {
                mapper_type: MapperType::Mmm01,
                ram: false,
                battery: false,
            }),
            0xC => Some(Self {
                mapper_type: MapperType::Mmm01,
                ram: true,
                battery: false,
            }),
            0xD => Some(Self {
                mapper_type: MapperType::Mmm01,
                ram: true,
                battery: true,
            }),
            0xF => Some(Self {
                mapper_type: MapperType::Mbc3 { timer: true },
                ram: false,
                battery: true,
            }),
            0x10 => Some(Self {
                mapper_type: MapperType::Mbc3 { timer: true },
                ram: true,
                battery: true,
            }),
            0x11 => Some(Self {
                mapper_type: MapperType::Mbc3 { timer: false },
                ram: false,
                battery: false,
            }),
            0x12 => Some(Self {
                mapper_type: MapperType::Mbc3 { timer: false },
                ram: true,
                battery: false,
            }),
            0x13 => Some(Self {
                mapper_type: MapperType::Mbc3 { timer: false },
                ram: true,
                battery: true,
            }),
            0x19 => Some(Self {
                mapper_type: MapperType::Mbc5 { rumble: false },
                ram: false,
                battery: false,
            }),
            0x1A => Some(Self {
                mapper_type: MapperType::Mbc5 { rumble: false },
                ram: true,
                battery: false,
            }),
            0x1B => Some(Self {
                mapper_type: MapperType::Mbc5 { rumble: false },
                ram: true,
                battery: true,
            }),
            0x1C => Some(Self {
                mapper_type: MapperType::Mbc5 { rumble: true },
                ram: false,
                battery: false,
            }),
            0x1D => Some(Self {
                mapper_type: MapperType::Mbc5 { rumble: true },
                ram: true,
                battery: false,
            }),
            0x1E => Some(Self {
                mapper_type: MapperType::Mbc5 { rumble: true },
                ram: true,
                battery: true,
            }),
            0x20 => Some(Self {
                mapper_type: MapperType::Mbc6,
                ram: true,
                battery: true,
            }),
            0x22 => Some(Self {
                mapper_type: MapperType::Mbc7,
                ram: true,
                battery: true,
            }),
            _ => None,
        }
    }

    /// Checks if the cartridge is MBC1 multicart and update the `mapper` value
    fn update_mbc1_multicart(&mut self, data: &[u8]) {
        if let MapperType::Mbc1 { ref mut multicart } = self.mapper_type {
            // Must be 8 MegaBits
            if data.len() == 0x100000 {
                for i in 0..=3 {
                    let bank_start = i << 18;

                    if &data[(bank_start + 0x104)..=(bank_start + 0x133)] != NINTENDO_LOGO_DATA {
                        // Not multicart
                        return;
                    }
                }
                // If all checks pass
                *multicart = true;
            }
        }
    }

    fn get_mapper(&self) -> Option<Box<dyn Mapper>> {
        let mapper: Box<dyn Mapper> = match self.mapper_type {
            MapperType::NoMapper => Box::<mappers::NoMapper>::default(),
            MapperType::Mbc1 { multicart } => Box::new(mappers::Mbc1::new(multicart)),
            MapperType::Mbc2 => Box::<mappers::Mbc2>::default(),
            MapperType::Mbc3 { timer } => Box::new(mappers::Mbc3::new(timer)),
            MapperType::Mbc5 { rumble } => Box::new(mappers::Mbc5::new(rumble)),
            _ => return None,
        };

        Some(mapper)
    }

    /// Largest ROM this cartridge type can address, in 16 KiB banks.
    ///
    /// The mappers assert these limits; checking them here turns a malformed
    /// header (e.g. a 1 MiB image claiming to be ROM-only) into a
    /// [`CartridgeError`] instead of a panic.
    fn max_rom_banks(&self) -> u16 {
        match self.mapper_type {
            MapperType::NoMapper => 2,
            MapperType::Mbc1 { .. } => 128,
            MapperType::Mbc2 => 16,
            MapperType::Mbc3 { .. } => 256,
            MapperType::Mbc5 { .. } => 512,
            // Rejected earlier by `get_mapper` (MapperNotImplemented).
            MapperType::Mmm01 | MapperType::Mbc6 | MapperType::Mbc7 => u16::MAX,
        }
    }
}

pub struct Cartridge {
    game_title: String,
    cartridge_type: CartridgeType,
    target_device: TargetDevice,
    mapper: Box<dyn Mapper>,
    rom: Vec<u8>,
    ram: Vec<u8>,
}

impl Cartridge {
    /// Parse a ROM image from memory.
    ///
    /// The file I/O of the upstream crate was removed; the only way to load a
    /// cartridge is from bytes (initramfs, embedded test ROM, ...). The header
    /// is validated before any indexing, so short or malformed images return an
    /// error instead of panicking.
    pub fn from_bytes(mut data: Vec<u8>) -> Result<Self, CartridgeError> {
        if data.len() < 0x150 {
            return Err(CartridgeError::InvalidRomSize(data.len()));
        }
        if &data[0x104..=0x133] != NINTENDO_LOGO_DATA {
            return Err(CartridgeError::InvalidNintendoLogo);
        }

        let game_title = String::from_utf8(
            data[0x134..=0x142]
                .iter()
                .copied()
                .take_while(|e| e != &0)
                .collect::<Vec<u8>>(),
        )
        .map_err(|_| CartridgeError::InvalidGameTitle)?;

        let target_device = if data[0x143] & 0x80 != 0 {
            TargetDevice::Color
        } else {
            TargetDevice::Dmg
        };

        let mut cartridge_type =
            CartridgeType::from_byte(data[0x147]).ok_or(CartridgeError::InvalidCartridgeType)?;
        cartridge_type.update_mbc1_multicart(&data);

        let num_rom_banks = data[0x148];
        if num_rom_banks > 8 {
            return Err(CartridgeError::InvalidRomSizeIndex(num_rom_banks));
        }
        let mut rom_size = 0x8000usize << num_rom_banks;
        if rom_size != data.len() {
            let mut fixed = false;
            if rom_size < data.len() && data.len().is_multiple_of(rom_size) {
                let div = data.len() / rom_size;
                if div.is_power_of_two() && div.ilog2() < 8 {
                    rom_size = data.len();
                    fixed = true;
                }
            }
            if !fixed {
                return Err(CartridgeError::InvalidRomSize(rom_size));
            }
        }

        let ram_size = match data[0x149] {
            0 => 0,
            1 => 0x800,
            2 => 0x2000,
            3 => 0x8000,
            4 => 0x20000,
            5 => 0x10000,
            other => return Err(CartridgeError::InvalidRamSizeIndex(other)),
        };

        if !cartridge_type.ram && ram_size != 0 {
            return Err(CartridgeError::NotNeededRamPresentError);
        }

        let mut checksum = 0u8;
        for &i in data[0x134..=0x14c].iter() {
            checksum = checksum.wrapping_sub(i).wrapping_sub(1);
        }
        if checksum != data[0x14d] {
            return Err(CartridgeError::InvalidChecksum {
                got: checksum,
                expected: data[0x14d],
            });
        }

        // Some ROMs do not follow the size rules; pad to a multiple of the
        // 16 KiB bank size so the mapper can never index past the end.
        if data.len() < 0x8000 {
            data.resize(0x8000, 0);
        }
        if !data.len().is_multiple_of(0x4000) {
            let target = data.len() + (0x4000 - (data.len() % 0x4000));
            data.resize(target, 0);
        }

        let rom_banks = (rom_size / 0x4000) as u16;
        // Validate before `mapper.init` so an oversized image cannot trip the
        // mappers' internal `assert!`s.
        if rom_banks > cartridge_type.max_rom_banks() {
            return Err(CartridgeError::RomTooLargeForMapper);
        }
        let mut mapper =
            cartridge_type
                .get_mapper()
                .ok_or(CartridgeError::MapperNotImplemented(
                    cartridge_type.mapper_type,
                ))?;
        mapper.init(rom_banks, ram_size);

        Ok(Self {
            game_title,
            cartridge_type,
            target_device,
            mapper,
            rom: data,
            ram: vec![0; ram_size],
        })
    }

    /// 0x0000-0x3FFF
    pub fn read_rom0(&self, addr: u16) -> u8 {
        let addr = self.mapper.map_read_rom0(addr);
        self.rom.get(addr).copied().unwrap_or(0xFF)
    }

    /// 0x4000-0x7FFF
    pub fn read_romx(&self, addr: u16) -> u8 {
        let addr = self.mapper.map_read_romx(addr);
        self.rom.get(addr).copied().unwrap_or(0xFF)
    }

    /// 0x0000-0x7FFF
    pub fn write_to_bank_controller(&mut self, addr: u16, data: u8) {
        self.mapper.write_bank_controller_register(addr, data);
    }

    /// 0xA000-0xBFFF
    pub fn read_ram(&mut self, addr: u16) -> u8 {
        match self.mapper.map_ram_read(addr) {
            MappingResult::Addr(addr) => self.ram.get(addr).copied().unwrap_or(0xFF),
            MappingResult::Value(value) => value,
            MappingResult::NotMapped => 0xFF,
        }
    }

    /// 0xA000-0xBFFF
    pub fn write_ram(&mut self, addr: u16, data: u8) {
        match self.mapper.map_ram_write(addr, data) {
            MappingResult::Addr(addr) => {
                if let Some(slot) = self.ram.get_mut(addr) {
                    *slot = data;
                }
            }
            MappingResult::NotMapped | MappingResult::Value(_) => {}
        }
    }

    /// Let the mapper advance its RTC (MBC3).
    pub fn clock_mapper(&mut self) {
        self.mapper.clock();
    }

    pub fn is_cartridge_color(&self) -> bool {
        self.target_device == TargetDevice::Color
    }

    pub fn game_title(&self) -> &str {
        &self.game_title
    }

    #[allow(dead_code)]
    pub fn cartridge_type_name(&self) -> &'static str {
        match self.cartridge_type.mapper_type {
            MapperType::NoMapper => "ROM-only",
            MapperType::Mbc1 { .. } => "MBC1",
            MapperType::Mbc2 => "MBC2",
            MapperType::Mbc3 { .. } => "MBC3",
            MapperType::Mbc5 { .. } => "MBC5",
            _ => "unsupported",
        }
    }
}
