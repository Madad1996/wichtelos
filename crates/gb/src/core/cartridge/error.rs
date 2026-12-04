use super::mappers::MapperType;

/// An error that may occur when loading a cartridge image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CartridgeError {
    /// The ROM does not contain the Nintendo logo at `0x104`.
    InvalidNintendoLogo,
    /// The game title contains invalid UTF-8.
    InvalidGameTitle,
    /// The cartridge type byte is unsupported.
    InvalidCartridgeType,
    /// The `rom_size` header index is invalid.
    InvalidRomSizeIndex(u8),
    /// The `ram_size` header index is invalid.
    InvalidRamSizeIndex(u8),
    /// The file size does not match the header.
    InvalidRomSize(usize),
    /// The cartridge type claims RAM but the header says none.
    RamNotPresentError,
    /// The cartridge type claims no RAM but the header declares some.
    NotNeededRamPresentError,
    /// The header checksum does not match.
    InvalidChecksum { expected: u8, got: u8 },
    /// The ROM is larger than the selected mapper supports.
    RomTooLargeForMapper,
    /// The mapper is not implemented.
    MapperNotImplemented(MapperType),
}

impl CartridgeError {
    /// Short ASCII description for menus and logs.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::InvalidNintendoLogo => "ungueltiges Nintendo-Logo im ROM-Header",
            Self::InvalidGameTitle => "ungueltiger Spieltitel im ROM-Header",
            Self::InvalidCartridgeType => "nicht unterstuetzter Cartridge-Typ",
            Self::InvalidRomSizeIndex(_) => "ungueltiger ROM-Groessen-Index",
            Self::InvalidRamSizeIndex(_) => "ungueltiger RAM-Groessen-Index",
            Self::InvalidRomSize(_) => "ROM-Groesse passt nicht zum Header",
            Self::RamNotPresentError => "Cartridge erwartet RAM, Header sagt keinen",
            Self::NotNeededRamPresentError => "Cartridge hat RAM, obwohl der Typ keinen vorsieht",
            Self::InvalidChecksum { .. } => "Header-Pruefsumme falsch",
            Self::RomTooLargeForMapper => "ROM zu gross fuer den Mapper",
            Self::MapperNotImplemented(_) => "Mapper nicht implementiert",
        }
    }
}

impl core::fmt::Display for CartridgeError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}
