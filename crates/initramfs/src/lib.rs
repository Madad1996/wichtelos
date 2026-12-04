//! Minimal POSIX ustar initramfs: a read-only filesystem image for rkos.
//!
//! The kernel boots with the archive loaded by the UEFI bootloader (see
//! [`rkos_common::BootInfo::initramfs_base`]); it parses the 512-byte ustar
//! headers in place, without copying and without a block device.
//!
//! ```
//! use rkos_initramfs::{ArchiveEntry, InitRamFs};
//!
//! let image = rkos_initramfs::build(&[
//!     ArchiveEntry::file("bin/hello.elf", b"ELF"),
//!     ArchiveEntry::file("etc/motd", b"hello\n"),
//! ]);
//! let fs = InitRamFs::new(&image).expect("valid archive");
//! assert_eq!(fs.lookup("/bin/hello.elf"), Some(&b"ELF"[..]));
//! let names: Vec<_> = fs.list_dir("/bin").iter().map(|e| e.name).collect();
//! assert_eq!(names, ["hello.elf"]);
//! ```
//!
//! Supported subset of ustar:
//!
//! * regular files (`typeflag` `'0'` and the historic NUL variant),
//! * directories (`typeflag` `'5'` or a trailing `/` in the name),
//! * names of up to 99 bytes (no `prefix` / GNU long names),
//! * octal size and checksum fields, no compression, no device nodes.
//!
//! The parser is defensive: truncated images, bad magic and bad checksums
//! produce `None`/skip instead of panicking. The writer has no dependencies
//! beyond `alloc` and is used by the host tool `rkos-initramfs-build`.
#![no_std]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;

/// Size of one ustar block.
pub const BLOCK: usize = 512;
/// Largest archive the loader accepts (16 MiB, matching the bootloader limit).
pub const MAX_ARCHIVE_SIZE: usize = 16 * 1024 * 1024;
/// Highest number of entries we are willing to walk (defensive cap).
pub const MAX_ENTRIES: usize = 4096;
/// ustar magic as written by this crate.
pub const USTAR_MAGIC: &[u8; 6] = b"ustar\0";

/// One directory entry returned by [`InitRamFs::list_dir`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirEntry<'a> {
    /// Base name (no directory prefix, no trailing slash).
    pub name: &'a str,
    /// File size in bytes (zero for directories).
    pub size: u64,
    /// Whether the entry is a directory.
    pub is_dir: bool,
}

/// One entry to put into a newly built archive.
#[derive(Clone, Copy, Debug)]
pub struct ArchiveEntry<'a> {
    /// Destination path, with or without a leading slash.
    pub path: &'a str,
    /// File contents (empty for directories).
    pub data: &'a [u8],
    /// Unix permission bits (e.g. `0o644`).
    pub mode: u32,
    /// Whether this entry is a directory.
    pub is_dir: bool,
}

impl<'a> ArchiveEntry<'a> {
    /// Regular file with mode `0644`.
    pub const fn file(path: &'a str, data: &'a [u8]) -> Self {
        Self {
            path,
            data,
            mode: 0o644,
            is_dir: false,
        }
    }

    /// Executable file with mode `0755`.
    pub const fn executable(path: &'a str, data: &'a [u8]) -> Self {
        Self {
            path,
            data,
            mode: 0o755,
            is_dir: false,
        }
    }

    /// Explicit directory entry.
    pub const fn dir(path: &'a str) -> Self {
        Self {
            path,
            data: &[],
            mode: 0o755,
            is_dir: true,
        }
    }
}

/// A parsed, read-only initramfs backed by an in-memory ustar image.
#[derive(Clone, Copy)]
pub struct InitRamFs<'a> {
    data: &'a [u8],
}

impl<'a> InitRamFs<'a> {
    /// Parse and validate an archive.
    ///
    /// Returns `None` for images that are too large, truncated, or do not
    /// start with a valid ustar header. An all-zero (empty) archive is valid.
    pub fn new(data: &'a [u8]) -> Option<Self> {
        if data.len() > MAX_ARCHIVE_SIZE || data.len() % BLOCK != 0 {
            return None;
        }
        if data.is_empty() {
            return None;
        }
        let first = &data[..BLOCK];
        if !is_zero_block(first) && !header_is_valid(first) {
            return None;
        }
        Some(Self { data })
    }

