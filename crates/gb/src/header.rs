//! Lightweight Game Boy cartridge-header parser.
//!
//! [`RomHeader::parse`] answers the one question a ROM picker has before it
//! reads a whole file: *is this actually a Game Boy ROM, and what does it
//! call itself?*  It performs the same Nintendo-logo and size checks as
//! [`Cartridge`](crate::cartridge::Cartridge), but without copying the image
//! or touching the mapper.  The parser is a pure function on a byte slice and
//! never panics, so it can be run on untrusted files of any length.
//!
//! The loader keeps its stricter checks (header checksum, RAM/cartridge
//! consistency, mapper support); a file that passes this parser can therefore
//! still fail to load, and callers should surface that error (see the ROM
//! picker in `crates/apps/gb-framework`).

use crate::core::cartridge::NINTENDO_LOGO_DATA;
use crate::prelude::*;

/// Offset of the Nintendo logo in the cartridge header.
const LOGO_START: usize = 0x0104;
/// Offset of the 16-byte title field (0x0134–0x0143).
const TITLE_START: usize = 0x0134;
const TITLE_LEN: usize = 16;
/// Offset of the CGB flag (the last title byte on CGB cartridges).
const CGB_FLAG: usize = 0x0143;
const CART_TYPE: usize = 0x0147;
const ROM_SIZE: usize = 0x0148;
const RAM_SIZE: usize = 0x0149;
/// Shortest possible header (ends at the header checksum).
pub const HEADER_LEN: usize = 0x0150;

/// Mapper families of the cartridge-header type byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mapper {
    /// No bank controller (32 KiB).
    RomOnly,
    Mbc1,
    Mbc2,
    Mbc3,
    Mbc5,
    Mmm01,
    Mbc6,
    Mbc7,
}

impl Mapper {
    /// Cartridge type byte (`0x0147`) to mapper family.
    ///
    /// This covers exactly the types the emulator core knows (the MMM01 /
    /// MBC6 / MBC7 entries parse but are rejected later by the loader).
    pub fn from_cart_type(byte: u8) -> Option<Self> {
        match byte {
            0x00 | 0x08 | 0x09 => Some(Self::RomOnly),
            0x01..=0x03 => Some(Self::Mbc1),
            0x05 | 0x06 => Some(Self::Mbc2),
            0x0B..=0x0D => Some(Self::Mmm01),
            0x0F..=0x13 => Some(Self::Mbc3),
            0x19..=0x1E => Some(Self::Mbc5),
            0x20 => Some(Self::Mbc6),
            0x22 => Some(Self::Mbc7),
            _ => None,
        }
    }

    /// Short display name, matching [`GameBoy::mapper`](crate::GameBoy::mapper).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RomOnly => "ROM-only",
            Self::Mbc1 => "MBC1",
            Self::Mbc2 => "MBC2",
            Self::Mbc3 => "MBC3",
            Self::Mbc5 => "MBC5",
            Self::Mmm01 => "MMM01",
            Self::Mbc6 => "MBC6",
            Self::Mbc7 => "MBC7",
        }
    }
}

impl core::fmt::Display for Mapper {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The parts of a cartridge header the picker and loader need.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RomHeader {
    /// Title from `0x0134..0x0143`, NUL-terminated, printable ASCII.
    pub title: String,
    /// Raw cartridge-type byte at `0x0147`.
    pub cart_type: u8,
    /// Mapper family derived from `cart_type`.
    pub mapper: Mapper,
    /// ROM size declared by `0x0148`, in bytes.
    pub rom_size: usize,
    /// RAM size declared by `0x0149`, in bytes.
    pub ram_size: usize,
    /// CGB flag at `0x0143` (`0x80`/`0xC0` mark a CGB cartridge).
    pub cgb_flag: u8,
}

impl RomHeader {
    /// Parse a complete ROM image.
    ///
    /// Equivalent to [`parse_with_size`](Self::parse_with_size) with
    /// `data.len()` as the file size.
    pub fn parse(data: &[u8]) -> Option<Self> {
        Self::parse_with_size(data, data.len())
    }

    /// Parse a header prefix and check it against the real file size.
    ///
    /// `data` only needs to contain the first [`HEADER_LEN`] bytes; `file_size`
    /// is the size reported by the filesystem.  This lets a picker validate a
    /// large ROM by reading its first 0x150 bytes instead of the whole image.
    pub fn parse_with_size(data: &[u8], file_size: usize) -> Option<Self> {
        if data.len() < HEADER_LEN || file_size < HEADER_LEN {
            return None;
        }
        if &data[LOGO_START..LOGO_START + NINTENDO_LOGO_DATA.len()] != NINTENDO_LOGO_DATA {
            return None;
        }

        let cgb_flag = data[CGB_FLAG];
        let mapper = Mapper::from_cart_type(data[CART_TYPE])?;
        let rom_size = rom_size_bytes(data[ROM_SIZE])?;
        let ram_size = ram_size_bytes(data[RAM_SIZE])?;
        if !size_is_compatible(rom_size, file_size) {
            return None;
        }

        Some(Self {
            title: parse_title(data, cgb_flag),
            cart_type: data[CART_TYPE],
            mapper,
            rom_size,
            ram_size,
            cgb_flag,
        })
    }

