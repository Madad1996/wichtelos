//! RKPK: the rkos system package format (`system.rkos`).
//!
//! This replaces the former ustar "initramfs". The layout is fixed and small:
//!
//! ```text
//! 0   4  magic "RKP1"
//! 4   2  version = 1
//! 6   2  flags
//! 8   4  entry_count
//! 12  4  data_off  (16-byte aligned)
//! 16  4  data_len
//! 20  4  crc32 over bytes[24..]
//! 24  .. reserved/table/padding
//! data_off .. data (16-byte aligned entries)
//! ```
//!
//! The entry table follows the header; each entry is [`ENTRY_SIZE`] bytes:
//! a 48-byte NUL-terminated ASCII path, type, flags and offsets. (The original
//! spec said "32-byte entries" *and* `name[48]`; 48+1+1+4+4 cannot fit in 32,
//! so entries are 64 bytes — a multiple of 32 — to support the documented
//! absolute paths.)
//!
//! The parser validates magic, version, offsets, table bounds, names, data
//! bounds and CRC; malformed input returns [`PkgError`] instead of panicking.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod manifest;
pub mod manager;
pub mod sha256;

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

pub use manifest::{Manifest, ManifestError, MANIFEST_PATH};
pub use sha256::{sha256, Sha256};

/// Package magic.
pub const MAGIC: [u8; 4] = *b"RKP1";
/// Current format version.
pub const VERSION: u16 = 1;
/// Header size in bytes (the entry table starts here).
pub const HEADER_SIZE: usize = 24;
/// Size of one entry-table record.
pub const ENTRY_SIZE: usize = 64;
/// Name field size inside an entry (including the NUL terminator).
pub const NAME_SIZE: usize = 48;
/// Maximum path length in bytes (without the NUL).
pub const MAX_PATH: usize = NAME_SIZE - 1;
/// Alignment of the data area and of individual file payloads.
pub const DATA_ALIGN: usize = 16;
/// Maximum number of entries accepted by the parser/builder.
pub const MAX_ENTRIES: usize = 4096;

const FLAG_EXECUTABLE: u8 = 0x01;
const FLAG_READ_ONLY: u8 = 0x02;

/// Errors reported by [`Pkg::open`] and [`Pkg::build`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PkgError {
    /// Fewer than [`HEADER_SIZE`] bytes.
    TruncatedHeader,
    /// Magic is not `RKP1`.
    BadMagic,
    /// Unsupported format version.
    UnsupportedVersion,
    /// Entry table does not fit before `data_off`.
    TruncatedTable,
    /// Entry has an invalid name/type/offset.
    InvalidEntry,
    /// Data range points outside the package.
    TruncatedData,
    /// CRC32 mismatch.
    BadChecksum,
    /// Path is not an absolute, max-48-byte ASCII path.
    InvalidPath,
    /// Entry count/size exceeds the format limits.
    TooLarge,
}

/// Type of one package entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum EntryKind {
    File = 0,
    Directory = 1,
    /// Reserved in the spec; parsed but not specially interpreted.
    Symlink = 2,
}

impl EntryKind {
    fn from_u8(value: u8) -> Option<Self> {
        match value {
            0 => Some(EntryKind::File),
            1 => Some(EntryKind::Directory),
            2 => Some(EntryKind::Symlink),
            _ => None,
        }
    }
}

/// One entry returned by [`Pkg::entry`]/[`Pkg::list`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PkgEntry {
    /// Absolute path inside the package (e.g. `/system/start`).
    pub name: String,
    pub kind: EntryKind,
    pub executable: bool,
    pub read_only: bool,
    /// Offset relative to `data_off`.
    pub data_offset: u32,
    pub data_size: u32,
}

/// One entry supplied to [`Pkg::build`].
#[derive(Clone, Copy, Debug)]
pub struct BuildEntry<'a> {
    pub path: &'a str,
    pub data: &'a [u8],
    pub kind: EntryKind,
    pub executable: bool,
    pub read_only: bool,
}

impl<'a> BuildEntry<'a> {
    /// Regular file, mode 0644.
    pub const fn file(path: &'a str, data: &'a [u8]) -> Self {
        Self {
            path,
            data,
            kind: EntryKind::File,
            executable: false,
            read_only: false,
        }
    }