    /// Build a filesystem view over a raw physical address.
    ///
    /// # Safety
    /// `addr` must point to `len` initialised bytes that stay valid and
    /// immutable for the lifetime of the returned value (the bootloader's
    /// initramfs allocation).
    pub unsafe fn from_raw(addr: u64, len: usize) -> Option<Self> {
        if addr == 0 || len == 0 || len > MAX_ARCHIVE_SIZE {
            return None;
        }
        // SAFETY: guaranteed by the caller.
        let data = unsafe { core::slice::from_raw_parts(addr as *const u8, len) };
        Self::new(data)
    }

    /// Size of the backing image in bytes.
    pub fn len(&self) -> usize {
        self.data.len()
    }

    /// Whether the archive contains no files at all.
    pub fn is_empty(&self) -> bool {
        self.lookup_count() == 0
    }

    /// Look up a file by absolute or relative path.
    ///
    /// Directory entries are skipped. Trailing slashes and repeated slashes are
    /// ignored; `..` components are rejected (this filesystem is read-only).
    pub fn lookup(&self, path: &str) -> Option<&'a [u8]> {
        let wanted = normalize(path)?;
        for entry in self.walk() {
            let Some(name) = entry.name_str() else {
                continue;
            };
            if normalize(name).as_deref() != Some(wanted.as_str()) {
                continue;
            }
            if entry.is_dir {
                return None;
            }
            let start = entry.data_offset;
            let end = start.checked_add(entry.size as usize)?;
            return self.data.get(start..end);
        }
        None
    }

    /// List the direct children of a directory (files and subdirectories).
    ///
    /// The returned names are base names, sorted by name. An unknown directory
    /// yields an empty list.
    pub fn list_dir(&self, path: &str) -> Vec<DirEntry<'a>> {
        let mut out = Vec::new();
        let Some(dir) = normalize(path) else {
            return out;
        };
        let dir = if dir.is_empty() { String::new() } else { dir };
        for entry in self.walk() {
            let Some(name) = entry.name_str() else {
                continue;
            };
            let trimmed = name.trim_end_matches('/');
            let (parent, base) = match trimmed.rsplit_once('/') {
                Some((parent, base)) => match normalize(parent) {
                    Some(parent) => (parent, base),
                    None => continue,
                },
                None => (String::new(), trimmed),
            };
            if parent != dir || base.is_empty() {
                continue;
            }
            if out.iter().any(|e: &DirEntry<'a>| e.name == base) {
                continue;
            }
            out.push(DirEntry {
                name: base,
                size: if entry.is_dir { 0 } else { entry.size },
                is_dir: entry.is_dir,
            });
        }
        out.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.cmp(b.name)));
        out
    }

    /// Raw archive bytes (for views/payloads that need the whole image).
    pub fn as_bytes(&self) -> &'a [u8] {
        self.data
    }

    /// Whether `path` is a directory (the root always is).
    pub fn is_dir(&self, path: &str) -> bool {
        let Some(wanted) = normalize(path) else {
            return false;
        };
        if wanted.is_empty() {
            return true;
        }
        for entry in self.walk() {
            let Some(name) = entry.name_str() else {
                continue;
            };
            if normalize(name).as_deref() == Some(wanted.as_str()) {
                return entry.is_dir;
            }
        }
        false
    }

    /// Size of a regular file in bytes (`None` for directories/missing paths).
    pub fn file_size(&self, path: &str) -> Option<u64> {
        let wanted = normalize(path)?;
        for entry in self.walk() {
            let Some(name) = entry.name_str() else {
                continue;
            };
            if normalize(name).as_deref() == Some(wanted.as_str()) && !entry.is_dir {
                return Some(entry.size);
            }
        }
        None
    }

    /// Number of regular files in the archive.
    pub fn file_count(&self) -> usize {
        self.walk().filter(|e| !e.is_dir).count()
    }

    fn lookup_count(&self) -> usize {
        self.file_count()
    }

    /// Iterate over every valid header until a zero block or the end.
    fn walk(&self) -> Walk<'a> {
        Walk {
            data: self.data,
            offset: 0,
            seen: 0,
        }
    }
}

