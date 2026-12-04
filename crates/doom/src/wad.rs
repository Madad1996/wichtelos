//! Doom WAD reader (header, directory, lump access).
//!
//! Ported from the directory handling in rust-doom's `wad` module
//! (`crates/wad`), but adapted to a streaming `ReadAt` source so the rkos app
//! never has to hold the complete 28 MB `freedoom1.wad` in its 8 MB heap.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

/// Random access byte source used by [`Wad`].
pub trait ReadAt {
    /// Total size in bytes.
    fn len(&self) -> u64;

    /// Fill `buf` from `offset`. Returns `false` on a short/invalid read.
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> bool;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl ReadAt for Vec<u8> {
    fn len(&self) -> u64 {
        Vec::len(self) as u64
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> bool {
        let start = offset as usize;
        let Some(end) = start.checked_add(buf.len()) else {
            return false;
        };
        match self.get(start..end) {
            Some(slice) => {
                buf.copy_from_slice(slice);
                true
            }
            None => false,
        }
    }
}

impl ReadAt for &[u8] {
    fn len(&self) -> u64 {
        <[u8]>::len(self) as u64
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> bool {
        let start = offset as usize;
        let Some(end) = start.checked_add(buf.len()) else {
            return false;
        };
        match self.get(start..end) {
            Some(slice) => {
                buf.copy_from_slice(slice);
                true
            }
            None => false,
        }
    }
}

/// WAD read/validation error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WadError {
    /// Source shorter than the 12-byte header.
    TooShort,
    /// Magic is neither `IWAD` nor `PWAD`.
    BadMagic,
    /// Negative / absurd lump count or directory offset.
    BadDirectory,
    /// A directory entry points outside the file.
    LumpOutOfRange,
    /// Directory could not be read.
    Read,
    /// The requested map does not exist.
    NoSuchMap,
    /// A required map lump is missing or truncated.
    BadMap,
    /// Not enough memory for a lump / level structure.
    OutOfMemory,
}

impl WadError {
    pub fn message(self) -> &'static str {
        match self {
            Self::TooShort => "WAD zu kurz",
            Self::BadMagic => "keine IWAD/PWAD-Datei",
            Self::BadDirectory => "ungueltiges WAD-Verzeichnis",
            Self::LumpOutOfRange => "Lump ausserhalb der Datei",
            Self::Read => "WAD nicht lesbar",
            Self::NoSuchMap => "Karte nicht gefunden",
            Self::BadMap => "Karten-Lumps beschaedigt",
            Self::OutOfMemory => "zu wenig Speicher",
        }
    }
}

/// One directory entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lump {
    /// Normalized, NUL-trimmed lump name (upper case ASCII).
    pub name: [u8; 8],
    pub offset: u64,
    pub size: u64,
}

impl Lump {
    /// `MAP01`, `VERTEXES`, ...
    pub fn name_str(&self) -> String {
        name_to_string(&self.name)
    }
}

/// Normalize an 8-byte WAD name: stop at NUL, upper-case ASCII.
pub fn normalize_name(raw: &[u8; 8]) -> [u8; 8] {
    let mut out = [0u8; 8];
    for (index, byte) in raw.iter().enumerate() {
        if *byte == 0 {
            break;
        }
        out[index] = byte.to_ascii_uppercase();
    }
    out
}

/// String form of a normalized 8-byte name.
pub fn name_to_string(name: &[u8; 8]) -> String {
    let end = name.iter().position(|byte| *byte == 0).unwrap_or(8);
    let mut out = String::with_capacity(8);
    for byte in &name[..end] {
        out.push(*byte as char);
    }
    out
}

/// Turn a `&str` into the fixed 8-byte form used in the directory.
pub fn lump_name(name: &str) -> [u8; 8] {
    let mut out = [0u8; 8];
    for (index, byte) in name.bytes().take(8).enumerate() {
        out[index] = byte.to_ascii_uppercase();
    }
    out
}

/// Compare a directory name with a string amount.
pub fn name_eq(name: &[u8; 8], other: &str) -> bool {
    let wanted = lump_name(other);
    *name == wanted
}

/// An opened WAD: source plus parsed directory.
pub struct Wad<S: ReadAt> {
    source: S,
    kind: [u8; 4],
    lumps: Vec<Lump>,
}

