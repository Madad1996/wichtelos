//! ELF64 parser for rkos app binaries.
//!
//! The parser is deliberately small and allocation-light: it validates the
//! header and every `PT_LOAD` program header and returns borrowed segment
//! slices. It never maps or copies memory, which keeps it testable on the host
//! with a synthetic ELF image.
//!
//! App images are `ET_EXEC` AArch64 little-endian files linked at fixed
//! addresses in the 6 MiB app window
//! `[`[`APP_BASE`]`, `[`APP_WINDOW_END`]`)`:
//!
//! | App | Base |
//! |---|---|
//! | `terminal.elf` | `0x5000_0000` |
//! | `sysinfo.elf` | `0x5010_0000` |
//! | `files.elf` | `0x5020_0000` |
//! | `gb.elf` | `0x5030_0000` |
//! | `settings.elf` | `0x5040_0000` |
//! | `nano.elf` | `0x5050_0000` |
//!
//! Only `PT_LOAD` segments are considered; `PT_GNU_STACK`/notes are ignored.
//! `p_vaddr` is the load address (link address == physical address).

use alloc::vec::Vec;

/// First address of the app window (terminal.elf).
pub const APP_BASE: u64 = 0x5000_0000;
/// Size of the app window shared by all six app images (6 MiB).
pub const APP_WINDOW_SIZE: u64 = 0x0060_0000;
/// One past the last byte of the app window.
pub const APP_WINDOW_END: u64 = APP_BASE + APP_WINDOW_SIZE;
/// The per-app windows inside [`APP_WINDOW_END`] (1 MiB stride each).
pub const APP_STRIDE: u64 = 0x0010_0000;
/// Address of `sysinfo.elf`.
pub const SYSINFO_BASE: u64 = APP_BASE + APP_STRIDE;
/// Address of `files.elf`.
pub const FILES_BASE: u64 = APP_BASE + 2 * APP_STRIDE;
/// Address of `settings.elf` (fifth window).
pub const SETTINGS_BASE: u64 = APP_BASE + 4 * APP_STRIDE;
/// Address of the editor app (`nano.elf`, sixth slot).
pub const NANO_BASE: u64 = APP_BASE + 5 * APP_STRIDE;
/// Conservative upper bound for one app image.
pub const MAX_IMAGE_SIZE: usize = 16 * 1024 * 1024;

const EHDR_SIZE: usize = 64;
const PHDR_SIZE: u64 = 56;
const PT_LOAD: u32 = 1;
const ET_EXEC: u16 = 2;
const EM_AARCH64: u16 = 183;
const MAX_PHDRS: u16 = 64;

/// Reason an ELF image is not a loadable rkos app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ElfError {
    /// File shorter than one ELF header.
    TooSmall,
    /// Not an ELF file (`\x7fELF` missing) or wrong class/data encoding.
    BadMagic,
    /// `e_type != ET_EXEC`.
    NotExecutable,
    /// `e_machine != EM_AARCH64`.
    NotAarch64,
    /// Header fields point outside the file.
    TruncatedHeader,
    /// No usable program headers (`phnum == 0` or absurd `phentsize`).
    NoProgramHeaders,
    /// A segment has `p_filesz > p_memsz`.
    FileLargerThanMemory,
    /// A segment's file range lies outside the image.
    SegmentOutsideFile,
    /// A segment's virtual range is outside the app window or overflows.
    SegmentOutsideWindow,
    /// A segment is not 4 KiB aligned.
    SegmentMisaligned,
    /// No `PT_LOAD` segment at all.
    NoLoadSegments,
    /// `e_entry` is outside the loaded image.
    EntryOutsideImage,
    /// Image is larger than [`MAX_IMAGE_SIZE`].
    TooLarge,
}

impl ElfError {
    /// Short human-readable description for kernel logs.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TooSmall => "ELF image too small",
            Self::BadMagic => "not a 64-bit little-endian ELF image",
            Self::NotExecutable => "ELF is not ET_EXEC",
            Self::NotAarch64 => "ELF is not AArch64",
            Self::TruncatedHeader => "ELF header points outside the file",
            Self::NoProgramHeaders => "ELF has no usable program headers",
            Self::FileLargerThanMemory => "segment filesz > memsz",
            Self::SegmentOutsideFile => "segment data outside the image",
            Self::SegmentOutsideWindow => "segment outside the app window",
            Self::SegmentMisaligned => "segment is not 4 KiB aligned",
            Self::NoLoadSegments => "ELF has no PT_LOAD segment",
            Self::EntryOutsideImage => "ELF entry point outside the image",
            Self::TooLarge => "ELF image larger than the 16 MiB limit",
        }
    }
}