/// One entry discovered while walking an archive.
struct RawEntry<'a> {
    name: &'a [u8],
    size: u64,
    is_dir: bool,
    data_offset: usize,
}

impl<'a> RawEntry<'a> {
    fn name_str(&self) -> Option<&'a str> {
        let end = self
            .name
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(self.name.len());
        core::str::from_utf8(&self.name[..end]).ok()
    }
}

struct Walk<'a> {
    data: &'a [u8],
    offset: usize,
    seen: usize,
}

impl<'a> Iterator for Walk<'a> {
    type Item = RawEntry<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.seen >= MAX_ENTRIES {
            return None;
        }
        loop {
            let header = self.data.get(self.offset..self.offset + BLOCK)?;
            if is_zero_block(header) {
                return None;
            }
            if !header_is_valid(header) {
                return None;
            }
            let size = parse_octal(&header[124..136])?;
            let name = &header[..100];
            let typeflag = header[156];
            let name_len = name.iter().position(|&b| b == 0).unwrap_or(name.len());
            let is_dir = typeflag == b'5' || (name_len > 0 && name[name_len - 1] == b'/');
            let data_offset = self.offset + BLOCK;
            let padded = (size as usize).checked_add(BLOCK - 1)? / BLOCK * BLOCK;
            let next = data_offset.checked_add(padded)?;
            if next > self.data.len() {
                return None;
            }
            self.offset = next;
            self.seen += 1;
            if name_len == 0 {
                continue;
            }
            return Some(RawEntry {
                name,
                size,
                is_dir,
                data_offset,
            });
        }
    }
}

/// Normalise a path: leading slash optional, no repeated slashes, no trailing
/// slash, no `.`/`..` components. Returns an empty string for `/`.
fn normalize(path: &str) -> Option<String> {
    let mut out = String::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => return None,
            part => {
                if !out.is_empty() {
                    out.push('/');
                }
                out.push_str(part);
            }
        }
    }
    Some(out)
}

fn is_zero_block(block: &[u8]) -> bool {
    block.iter().all(|&b| b == 0)
}

/// Validate magic and checksum of one header block.
fn header_is_valid(header: &[u8]) -> bool {
    if header.len() < BLOCK {
        return false;
    }
    // Accept both "ustar\0" and the historic "ustar " variants.
    if &header[257..262] != b"ustar" {
        return false;
    }
    let Some(expected) = parse_octal(&header[148..156]) else {
        return false;
    };
    let mut sum = 0u64;
    for (index, &byte) in header.iter().enumerate() {
        sum += if (148..156).contains(&index) {
            b' ' as u64
        } else {
            byte as u64
        };
    }
    sum == expected
}

fn parse_octal(bytes: &[u8]) -> Option<u64> {
    let mut value = 0u64;
    let mut saw_digit = false;
    for &byte in bytes {
        match byte {
            b'0'..=b'7' => {
                value = value.checked_mul(8)?.checked_add((byte - b'0') as u64)?;
                saw_digit = true;
            }
            b' ' | 0 => {
                if saw_digit {
                    // Trailing NUL/space terminator: the number is complete.
                    break;
                }
            }
            _ => return None,
        }
    }
    Some(value)
}