impl<S: ReadAt> Wad<S> {
    /// Parse the 12-byte header and the complete directory.
    pub fn open(mut source: S) -> Result<Self, WadError> {
        if source.len() < 12 {
            return Err(WadError::TooShort);
        }
        let mut header = [0u8; 12];
        if !source.read_at(0, &mut header) {
            return Err(WadError::Read);
        }
        let kind = [header[0], header[1], header[2], header[3]];
        if &kind != b"IWAD" && &kind != b"PWAD" {
            return Err(WadError::BadMagic);
        }
        let count = i32::from_le_bytes([header[4], header[5], header[6], header[7]]);
        let info_offset = i32::from_le_bytes([header[8], header[9], header[10], header[11]]);
        if !(0..=1_000_000).contains(&count) || info_offset < 0 {
            return Err(WadError::BadDirectory);
        }
        let count = count as usize;
        let dir_size = count.checked_mul(16).ok_or(WadError::BadDirectory)?;
        let end = (info_offset as u64)
            .checked_add(dir_size as u64)
            .ok_or(WadError::BadDirectory)?;
        if end > source.len() {
            return Err(WadError::BadDirectory);
        }
        let mut raw = vec![0u8; dir_size];
        if !source.read_at(info_offset as u64, &mut raw) {
            return Err(WadError::Read);
        }
        let mut lumps = Vec::with_capacity(count);
        for index in 0..count {
            let base = index * 16;
            let filepos =
                u32::from_le_bytes([raw[base], raw[base + 1], raw[base + 2], raw[base + 3]]) as u64;
            let size =
                u32::from_le_bytes([raw[base + 4], raw[base + 5], raw[base + 6], raw[base + 7]])
                    as u64;
            let mut name = [0u8; 8];
            name.copy_from_slice(&raw[base + 8..base + 16]);
            // A few tools write 0xffffffff for empty marker lumps.
            if filepos == 0xffff_ffff || size == 0xffff_ffff {
                lumps.push(Lump {
                    name: normalize_name(&name),
                    offset: 0,
                    size: 0,
                });
                continue;
            }
            let Some(lump_end) = filepos.checked_add(size) else {
                return Err(WadError::LumpOutOfRange);
            };
            if lump_end > source.len() {
                return Err(WadError::LumpOutOfRange);
            }
            lumps.push(Lump {
                name: normalize_name(&name),
                offset: filepos,
                size,
            });
        }
        Ok(Self {
            source,
            kind,
            lumps,
        })
    }

    /// `IWAD` or `PWAD`.
    pub fn kind(&self) -> [u8; 4] {
        self.kind
    }

    /// Number of directory entries.
    pub fn lump_count(&self) -> usize {
        self.lumps.len()
    }

    /// Borrow the directory.
    pub fn lumps(&self) -> &[Lump] {
        &self.lumps
    }

    /// Find the first lump with `name`.
    pub fn find(&self, name: &str) -> Option<usize> {
        self.lumps.iter().position(|lump| name_eq(&lump.name, name))
    }

    /// Find `name` at or after `start` (map sections are consecutive).
    pub fn find_after(&self, name: &str, start: usize) -> Option<usize> {
        self.lumps
            .iter()
            .enumerate()
            .skip(start)
            .find(|(_, lump)| name_eq(&lump.name, name))
            .map(|(index, _)| index)
    }

    /// All indices whose name equals `name`.
    pub fn find_all(&self, name: &str) -> Vec<usize> {
        self.lumps
            .iter()
            .enumerate()
            .filter(|(_, lump)| name_eq(&lump.name, name))
            .map(|(index, _)| index)
            .collect()
    }

    /// Read one lump completely into a fresh `Vec`.
    pub fn read_lump(&mut self, index: usize) -> Result<Vec<u8>, WadError> {
        let Some(lump) = self.lumps.get(index).copied() else {
            return Err(WadError::BadDirectory);
        };
        if lump.size == 0 {
            return Ok(Vec::new());
        }
        let size = usize::try_from(lump.size).map_err(|_| WadError::OutOfMemory)?;
        let mut out = vec![0u8; size];
        if !self.source.read_at(lump.offset, &mut out) {
            return Err(WadError::Read);
        }
        Ok(out)
    }

    /// Read one lump into a reusable buffer (avoids leaking temporary
    /// allocations in the bump-allocator runtime).
    pub fn read_lump_into(&mut self, index: usize, out: &mut Vec<u8>) -> Result<(), WadError> {
        let Some(lump) = self.lumps.get(index).copied() else {
            return Err(WadError::BadDirectory);
        };
        let size = usize::try_from(lump.size).map_err(|_| WadError::OutOfMemory)?;
        out.clear();
        out.resize(size, 0);
        if size == 0 {
            return Ok(());
        }
        if !self.source.read_at(lump.offset, out) {
            return Err(WadError::Read);
        }
        Ok(())
    }

    /// Read the lump called `name`.
    pub fn read_lump_named(&mut self, name: &str) -> Result<Vec<u8>, WadError> {
        let index = self.find(name).ok_or(WadError::BadMap)?;
        self.read_lump(index)
    }

    /// Read `len` bytes at an absolute file offset (used for texture patches).
    pub fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> bool {
        self.source.read_at(offset, buf)
    }

    /// Access the underlying source (tests / diagnostics).
    pub fn source(&self) -> &S {
        &self.source
    }

    pub fn source_mut(&mut self) -> &mut S {
        &mut self.source
    }
}

impl<S: ReadAt> core::fmt::Debug for Wad<S> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Wad")
            .field(
                "kind",
                &format_args!("{}", core::str::from_utf8(&self.kind).unwrap_or("?")),
            )
            .field("lumps", &self.lumps.len())
            .finish()
    }
}