/// One `PT_LOAD` segment, borrowed from the input image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segment<'a> {
    /// File offset of the segment data.
    pub offset: usize,
    /// Load (virtual == physical) address.
    pub vaddr: u64,
    /// Bytes present in the file.
    pub filesz: usize,
    /// Bytes the segment occupies in memory (BSS is `memsz - filesz`).
    pub memsz: usize,
    /// Borrowed file bytes (`filesz` long).
    pub data: &'a [u8],
}

impl Segment<'_> {
    /// Load address rounded down to a 4 KiB page.
    pub const fn page_start(&self) -> u64 {
        self.vaddr & !0xfff
    }

    /// One past the last memory byte, rounded up to a 4 KiB page.
    pub const fn page_end(&self) -> u64 {
        (self.vaddr + self.memsz as u64 + 0xfff) & !0xfff
    }

    /// Bytes of zeroed memory that follow the file data.
    pub const fn bss_len(&self) -> usize {
        self.memsz - self.filesz
    }
}

/// A validated ELF image ready to be mapped.
#[derive(Debug)]
pub struct Image<'a> {
    /// ELF entry point (`rkos_app_exports`).
    pub entry: u64,
    /// All `PT_LOAD` segments in program-header order.
    pub segments: Vec<Segment<'a>>,
    /// Lowest page-aligned load address.
    pub min_addr: u64,
    /// Highest page-aligned end address.
    pub max_addr: u64,
}

impl Image<'_> {
    /// Total memory covered by the image in bytes.
    pub fn memory_size(&self) -> u64 {
        self.max_addr.saturating_sub(self.min_addr)
    }
}