/// Build an uncompressed ustar archive from the given entries.
///
/// Parent directories are added automatically (deduplicated and sorted) so
/// [`InitRamFs::list_dir`] works without the caller spelling them out.
pub fn build(entries: &[ArchiveEntry<'_>]) -> Vec<u8> {
    // Every directory that has to exist: explicit directory entries plus the
    // parents of all files. Deduplicated and written before the files.
    let mut dirs: Vec<String> = Vec::new();
    let mut files: Vec<&ArchiveEntry<'_>> = Vec::new();
    for entry in entries {
        let Some(path) = normalize(entry.path) else {
            continue;
        };
        if entry.is_dir {
            if !path.is_empty() {
                dirs.push(path);
            }
            continue;
        }
        files.push(entry);
        let parts: Vec<&str> = path.split('/').collect();
        let mut prefix = String::new();
        for part in &parts[..parts.len().saturating_sub(1)] {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(part);
            dirs.push(prefix.clone());
        }
    }
    dirs.sort();
    dirs.dedup();

    let mut out = Vec::new();
    for dir in &dirs {
        write_header(&mut out, dir, 0, 0o755, b'5', true);
    }
    for entry in files {
        let Some(path) = normalize(entry.path) else {
            continue;
        };
        if path.is_empty() {
            continue;
        }
        write_header(
            &mut out,
            &path,
            entry.data.len() as u64,
            entry.mode,
            b'0',
            false,
        );
        out.extend_from_slice(entry.data);
        pad_to_block(&mut out);
    }
    // Two zero blocks terminate a ustar archive.
    out.extend_from_slice(&[0u8; BLOCK * 2]);
    out
}

fn write_header(out: &mut Vec<u8>, name: &str, size: u64, mode: u32, typeflag: u8, is_dir: bool) {
    let mut header = [0u8; BLOCK];
    let mut name = name.as_bytes().to_vec();
    if is_dir {
        name.push(b'/');
    }
    let name = &name[..name.len().min(99)];
    header[..name.len()].copy_from_slice(name);
    write_octal(&mut header[100..108], (mode & 0o7777) as u64);
    write_octal(&mut header[108..116], 0);
    write_octal(&mut header[116..124], 0);
    write_octal(&mut header[124..136], size);
    write_octal(&mut header[136..148], 0);
    // Checksum is computed with the field filled with spaces.
    for byte in &mut header[148..156] {
        *byte = b' ';
    }
    header[156] = typeflag;
    header[257..263].copy_from_slice(USTAR_MAGIC);
    header[263..265].copy_from_slice(b"00");
    header[265..269].copy_from_slice(b"root");
    header[297..301].copy_from_slice(b"root");
    let sum: u64 = header.iter().map(|&b| b as u64).sum();
    write_octal(&mut header[148..156], sum);
    out.extend_from_slice(&header);
}

/// Write an octal number right-aligned with a trailing NUL, the ustar way.
fn write_octal(field: &mut [u8], value: u64) {
    let digits = field.len() - 1;
    let text = alloc::format!("{:0width$o}", value, width = digits);
    let bytes = text.as_bytes();
    let start = bytes.len().saturating_sub(digits);
    field[..digits].fill(b'0');
    let copy = &bytes[start..];
    let offset = digits - copy.len();
    field[offset..digits].copy_from_slice(copy);
    field[digits] = 0;
}

fn pad_to_block(out: &mut Vec<u8>) {
    let rem = out.len() % BLOCK;
    if rem != 0 {
        out.resize(out.len() + (BLOCK - rem), 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image() -> Vec<u8> {
        build(&[
            ArchiveEntry::executable("bin/terminal.elf", b"\x7fELF-terminal"),
            ArchiveEntry::executable("bin/sysinfo.elf", b"\x7fELF-sysinfo"),
            ArchiveEntry::executable("bin/files.elf", b"\x7fELF-files"),
            ArchiveEntry::file("etc/motd", b"welcome to rkos\n"),
        ])
    }

    #[test]
    fn roundtrip_files_and_directories() {
        let data = image();
        assert_eq!(data.len() % BLOCK, 0);
        let fs = InitRamFs::new(&data).expect("valid archive");
        assert_eq!(fs.file_count(), 4);
        assert_eq!(
            fs.lookup("/bin/terminal.elf"),
            Some(&b"\x7fELF-terminal"[..])
        );
        assert_eq!(fs.lookup("bin/files.elf"), Some(&b"\x7fELF-files"[..]));
        assert_eq!(fs.lookup("/etc/motd"), Some(&b"welcome to rkos\n"[..]));
        assert_eq!(fs.lookup("/bin/missing"), None);
        assert_eq!(fs.lookup("/bin"), None, "directories are not files");

        let bin = fs.list_dir("/bin");
        let names: Vec<&str> = bin.iter().map(|e| e.name).collect();
        assert_eq!(names, ["files.elf", "sysinfo.elf", "terminal.elf"]);
        assert!(bin.iter().all(|e| !e.is_dir && e.size > 0));

        let root = fs.list_dir("/");
        let names: Vec<&str> = root.iter().map(|e| e.name).collect();
        assert_eq!(names, ["bin", "etc"]);
        assert!(root.iter().all(|e| e.is_dir));

        let etc = fs.list_dir("etc");
        assert_eq!(etc.len(), 1);
        assert_eq!(etc[0].name, "motd");
        assert_eq!(etc[0].size, 16);
    }

    #[test]
    fn is_dir_and_file_size_cover_root_and_files() {
        let data = image();
        let fs = InitRamFs::new(&data).unwrap();
        assert!(fs.is_dir("/"));
        assert!(fs.is_dir("/bin"));
        assert!(fs.is_dir("etc"));
        assert!(!fs.is_dir("/bin/terminal.elf"));
        assert!(!fs.is_dir("/missing"));
        assert_eq!(fs.file_size("/etc/motd"), Some(16));
        assert_eq!(fs.file_size("/bin"), None);
        assert_eq!(fs.file_size("/missing"), None);
    }

    #[test]
    fn header_uses_posix_ustar_fields() {
        let data = image();
        assert_eq!(&data[257..263], b"ustar\0");
        assert_eq!(&data[263..265], b"00");
        assert_eq!(data[156], b'5', "first entry is the bin/ directory");
        assert_eq!(data[100..108], *b"0000755\0");
        // Checksum verifies independently of the writer.
        assert!(header_is_valid(&data[..BLOCK]));
    }

    #[test]
    fn empty_archive_is_valid_and_empty() {
        let data = build(&[]);
        assert_eq!(data.len(), 2 * BLOCK);
        let fs = InitRamFs::new(&data).expect("empty archive is valid");
        assert!(fs.is_empty());
        assert_eq!(fs.file_count(), 0);
        assert!(fs.list_dir("/bin").is_empty());
    }

    #[test]
    fn corrupt_archives_are_rejected() {
        assert!(InitRamFs::new(b"").is_none());
        assert!(InitRamFs::new(&[0u8; 100]).is_none(), "truncated");
        assert!(InitRamFs::new(b"not an archive").is_none());
        let mut data = image();
        data[0] ^= 0xff;
        assert!(InitRamFs::new(&data).is_none(), "bad checksum");
        let mut data = image();
        data[257] = b'x';
        assert!(InitRamFs::new(&data).is_none(), "bad magic");
    }

    #[test]
    fn lookup_ignores_repeated_slashes_and_trailing_slash() {
        let data = image();
        let fs = InitRamFs::new(&data).unwrap();
        let want = Some(&b"\x7fELF-terminal"[..]);
        assert_eq!(fs.lookup("//bin///terminal.elf/"), want);
        assert_eq!(fs.lookup("bin/./terminal.elf"), want);
        assert_eq!(fs.lookup("../bin/terminal.elf"), None);
        assert_eq!(fs.lookup(""), None);
        assert_eq!(fs.lookup("/"), None);
    }

    #[test]
    fn from_raw_reads_the_same_bytes() {
        let data = image();
        // SAFETY: the Vec lives for the whole test.
        let fs = unsafe { InitRamFs::from_raw(data.as_ptr() as u64, data.len()) }.unwrap();
        assert_eq!(fs.lookup("/etc/motd"), Some(&b"welcome to rkos\n"[..]));
        assert!(unsafe { InitRamFs::from_raw(0, data.len()) }.is_none());
        assert!(unsafe { InitRamFs::from_raw(data.as_ptr() as u64, 0) }.is_none());
    }
}