    /// Whether the CGB flag marks a Color cartridge.
    pub fn is_cgb(&self) -> bool {
        self.cgb_flag & 0x80 != 0
    }

    /// Declared ROM size in KiB (rounded down).
    pub fn rom_size_kib(&self) -> usize {
        self.rom_size / 1024
    }
}

/// Sanitised title field.
///
/// The field is 16 bytes (`0x0134..=0x0143`).  On CGB cartridges the last byte
/// is the CGB flag, not part of the title, so only the first 15 bytes are
/// used when the flag looks like `0x80`/`0xC0`.  The title ends at the first
/// NUL; non-printable bytes (broken headers, stray `0x80`) become `?`, and
/// trailing spaces are dropped.
fn parse_title(data: &[u8], cgb_flag: u8) -> String {
    let len = if cgb_flag >= 0x80 { TITLE_LEN - 1 } else { TITLE_LEN };
    let mut title = String::with_capacity(len);
    for &byte in &data[TITLE_START..TITLE_START + len] {
        if byte == 0 {
            break;
        }
        title.push(if (0x20..=0x7E).contains(&byte) {
            byte as char
        } else {
            '?'
        });
    }
    while title.ends_with(' ') {
        title.pop();
    }
    title
}

/// `0x0148` index -> declared ROM size in bytes.
fn rom_size_bytes(index: u8) -> Option<usize> {
    Some(match index {
        0x00..=0x08 => 0x8000usize << index,
        // 1.1 MiB, 1.2 MiB and 1.5 MiB (72/80/96 banks).
        0x52 => 72 * 0x4000,
        0x53 => 80 * 0x4000,
        0x54 => 96 * 0x4000,
        _ => return None,
    })
}

/// `0x0149` index -> declared RAM size in bytes.
fn ram_size_bytes(index: u8) -> Option<usize> {
    Some(match index {
        0 => 0,
        1 => 0x800,
        2 => 0x2000,
        3 => 0x8000,
        4 => 0x20000,
        5 => 0x10000,
        _ => return None,
    })
}

/// Whether a real file size is compatible with the declared ROM size.
///
/// Exact matches pass.  Some homebrew ROMs are padded to a power-of-two
/// multiple of the declared size; that is tolerated (the loader does the same)
/// so a valid header is not hidden by a harmless pad.  Truncated files fail.
fn size_is_compatible(declared: usize, actual: usize) -> bool {
    if declared == 0 {
        return false;
    }
    if declared == actual {
        return true;
    }
    if actual > declared && actual % declared == 0 {
        let factor = actual / declared;
        return factor.is_power_of_two() && factor < 256;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use alloc::vec::Vec;

    const LOGO: [u8; 48] = [
        0xce, 0xed, 0x66, 0x66, 0xcc, 0x0d, 0x00, 0x0b, 0x03, 0x73, 0x00, 0x83, 0x00, 0x0c, 0x00,
        0x0d, 0x00, 0x08, 0x11, 0x1f, 0x88, 0x89, 0x00, 0x0e, 0xdc, 0xcc, 0x6e, 0xe6, 0xdd, 0xdd,
        0xd9, 0x99, 0xbb, 0xbb, 0x67, 0x63, 0x6e, 0x0e, 0xec, 0xcc, 0xdd, 0xdc, 0x99, 0x9f, 0xbb,
        0xb9, 0x33, 0x3e,
    ];

    /// Minimal synthetic cartridge with a correct logo and size fields.
    fn synthetic_rom(title: &[u8], cart_type: u8, rom_index: u8, ram_index: u8) -> Vec<u8> {
        let size = 0x8000usize << rom_index;
        let mut rom = vec![0u8; size];
        rom[0x100..0x104].copy_from_slice(&[0x00, 0xC3, 0x50, 0x01]);
        rom[LOGO_START..LOGO_START + LOGO.len()].copy_from_slice(&LOGO);
        rom[TITLE_START..TITLE_START + title.len()].copy_from_slice(title);
        rom[CART_TYPE] = cart_type;
        rom[ROM_SIZE] = rom_index;
        rom[RAM_SIZE] = ram_index;
        rom
    }

    #[test]
    fn parses_a_valid_synthetic_rom() {
        let rom = synthetic_rom(b"TOBU", 0x03, 3, 2);
        let header = RomHeader::parse(&rom).expect("valid header");
        assert_eq!(header.title, "TOBU");
        assert_eq!(header.cart_type, 0x03);
        assert_eq!(header.mapper, Mapper::Mbc1);
        assert_eq!(header.mapper.as_str(), "MBC1");
        assert_eq!(header.rom_size, 0x40000);
        assert_eq!(header.rom_size_kib(), 256);
        assert_eq!(header.ram_size, 0x2000);
        assert_eq!(header.cgb_flag, 0);
        assert!(!header.is_cgb());
    }

    #[test]
    fn rejects_a_bad_nintendo_logo() {
        let mut rom = synthetic_rom(b"TOBU", 0x00, 0, 0);
        rom[LOGO_START + 5] ^= 0xFF;
        assert!(RomHeader::parse(&rom).is_none());
    }

    #[test]
    fn rejects_a_truncated_file() {
        // Shorter than the header itself.
        assert!(RomHeader::parse(&vec![0u8; 0x100]).is_none());
        // Header says 256 KiB but only 32 KiB are present.
        let rom = synthetic_rom(b"TOBU", 0x00, 3, 0);
        assert!(RomHeader::parse(&rom[..0x8000]).is_none());
    }

    #[test]
    fn parses_mbc3_cartridge_type() {
        // 0x13 = MBC3 + RAM + battery, 1 MiB, 32 KiB RAM.
        let rom = synthetic_rom(b"POKEMON", 0x13, 5, 3);
        let header = RomHeader::parse(&rom).expect("MBC3 header");
        assert_eq!(header.cart_type, 0x13);
        assert_eq!(header.mapper, Mapper::Mbc3);
        assert_eq!(header.rom_size, 1024 * 1024);
        assert_eq!(header.ram_size, 0x8000);
    }

    #[test]
    fn rejects_a_size_mismatch() {
        // 32 KiB file whose header claims 8 MiB.
        let mut rom = synthetic_rom(b"TOBU", 0x00, 0, 0);
        rom[ROM_SIZE] = 8;
        assert!(RomHeader::parse(&rom).is_none());
        // Unknown size index and unknown cartridge type are invalid too.
        rom[ROM_SIZE] = 0x42;
        assert!(RomHeader::parse(&rom).is_none());
        let mut rom = synthetic_rom(b"TOBU", 0x00, 0, 0);
        rom[CART_TYPE] = 0x04;
        assert!(RomHeader::parse(&rom).is_none());
    }

    #[test]
    fn accepts_power_of_two_padding() {
        // 64 KiB file, header declares 32 KiB (a padded homebrew image).
        let mut rom = synthetic_rom(b"PAD", 0x00, 0, 0);
        rom.resize(0x10000, 0);
        let header = RomHeader::parse(&rom).expect("padded ROM");
        assert_eq!(header.rom_size, 0x8000);
    }

    #[test]
    fn parses_a_header_prefix_with_the_real_file_size() {
        let rom = synthetic_rom(b"TOBU", 0x03, 3, 2);
        let head = &rom[..HEADER_LEN];
        let header = RomHeader::parse_with_size(head, rom.len()).expect("prefix parse");
        assert_eq!(header.title, "TOBU");
        assert_eq!(header.mapper, Mapper::Mbc1);
        // The prefix length alone is not a valid file size.
        assert!(RomHeader::parse(head).is_none());
    }

    #[test]
    fn sanitises_title_and_reads_the_cgb_flag() {
        let mut rom = synthetic_rom(b"TOBU", 0x00, 0, 0);
        // 0x143 is the CGB flag on a 15-byte title: only "AB" remains.
        rom[TITLE_START] = b'A';
        rom[TITLE_START + 1] = b'B';
        rom[TITLE_START + 2] = 0x01; // non-printable -> '?'
        rom[TITLE_START + 3] = 0;
        rom[CGB_FLAG] = 0x80;
        let header = RomHeader::parse(&rom).expect("CGB header");
        assert_eq!(header.title, "AB?");
        assert!(header.is_cgb());
    }

    #[test]
    fn title_uses_all_16_bytes_for_legacy_dmg_headers() {
        let mut rom = synthetic_rom(b"", 0x00, 0, 0);
        // A DMG-only header may use 0x143 as a title character.
        for (offset, byte) in b"1234567890123456".iter().enumerate() {
            rom[TITLE_START + offset] = *byte;
        }
        let header = RomHeader::parse(&rom).expect("DMG header");
        assert_eq!(header.title, "1234567890123456");
        assert!(!header.is_cgb());
    }
}