fn read_u16(data: &[u8], off: usize) -> Option<u16> {
    let bytes = data.get(off..off + 2)?;
    Some(u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn read_u32(data: &[u8], off: usize) -> Option<u32> {
    let bytes = data.get(off..off + 4)?;
    Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn read_u64(data: &[u8], off: usize) -> Option<u64> {
    let bytes = data.get(off..off + 8)?;
    Some(u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ]))
}

/// Parse and validate an app ELF image.
pub fn parse_image(data: &[u8]) -> Result<Image<'_>, ElfError> {
    if data.len() > MAX_IMAGE_SIZE {
        return Err(ElfError::TooLarge);
    }
    if data.len() < EHDR_SIZE {
        return Err(ElfError::TooSmall);
    }
    if &data[..4] != b"\x7fELF" || data[4] != 2 || data[5] != 1 {
        return Err(ElfError::BadMagic);
    }
    if read_u16(data, 16).ok_or(ElfError::TruncatedHeader)? != ET_EXEC {
        return Err(ElfError::NotExecutable);
    }
    if read_u16(data, 18).ok_or(ElfError::TruncatedHeader)? != EM_AARCH64 {
        return Err(ElfError::NotAarch64);
    }
    let entry = read_u64(data, 24).ok_or(ElfError::TruncatedHeader)?;
    let phoff = read_u64(data, 32).ok_or(ElfError::TruncatedHeader)?;
    let phentsize = read_u16(data, 54).ok_or(ElfError::TruncatedHeader)?;
    let phnum = read_u16(data, 56).ok_or(ElfError::TruncatedHeader)?;
    if phentsize < PHDR_SIZE as u16 || phnum == 0 || phnum > MAX_PHDRS {
        return Err(ElfError::NoProgramHeaders);
    }
    let ph_end = phoff
        .checked_add(
            (phentsize as u64)
                .checked_mul(phnum as u64)
                .ok_or(ElfError::TruncatedHeader)?,
        )
        .ok_or(ElfError::TruncatedHeader)?;
    if ph_end > data.len() as u64 {
        return Err(ElfError::TruncatedHeader);
    }

    let mut segments = Vec::new();
    let mut min_addr = u64::MAX;
    let mut max_addr = 0u64;
    for index in 0..phnum as usize {
        let off = phoff as usize + index * phentsize as usize;
        let p_type = read_u32(data, off).ok_or(ElfError::TruncatedHeader)?;
        if p_type != PT_LOAD {
            continue;
        }
        let p_offset = read_u64(data, off + 8).ok_or(ElfError::TruncatedHeader)?;
        let p_vaddr = read_u64(data, off + 16).ok_or(ElfError::TruncatedHeader)?;
        let p_filesz = read_u64(data, off + 32).ok_or(ElfError::TruncatedHeader)?;
        let p_memsz = read_u64(data, off + 40).ok_or(ElfError::TruncatedHeader)?;

        if p_filesz > p_memsz {
            return Err(ElfError::FileLargerThanMemory);
        }
        // The load address must be page aligned: the kernel maps the segment
        // page by page. The file offset may be arbitrary (lld uses 0x1000).
        if p_vaddr & 0xfff != 0 {
            return Err(ElfError::SegmentMisaligned);
        }
        let file_end = p_offset
            .checked_add(p_filesz)
            .ok_or(ElfError::SegmentOutsideFile)?;
        if file_end > data.len() as u64 {
            return Err(ElfError::SegmentOutsideFile);
        }
        let mem_end = p_vaddr
            .checked_add(p_memsz)
            .ok_or(ElfError::SegmentOutsideWindow)?;
        if p_vaddr < APP_BASE || mem_end > APP_WINDOW_END {
            return Err(ElfError::SegmentOutsideWindow);
        }
        let offset = p_offset as usize;
        let filesz = p_filesz as usize;
        segments.push(Segment {
            offset,
            vaddr: p_vaddr,
            filesz,
            memsz: p_memsz as usize,
            data: &data[offset..offset + filesz],
        });
        min_addr = min_addr.min(p_vaddr & !0xfff);
        max_addr = max_addr.max((mem_end + 0xfff) & !0xfff);
    }
    if segments.is_empty() {
        return Err(ElfError::NoLoadSegments);
    }
    if entry < min_addr || entry >= max_addr {
        return Err(ElfError::EntryOutsideImage);
    }
    Ok(Image {
        entry,
        segments,
        min_addr,
        max_addr,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    /// Build a minimal ELF64 image: one PT_LOAD at `vaddr` mapping `data`.
    fn synth_elf(entry: u64, vaddr: u64, data: &[u8], memsz_extra: u64) -> Vec<u8> {
        let mut image = vec![0u8; 0x100];
        image[..4].copy_from_slice(b"\x7fELF");
        image[4] = 2; // ELFCLASS64
        image[5] = 1; // little endian
        image[6] = 1; // EV_CURRENT
        image[16..18].copy_from_slice(&ET_EXEC.to_le_bytes());
        image[18..20].copy_from_slice(&EM_AARCH64.to_le_bytes());
        image[20..24].copy_from_slice(&1u32.to_le_bytes());
        image[24..32].copy_from_slice(&entry.to_le_bytes());
        image[32..40].copy_from_slice(&64u64.to_le_bytes()); // e_phoff
        image[52..54].copy_from_slice(&(EHDR_SIZE as u16).to_le_bytes());
        image[54..56].copy_from_slice(&(PHDR_SIZE as u16).to_le_bytes());
        image[56..58].copy_from_slice(&1u16.to_le_bytes());
        let ph = 64;
        image[ph..ph + 4].copy_from_slice(&PT_LOAD.to_le_bytes());
        image[ph + 4..ph + 8].copy_from_slice(&5u32.to_le_bytes()); // R+X
        image[ph + 8..ph + 16].copy_from_slice(&0x100u64.to_le_bytes());
        image[ph + 16..ph + 24].copy_from_slice(&vaddr.to_le_bytes());
        image[ph + 24..ph + 32].copy_from_slice(&vaddr.to_le_bytes());
        image[ph + 32..ph + 40].copy_from_slice(&(data.len() as u64).to_le_bytes());
        image[ph + 40..ph + 48].copy_from_slice(&(data.len() as u64 + memsz_extra).to_le_bytes());
        image[ph + 48..ph + 56].copy_from_slice(&0x1000u64.to_le_bytes());
        image.extend_from_slice(data);
        image
    }

    #[test]
    fn parses_a_minimal_app_elf() {
        let image = synth_elf(APP_BASE, APP_BASE, &[0xaa; 32], 0x100);
        let parsed = parse_image(&image).expect("valid synthetic ELF");
        assert_eq!(parsed.entry, APP_BASE);
        assert_eq!(parsed.segments.len(), 1);
        let seg = parsed.segments[0];
        assert_eq!(seg.vaddr, APP_BASE);
        assert_eq!(seg.filesz, 32);
        assert_eq!(seg.memsz, 0x120);
        assert_eq!(seg.bss_len(), 0x100);
        assert_eq!(seg.page_start(), APP_BASE);
        assert_eq!(seg.page_end(), APP_BASE + 0x1000);
        assert_eq!(parsed.min_addr, APP_BASE);
        assert_eq!(parsed.max_addr, APP_BASE + 0x1000);
        assert_eq!(parsed.memory_size(), 0x1000);
        assert_eq!(&seg.data[..4], &[0xaa; 4]);
    }

    #[test]
    fn accepts_sysinfo_and_files_windows() {
        for base in [SYSINFO_BASE, FILES_BASE, SETTINGS_BASE, NANO_BASE] {
            let image = synth_elf(base, base, &[0xbb; 16], 0);
            let parsed = parse_image(&image).expect("window base is inside the app window");
            assert_eq!(parsed.entry, base);
        }
    }

    #[test]
    fn rejects_wrong_elf_type() {
        let mut image = synth_elf(APP_BASE, APP_BASE, &[0; 8], 0);
        image[16..18].copy_from_slice(&3u16.to_le_bytes()); // ET_DYN
        assert_eq!(parse_image(&image).unwrap_err(), ElfError::NotExecutable);
    }

    #[test]
    fn rejects_wrong_machine() {
        let mut image = synth_elf(APP_BASE, APP_BASE, &[0; 8], 0);
        image[18..20].copy_from_slice(&62u16.to_le_bytes()); // EM_X86_64
        assert_eq!(parse_image(&image).unwrap_err(), ElfError::NotAarch64);
    }

    #[test]
    fn rejects_truncated_and_non_elf_inputs() {
        assert_eq!(parse_image(&[]).unwrap_err(), ElfError::TooSmall);
        assert_eq!(parse_image(&[0x11u8; 64]).unwrap_err(), ElfError::BadMagic);
        let image = synth_elf(APP_BASE, APP_BASE, &[0; 8], 0);
        assert_eq!(
            parse_image(&image[..100]).unwrap_err(),
            ElfError::TruncatedHeader
        );
    }

    #[test]
    fn rejects_segments_outside_the_window() {
        let low = synth_elf(0x4000_0000, 0x4000_0000, &[0; 8], 0);
        assert_eq!(
            parse_image(&low).unwrap_err(),
            ElfError::SegmentOutsideWindow
        );
        let high = synth_elf(APP_WINDOW_END, APP_WINDOW_END, &[0; 8], 0);
        assert_eq!(
            parse_image(&high).unwrap_err(),
            ElfError::SegmentOutsideWindow
        );
    }

    #[test]
    fn rejects_filesz_larger_than_memsz() {
        let mut image = synth_elf(APP_BASE, APP_BASE, &[0; 32], 0);
        let ph = 64;
        image[ph + 40..ph + 48].copy_from_slice(&8u64.to_le_bytes());
        assert_eq!(
            parse_image(&image).unwrap_err(),
            ElfError::FileLargerThanMemory
        );
    }

    #[test]
    fn rejects_entry_outside_the_image() {
        let image = synth_elf(APP_BASE + 0x2000, APP_BASE, &[0; 8], 0);
        assert_eq!(
            parse_image(&image).unwrap_err(),
            ElfError::EntryOutsideImage
        );
    }

    #[test]
    fn rejects_no_load_segments() {
        let mut image = synth_elf(APP_BASE, APP_BASE, &[0; 8], 0);
        let ph = 64;
        image[ph..ph + 4].copy_from_slice(&2u32.to_le_bytes()); // PT_DYNAMIC
        assert_eq!(parse_image(&image).unwrap_err(), ElfError::NoLoadSegments);
    }

    #[test]
    fn error_strings_are_non_empty() {
        for error in [
            ElfError::TooSmall,
            ElfError::BadMagic,
            ElfError::NotExecutable,
            ElfError::NotAarch64,
            ElfError::TruncatedHeader,
            ElfError::NoProgramHeaders,
            ElfError::FileLargerThanMemory,
            ElfError::SegmentOutsideFile,
            ElfError::SegmentOutsideWindow,
            ElfError::SegmentMisaligned,
            ElfError::NoLoadSegments,
            ElfError::EntryOutsideImage,
            ElfError::TooLarge,
        ] {
            assert!(!error.as_str().is_empty());
        }
    }
}