    /// Executable file (flag `executable`).
    pub const fn executable(path: &'a str, data: &'a [u8]) -> Self {
        Self {
            path,
            data,
            kind: EntryKind::File,
            executable: true,
            read_only: false,
        }
    }

    /// Directory entry (payload is ignored).
    pub const fn dir(path: &'a str) -> Self {
        Self {
            path,
            data: &[],
            kind: EntryKind::Directory,
            executable: false,
            read_only: false,
        }
    }
}

/// A parsed package borrowing the original byte slice.
pub struct Pkg<'a> {
    bytes: &'a [u8],
    entries: Vec<PkgEntry>,
    data_off: usize,
    data_len: usize,
}

impl core::fmt::Debug for Pkg<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Pkg")
            .field("bytes", &self.bytes.len())
            .field("entries", &self.entries.len())
            .finish()
    }
}

impl<'a> Pkg<'a> {
    /// Parse and validate a package.
    pub fn open(bytes: &'a [u8]) -> Result<Self, PkgError> {
        if bytes.len() < HEADER_SIZE {
            return Err(PkgError::TruncatedHeader);
        }
        if bytes[0..4] != MAGIC {
            return Err(PkgError::BadMagic);
        }
        let version = u16::from_le_bytes([bytes[4], bytes[5]]);
        if version != VERSION {
            return Err(PkgError::UnsupportedVersion);
        }
        let entry_count = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
        let data_off = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]) as usize;
        let data_len = u32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]) as usize;
        let checksum = u32::from_le_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);

        if entry_count > MAX_ENTRIES {
            return Err(PkgError::TooLarge);
        }
        if data_off < HEADER_SIZE
            || data_off > bytes.len()
            || !data_off.is_multiple_of(DATA_ALIGN)
            || data_len > bytes.len().saturating_sub(data_off)
        {
            return Err(PkgError::TruncatedData);
        }
        let table_end = entry_count
            .checked_mul(ENTRY_SIZE)
            .and_then(|size| HEADER_SIZE.checked_add(size))
            .ok_or(PkgError::TooLarge)?;
        if table_end > data_off {
            return Err(PkgError::TruncatedTable);
        }
        if crc32(&bytes[HEADER_SIZE..]) != checksum {
            return Err(PkgError::BadChecksum);
        }

        let mut entries = Vec::with_capacity(entry_count);
        let mut seen = BTreeMap::new();
        for index in 0..entry_count {
            let at = HEADER_SIZE + index * ENTRY_SIZE;
            let raw = &bytes[at..at + ENTRY_SIZE];
            let name_end = raw[..NAME_SIZE]
                .iter()
                .position(|&byte| byte == 0)
                .ok_or(PkgError::InvalidEntry)?;
            if name_end == 0 {
                return Err(PkgError::InvalidEntry);
            }
            let name =
                core::str::from_utf8(&raw[..name_end]).map_err(|_| PkgError::InvalidEntry)?;
            if !is_canonical_path(name) {
                return Err(PkgError::InvalidPath);
            }
            let name = normalize_path(name)?;
            let kind = EntryKind::from_u8(raw[NAME_SIZE]).ok_or(PkgError::InvalidEntry)?;
            let flags = raw[NAME_SIZE + 1];
            if flags & !(FLAG_EXECUTABLE | FLAG_READ_ONLY) != 0 {
                return Err(PkgError::InvalidEntry);
            }
            let data_offset = u32::from_le_bytes([
                raw[NAME_SIZE + 2],
                raw[NAME_SIZE + 3],
                raw[NAME_SIZE + 4],
                raw[NAME_SIZE + 5],
            ]) as usize;
            let data_size = u32::from_le_bytes([
                raw[NAME_SIZE + 6],
                raw[NAME_SIZE + 7],
                raw[NAME_SIZE + 8],
                raw[NAME_SIZE + 9],
            ]) as usize;
            if data_offset > data_len || data_size > data_len.saturating_sub(data_offset) {
                return Err(PkgError::TruncatedData);
            }
            if kind != EntryKind::Directory && !data_offset.is_multiple_of(DATA_ALIGN) {
                return Err(PkgError::InvalidEntry);
            }
            if kind == EntryKind::Directory && data_size != 0 {
                return Err(PkgError::InvalidEntry);
            }
            if seen.insert(name.clone(), index).is_some() {
                return Err(PkgError::InvalidEntry);
            }
            entries.push(PkgEntry {
                name,
                kind,
                executable: flags & FLAG_EXECUTABLE != 0,
                read_only: flags & FLAG_READ_ONLY != 0,
                data_offset: data_offset as u32,
                data_size: data_size as u32,
            });
        }
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(Self {
            bytes,
            entries,
            data_off,
            data_len,
        })
    }

    /// Build a package from entries; parent directories are synthesised and
    /// files are packed 16-byte aligned.
    pub fn build(entries: &[BuildEntry<'_>]) -> Result<Vec<u8>, PkgError> {
        build(entries)
    }

    /// Entry for an absolute path (directories included). `/` is synthetic.
    pub fn entry(&self, path: &str) -> Option<PkgEntry> {
        let path = normalize_path(path).ok()?;
        if path == "/" {
            return Some(PkgEntry {
                name: String::from("/"),
                kind: EntryKind::Directory,
                executable: false,
                read_only: true,
                data_offset: 0,
                data_size: 0,
            });
        }
        self.entries
            .iter()
            .find(|entry| entry.name == path)
            .cloned()
    }

    /// Payload of a regular file.
    pub fn lookup(&self, path: &str) -> Option<&'a [u8]> {
        let entry = self.entry(path)?;
        if entry.kind == EntryKind::Directory {
            return None;
        }
        let start = self.data_off + entry.data_offset as usize;
        let end = start + entry.data_size as usize;
        self.bytes.get(start..end)
    }

    /// Direct children of `dir` (full paths), sorted by path.
    pub fn list(&self, dir: &str) -> Vec<PkgEntry> {
        let Ok(dir) = normalize_path(dir) else {
            return Vec::new();
        };
        let prefix = if dir == "/" {
            String::from("/")
        } else {
            alloc::format!("{dir}/")
        };
        self.entries
            .iter()
            .filter(|entry| {
                entry
                    .name
                    .strip_prefix(&prefix)
                    .map(|rest| !rest.is_empty() && !rest.contains('/'))
                    .unwrap_or(false)
            })
            .cloned()
            .collect()
    }

    /// `true` when `path` is a directory (including `/`).
    pub fn is_dir(&self, path: &str) -> bool {
        self.entry(path)
            .map(|entry| entry.kind == EntryKind::Directory)
            .unwrap_or(false)
    }

    /// All entries (without the synthetic root), sorted by path.
    pub fn entries(&self) -> &[PkgEntry] {
        &self.entries
    }

    /// Size of the backing byte slice.
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Total payload length.
    pub fn data_len(&self) -> usize {
        self.data_len
    }
}

/// Build a package from `entries`.
pub fn build(entries: &[BuildEntry<'_>]) -> Result<Vec<u8>, PkgError> {
    let mut map: BTreeMap<String, BuildEntry<'_>> = BTreeMap::new();
    for entry in entries {
        let path = normalize_path(entry.path)?;
        if path == "/" {
            continue;
        }
        if entry.kind == EntryKind::Directory {
            map.insert(path, *entry);
        } else {
            add_parents(&mut map, &path)?;
            map.insert(path, *entry);
        }
    }
    if map.len() > MAX_ENTRIES {
        return Err(PkgError::TooLarge);
    }
    let list: Vec<(&String, &BuildEntry<'_>)> = map.iter().collect();
    let table_end = HEADER_SIZE
        .checked_add(
            list.len()
                .checked_mul(ENTRY_SIZE)
                .ok_or(PkgError::TooLarge)?,
        )
        .ok_or(PkgError::TooLarge)?;
    let data_off = align_up(table_end, DATA_ALIGN);

    // Lay out the payloads first to know data_len.
    let mut payloads: Vec<(usize, usize)> = Vec::with_capacity(list.len());
    let mut data_len = 0usize;
    for (_, entry) in &list {
        if entry.kind == EntryKind::Directory {
            payloads.push((0, 0));
            continue;
        }
        let offset = align_up(data_len, DATA_ALIGN);
        data_len = offset
            .checked_add(entry.data.len())
            .ok_or(PkgError::TooLarge)?;
        payloads.push((offset, entry.data.len()));
    }
    let total = data_off.checked_add(data_len).ok_or(PkgError::TooLarge)?;
    if total as u64 > u32::MAX as u64 {
        return Err(PkgError::TooLarge);
    }

    let mut out = alloc::vec![0u8; total];
    out[0..4].copy_from_slice(&MAGIC);
    out[4..6].copy_from_slice(&VERSION.to_le_bytes());
    out[8..12].copy_from_slice(&(list.len() as u32).to_le_bytes());
    out[12..16].copy_from_slice(&(data_off as u32).to_le_bytes());
    out[16..20].copy_from_slice(&(data_len as u32).to_le_bytes());

    for (index, (path, entry)) in list.iter().enumerate() {
        let at = HEADER_SIZE + index * ENTRY_SIZE;
        let name = path.as_bytes();
        if name.len() > MAX_PATH {
            return Err(PkgError::InvalidPath);
        }
        out[at..at + name.len()].copy_from_slice(name);
        out[at + NAME_SIZE] = entry.kind as u8;
        let mut flags = 0u8;
        if entry.executable {
            flags |= FLAG_EXECUTABLE;
        }
        if entry.read_only {
            flags |= FLAG_READ_ONLY;
        }
        out[at + NAME_SIZE + 1] = flags;
        let (offset, size) = payloads[index];
        out[at + NAME_SIZE + 2..at + NAME_SIZE + 6].copy_from_slice(&(offset as u32).to_le_bytes());
        out[at + NAME_SIZE + 6..at + NAME_SIZE + 10].copy_from_slice(&(size as u32).to_le_bytes());
        if entry.kind != EntryKind::Directory {
            let start = data_off + offset;
            out[start..start + size].copy_from_slice(entry.data);
        }
    }
    let checksum = crc32(&out[HEADER_SIZE..]);
    out[20..24].copy_from_slice(&checksum.to_le_bytes());
    Ok(out)
}

fn add_parents<'a>(map: &mut BTreeMap<String, BuildEntry<'a>>, path: &str) -> Result<(), PkgError> {
    let mut current = String::from(path);
    while let Some(slash) = current.rfind('/') {
        if slash == 0 {
            break;
        }
        current.truncate(slash);
        if current.is_empty() {
            break;
        }
        if let Some(existing) = map.get(&current) {
            if existing.kind != EntryKind::Directory {
                return Err(PkgError::InvalidEntry);
            }
        } else {
            map.insert(
                current.clone(),
                BuildEntry {
                    path: "",
                    data: &[],
                    kind: EntryKind::Directory,
                    executable: false,
                    read_only: true,
                },
            );
        }
    }
    Ok(())
}

/// `true` for `/a/b` style package paths without `.`, `..`, `//` or a trailing
/// slash. Used by the parser to reject path traversal in untrusted packages and
/// by the installer for its own bookkeeping.
pub fn is_canonical_path(path: &str) -> bool {
    if path == "/" || path.is_empty() || !path.starts_with('/') {
        return false;
    }
    if path.len() > MAX_PATH || !path.is_ascii() || path.contains('\0') {
        return false;
    }
    path.split('/').skip(1).all(|part| {
        !part.is_empty() && part != "." && part != ".." && part.bytes().all(|byte| byte != b'\\')
    })
}

fn normalize_path(path: &str) -> Result<String, PkgError> {
    if path.is_empty() || !path.starts_with('/') || path.as_bytes().contains(&0) {
        return Err(PkgError::InvalidPath);
    }
    let mut components: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                components.pop();
            }
            other => {
                if !other.is_ascii() {
                    return Err(PkgError::InvalidPath);
                }
                components.push(other);
            }
        }
    }
    let mut out = String::new();
    for component in components {
        out.push('/');
        out.push_str(component);
    }
    if out.is_empty() {
        out.push('/');
    }
    if out.len() > MAX_PATH {
        return Err(PkgError::InvalidPath);
    }
    Ok(out)
}

fn align_up(value: usize, align: usize) -> usize {
    (value + align - 1) & !(align - 1)
}

/// CRC-32 (IEEE 802.3) over `data`, as stored in the package header.
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_known_vector() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn build_is_deterministic() {
        let a = build(&[
            BuildEntry::file("/apps/a", b"a"),
            BuildEntry::dir("/apps"),
            BuildEntry::file("/system/start", b"start"),
        ])
        .unwrap();
        let b = build(&[
            BuildEntry::file("/system/start", b"start"),
            BuildEntry::file("/apps/a", b"a"),
            BuildEntry::dir("/apps"),
        ])
        .unwrap();
        assert_eq!(a, b);
    }
}
