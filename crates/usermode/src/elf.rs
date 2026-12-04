//! Defensive ELF64 loader for AArch64 user binaries.
//!
//! Supported:
//! * `ET_EXEC` (fixed addresses) and `ET_DYN` (static PIE, no interpreter),
//! * `EM_AARCH64`, little endian, 64-bit,
//! * `PT_LOAD` with page-granular mapping and `p_flags` R/W/X,
//! * zeroed BSS,
//! * `R_AARCH64_RELATIVE` relocations from `.rela.dyn` (applied with
//!   `bias + addend`).
//!
//! Everything else is rejected with [`Errno::NoExec`]:
//! `PT_INTERP`, non-AArch64 or 32-bit files, truncated headers, `p_filesz >
//! p_memsz`, unsupported relocation types (including `IRELATIVE`, `ABS64`,
//! `GLOB_DAT`, `JUMP_SLOT`), and any `DT_REL`/`DT_JMPREL` table.
//!
//! The loader never dereferences a pointer from the file directly: every
//! offset is bounds checked against the image slice, and every loaded address
//! is validated against the user window and mapped through [`UserSpace`].

use alloc::vec::Vec;

use rkos_linux_abi::Errno;

use crate::space::{MapFlags, UserSpace, PAGE_SIZE, USER_MAX, USER_MIN};

/// AArch64 machine number.
pub const EM_AARCH64: u16 = 183;
/// Fixed-address executable.
pub const ET_EXEC: u16 = 2;
/// Position-independent executable (static PIE).
pub const ET_DYN: u16 = 3;

/// Default load bias for static PIE binaries (4 MiB, below the MMIO window).
pub const DEFAULT_PIE_BIAS: u64 = 0x0000_0000_0040_0000;

/// Largest ELF file accepted (256 MiB).
pub const MAX_IMAGE_SIZE: u64 = 256 * 1024 * 1024;
/// Largest single segment accepted (128 MiB).
pub const MAX_SEGMENT_SIZE: u64 = 128 * 1024 * 1024;
/// Largest number of pages a single load may map (256 MiB at 4 KiB).
pub const MAX_PAGES: usize = 65536;
/// Largest `.rela.dyn` table accepted.
pub const MAX_RELA_SIZE: u64 = 16 * 1024 * 1024;

const PT_LOAD: u32 = 1;
const PT_DYNAMIC: u32 = 2;
const PT_INTERP: u32 = 3;

const PF_X: u32 = 1;
const PF_W: u32 = 2;

const DT_NULL: i64 = 0;
const DT_PLTRELSZ: i64 = 2;
const DT_RELA: i64 = 7;
const DT_RELASZ: i64 = 8;
const DT_RELAENT: i64 = 9;
const DT_REL: i64 = 17;
const DT_RELSZ: i64 = 18;
const DT_PLTREL: i64 = 20;
const DT_JMPREL: i64 = 23;

const R_AARCH64_NONE: u32 = 0;
const R_AARCH64_RELATIVE: u32 = 1027;

/// Candidate load biases tried for `ET_DYN` (page aligned).
const PIE_CANDIDATES: &[u64] = &[
    0x0000_0000_0040_0000, // 4 MiB
    0x0000_0000_0400_0000, // 64 MiB
    0x0000_0000_1000_0000, // 256 MiB
    0x0000_0000_3000_0000, // 768 MiB
    0x0000_0001_0000_0000, // 4 GiB (free if RAM identity ends below)
    0x0000_0010_0000_0000, // 64 GiB
    0x0000_0020_0000_0000, // 128 GiB
];

/// Result of a successful ELF load.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoadedImage {
    /// Runtime entry point (`bias + e_entry`).
    pub entry: u64,
    /// Load bias added to every link-time virtual address.
    pub bias: u64,
    /// Lowest mapped page.
    pub load_min: u64,
    /// End of the highest mapped page (exclusive).
    pub load_max: u64,
    /// Runtime address of the program header table, or 0 if not mapped.
    pub phdr: u64,
    /// Size of one program header entry.
    pub phent: u16,
    /// Number of program header entries.
    pub phnum: u16,
    /// `ET_EXEC` or `ET_DYN`.
    pub e_type: u16,
}

#[derive(Clone, Copy, Debug)]
struct Header {
    e_type: u16,
    e_entry: u64,
    e_phoff: u64,
    e_phentsize: u16,
    e_phnum: u16,
}

#[derive(Clone, Copy, Debug)]
struct ProgramHeader {
    p_type: u32,
    p_flags: u32,
    p_offset: u64,
    p_vaddr: u64,
    p_filesz: u64,
    p_memsz: u64,
}

#[derive(Clone, Copy, Debug)]
struct PageMapping {
    va: u64,
    flags: MapFlags,
}

fn slice_at(image: &[u8], offset: usize, len: usize) -> Result<&[u8], Errno> {
    offset
        .checked_add(len)
        .and_then(|end| image.get(offset..end))
        .ok_or(Errno::NoExec)
}

fn u16_at(image: &[u8], offset: usize) -> Result<u16, Errno> {
    let bytes = slice_at(image, offset, 2)?;
    Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn u32_at(image: &[u8], offset: usize) -> Result<u32, Errno> {
    let bytes = slice_at(image, offset, 4)?;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn u64_at(image: &[u8], offset: usize) -> Result<u64, Errno> {
    let bytes = slice_at(image, offset, 8)?;
    let mut value = [0u8; 8];
    value.copy_from_slice(bytes);
    Ok(u64::from_le_bytes(value))
}

fn parse_header(image: &[u8]) -> Result<Header, Errno> {
    if image.len() < 64 || image.len() as u64 > MAX_IMAGE_SIZE {
        return Err(Errno::NoExec);
    }
    let ident = &image[..16];
    if &ident[..4] != b"\x7fELF" || ident[4] != 2 || ident[5] != 1 || ident[6] != 1 {
        return Err(Errno::NoExec);
    }
    let e_type = u16_at(image, 16)?;
    let e_machine = u16_at(image, 18)?;
    if e_machine != EM_AARCH64 || (e_type != ET_EXEC && e_type != ET_DYN) {
        return Err(Errno::NoExec);
    }
    let e_entry = u64_at(image, 24)?;
    let e_phoff = u64_at(image, 32)?;
    let e_phentsize = u16_at(image, 54)?;
    let e_phnum = u16_at(image, 56)?;
    if e_phentsize as usize != 56 || e_phnum == 0 || e_phnum > 64 {
        rkos_log::logln!(
            "um: elf bad phdr phent={} phnum={}",
            e_phentsize,
            e_phnum
        );
        return Err(Errno::NoExec);
    }
    // e_phoff + e_phnum * 56 must be inside the file.
    let table_size = e_phnum as u64 * 56;
    let end = e_phoff.checked_add(table_size).ok_or(Errno::NoExec)?;
    if end > image.len() as u64 {
        rkos_log::logln!("um: elf phdr table end={} len={}", end, image.len());
        return Err(Errno::NoExec);
    }
    Ok(Header {
        e_type,
        e_entry,
        e_phoff,
        e_phentsize,
        e_phnum,
    })
}

fn parse_program_headers(image: &[u8], header: &Header) -> Result<Vec<ProgramHeader>, Errno> {
    let mut headers = Vec::new();
    headers
        .try_reserve(header.e_phnum as usize)
        .map_err(|_| Errno::NoMem)?;
    let base = usize::try_from(header.e_phoff).map_err(|_| Errno::NoExec)?;
    for index in 0..header.e_phnum as usize {
        let offset = base
            .checked_add(index * header.e_phentsize as usize)
            .ok_or(Errno::NoExec)?;
        let p_type = u32_at(image, offset)?;
        let p_flags = u32_at(image, offset + 4)?;
        let p_offset = u64_at(image, offset + 8)?;
        let p_vaddr = u64_at(image, offset + 16)?;
        let p_filesz = u64_at(image, offset + 32)?;
        let p_memsz = u64_at(image, offset + 40)?;
        let entry = ProgramHeader {
            p_type,
            p_flags,
            p_offset,
            p_vaddr,
            p_filesz,
            p_memsz,
        };
        if p_type == PT_INTERP {
            // Static binaries only; a dynamic loader is not implemented.
            return Err(Errno::NoExec);
        }
        if p_type == PT_LOAD || p_type == PT_DYNAMIC {
            if p_filesz > p_memsz {
                return Err(Errno::NoExec);
            }
            let file_end = p_offset.checked_add(p_filesz).ok_or(Errno::NoExec)?;
            if file_end > image.len() as u64 {
                return Err(Errno::NoExec);
            }
            p_vaddr.checked_add(p_memsz).ok_or(Errno::NoExec)?;
        }
        if p_type == PT_LOAD && p_memsz > MAX_SEGMENT_SIZE {
            return Err(Errno::NoMem);
        }
        headers.push(entry);
    }
    if !headers.iter().any(|p| p.p_type == PT_LOAD) {
        return Err(Errno::NoExec);
    }
    Ok(headers)
}

fn load_span(headers: &[ProgramHeader]) -> Result<(u64, u64), Errno> {
    let mut min = u64::MAX;
    let mut max = 0u64;
    for header in headers.iter().filter(|p| p.p_type == PT_LOAD) {
        if header.p_memsz == 0 {
            continue;
        }
        min = min.min(header.p_vaddr);
        max = max.max(
            header
                .p_vaddr
                .checked_add(header.p_memsz)
                .ok_or(Errno::NoExec)?,
        );
    }
    if min == u64::MAX {
        return Err(Errno::NoExec);
    }
    let min = min & !(PAGE_SIZE - 1);
    let max = (max + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
    Ok((min, max))
}

fn choose_bias(
    space: &UserSpace,
    e_type: u16,
    min: u64,
    max: u64,
    requested: Option<u64>,
) -> Result<u64, Errno> {
    let span = max.checked_sub(min).ok_or(Errno::NoExec)?;
    if span == 0 {
        return Err(Errno::NoExec);
    }
    let candidate_ok = |bias: u64| -> bool {
        if bias & (PAGE_SIZE - 1) != 0 {
            return false;
        }
        let start = match bias.checked_add(min) {
            Some(value) => value,
            None => return false,
        };
        let end = match start.checked_add(span) {
            Some(value) => value,
            None => return false,
        };
        start >= USER_MIN && end <= USER_MAX && space.region_is_free(start, span)
    };
    match e_type {
        ET_EXEC => {
            if candidate_ok(0) {
                Ok(0)
            } else {
                Err(Errno::NoExec)
            }
        }
        ET_DYN => {
            if let Some(bias) = requested {
                return if candidate_ok(bias) {
                    Ok(bias)
                } else {
                    Err(Errno::NoMem)
                };
            }
            for &bias in PIE_CANDIDATES {
                if candidate_ok(bias) {
                    return Ok(bias);
                }
            }
            Err(Errno::NoMem)
        }
        _ => Err(Errno::NoExec),
    }
}

fn segment_flags(header: &ProgramHeader) -> MapFlags {
    MapFlags {
        kind: crate::space::MemKind::Normal,
        executable: header.p_flags & PF_X != 0,
        user: true,
        writable: header.p_flags & PF_W != 0,
    }
}

fn collect_pages(headers: &[ProgramHeader], bias: u64) -> Result<Vec<PageMapping>, Errno> {
    let mut pages: Vec<PageMapping> = Vec::new();
    let mut total = 0u64;
    for header in headers.iter().filter(|p| p.p_type == PT_LOAD) {
        if header.p_memsz == 0 {
            continue;
        }
        total = total.checked_add(header.p_memsz).ok_or(Errno::NoMem)?;
        if total > MAX_SEGMENT_SIZE * 2 {
            return Err(Errno::NoMem);
        }
        let start = bias.checked_add(header.p_vaddr).ok_or(Errno::NoExec)?;
        let end = start.checked_add(header.p_memsz).ok_or(Errno::NoExec)?;
        let page_start = start & !(PAGE_SIZE - 1);
        let page_end = (end + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
        let count = ((page_end - page_start) / PAGE_SIZE) as usize;
        if pages.len().saturating_add(count) > MAX_PAGES {
            return Err(Errno::NoMem);
        }
        let flags = segment_flags(header);
        pages.try_reserve(count).map_err(|_| Errno::NoMem)?;
        let mut page = page_start;
        while page < page_end {
            pages.push(PageMapping { va: page, flags });
            page += PAGE_SIZE;
        }
    }
    pages.sort_by_key(|page| page.va);
    Ok(pages)
}

fn map_pages(space: &mut UserSpace, pages: &[PageMapping]) -> Result<(), Errno> {
    let mut index = 0usize;
    let mut mapped: Vec<u64> = Vec::new();
    mapped
        .try_reserve(pages.len().min(1024))
        .map_err(|_| Errno::NoMem)?;
    while index < pages.len() {
        let va = pages[index].va;
        let mut flags = pages[index].flags;
        index += 1;
        while index < pages.len() && pages[index].va == va {
            flags = flags.merged(pages[index].flags);
            index += 1;
        }
        if let Err(error) = space.map(va, PAGE_SIZE, flags) {
            rkos_log::logln!("um: elf map {:#x} failed: {:?}", va, error);
            for &page in &mapped {
                let _ = space.unmap_page(page);
            }
            return Err(error.errno());
        }
        mapped.push(va);
    }
    Ok(())
}

fn copy_segments(
    space: &mut UserSpace,
    image: &[u8],
    headers: &[ProgramHeader],
    bias: u64,
) -> Result<(), Errno> {
    for header in headers.iter().filter(|p| p.p_type == PT_LOAD) {
        let vaddr = bias.checked_add(header.p_vaddr).ok_or(Errno::NoExec)?;
        if header.p_filesz > 0 {
            let offset = usize::try_from(header.p_offset).map_err(|_| Errno::NoExec)?;
            let size = usize::try_from(header.p_filesz).map_err(|_| Errno::NoExec)?;
            let data = slice_at(image, offset, size)?;
            space
                .write_bytes(vaddr, data)
                .map_err(|error| error.errno())?;
        }
        if header.p_memsz > header.p_filesz {
            let start = vaddr.checked_add(header.p_filesz).ok_or(Errno::NoExec)?;
            let mut remaining = header.p_memsz - header.p_filesz;
            let zeros = [0u8; PAGE_SIZE as usize];
            while remaining > 0 {
                let n = core::cmp::min(remaining, PAGE_SIZE) as usize;
                space
                    .write_bytes(
                        start + (header.p_memsz - header.p_filesz - remaining),
                        &zeros[..n],
                    )
                    .map_err(|error| error.errno())?;
                remaining -= n as u64;
            }
        }
    }
    Ok(())
}

/// Apply `R_AARCH64_RELATIVE` entries from `DT_RELA`.
fn apply_relocations(
    space: &mut UserSpace,
    headers: &[ProgramHeader],
    bias: u64,
) -> Result<(), Errno> {
    let Some(dynamic) = headers.iter().find(|p| p.p_type == PT_DYNAMIC) else {
        return Ok(());
    };
    if dynamic.p_filesz == 0 {
        return Ok(());
    }
    let dyn_addr = bias.checked_add(dynamic.p_vaddr).ok_or(Errno::NoExec)?;
    let mut rela_addr = 0u64;
    let mut rela_size = 0u64;
    let mut rela_ent = 0u64;
    let entries = dynamic.p_filesz / 16;
    for index in 0..entries {
        let at = dyn_addr.checked_add(index * 16).ok_or(Errno::NoExec)?;
        let tag = space.read_u64(at).map_err(|_| Errno::Fault)? as i64;
        let value = space.read_u64(at + 8).map_err(|_| Errno::Fault)?;
        match tag {
            DT_NULL => break,
            DT_RELA => rela_addr = value,
            DT_RELASZ => rela_size = value,
            DT_RELAENT => rela_ent = value,
            DT_REL | DT_RELSZ | DT_JMPREL | DT_PLTRELSZ | DT_PLTREL => {
                if value != 0 {
                    return Err(Errno::NoExec);
                }
            }
            _ => {}
        }
    }
    if rela_size == 0 {
        return Ok(());
    }
    if rela_addr == 0 || rela_size > MAX_RELA_SIZE || rela_size % 24 != 0 {
        return Err(Errno::NoExec);
    }
    if rela_ent != 0 && rela_ent != 24 {
        return Err(Errno::NoExec);
    }
    let table = bias.checked_add(rela_addr).ok_or(Errno::NoExec)?;
    let count = rela_size / 24;
    for index in 0..count {
        let at = table.checked_add(index * 24).ok_or(Errno::NoExec)?;
        let r_offset = space.read_u64(at).map_err(|_| Errno::Fault)?;
        let r_info = space.read_u64(at + 8).map_err(|_| Errno::Fault)?;
        let r_addend = space.read_u64(at + 16).map_err(|_| Errno::Fault)? as i64;
        let kind = (r_info & 0xffff_ffff) as u32;
        match kind {
            R_AARCH64_NONE => {}
            R_AARCH64_RELATIVE => {
                let target = bias.checked_add(r_offset).ok_or(Errno::NoExec)?;
                let end = target.checked_add(8).ok_or(Errno::NoExec)?;
                if target < USER_MIN || end > USER_MAX {
                    return Err(Errno::NoExec);
                }
                let value = (bias as i64).wrapping_add(r_addend) as u64;
                space.write_u64(target, value).map_err(|_| Errno::Fault)?;
            }
            _ => return Err(Errno::NoExec),
        }
    }
    Ok(())
}

fn runtime_phdr(headers: &[ProgramHeader], header: &Header, bias: u64) -> u64 {
    let table_size = header.e_phnum as u64 * header.e_phentsize as u64;
    let table_end = match header.e_phoff.checked_add(table_size) {
        Some(value) => value,
        None => return 0,
    };
    for segment in headers.iter().filter(|p| p.p_type == PT_LOAD) {
        let file_end = match segment.p_offset.checked_add(segment.p_filesz) {
            Some(value) => value,
            None => continue,
        };
        if header.e_phoff >= segment.p_offset && table_end <= file_end {
            let offset_in_segment = header.e_phoff - segment.p_offset;
            return bias
                .saturating_add(segment.p_vaddr)
                .saturating_add(offset_in_segment);
        }
    }
    0
}

/// Load an ELF image into `space`.
///
/// On success the entry point and the auxiliary-vector data are returned. The
/// caller still has to create a stack ([`crate::stack::setup`]) and a
/// [`crate::context::UserContext`].
///
/// On failure partially mapped pages may remain; drop or [`UserSpace::destroy`]
/// the address space.
pub fn load(space: &mut UserSpace, image: &[u8]) -> Result<LoadedImage, Errno> {
    load_at(space, image, None)
}

/// Like [`load`], but lets tests deterministically select the PIE bias.
pub fn load_at(
    space: &mut UserSpace,
    image: &[u8],
    requested_bias: Option<u64>,
) -> Result<LoadedImage, Errno> {
    let header = parse_header(image)?;
    let headers = parse_program_headers(image, &header)?;
    let (min, max) = load_span(&headers)?;
    let bias = choose_bias(space, header.e_type, min, max, requested_bias)?;
    let pages = match collect_pages(&headers, bias) {
        Ok(pages) => pages,
        Err(error) => {
            rkos_log::logln!("um: elf collect failed: {:?}", error);
            return Err(error);
        }
    };
    if let Err(error) = map_pages(space, &pages) {
        rkos_log::logln!("um: elf map_pages failed: {:?}", error);
        return Err(error);
    }
    if let Err(error) = copy_segments(space, image, &headers, bias) {
        rkos_log::logln!("um: elf copy failed: {:?}", error);
        return Err(error);
    }
    if let Err(error) = apply_relocations(space, &headers, bias) {
        rkos_log::logln!("um: elf reloc failed: {:?}", error);
        return Err(error);
    }

    // Flush the I-cache for executable pages; the data was just written by the
    // kernel into physical frames that may have been used before.
    for page in &pages {
        if page.flags.executable {
            space.flush_icache(page.va, PAGE_SIZE);
        }
    }

    let entry = bias.checked_add(header.e_entry).ok_or(Errno::NoExec)?;
    if entry < USER_MIN || entry >= USER_MAX {
        return Err(Errno::NoExec);
    }
    match space.walk(entry) {
        Some(walk) if walk.is_user() && walk.is_executable() => {}
        other => {
            rkos_log::logln!(
                "um: elf entry {:#x} invalid: user={} exec={}",
                entry,
                other.map(|w| w.is_user()).unwrap_or(false),
                other.map(|w| w.is_executable()).unwrap_or(false)
            );
            return Err(Errno::NoExec);
        }
    }

    let load_min = pages.iter().map(|p| p.va).min().unwrap_or(0);
    let load_max = pages.iter().map(|p| p.va + PAGE_SIZE).max().unwrap_or(0);
    Ok(LoadedImage {
        entry,
        bias,
        load_min,
        load_max,
        phdr: runtime_phdr(&headers, &header, bias),
        phent: header.e_phentsize,
        phnum: header.e_phnum,
        e_type: header.e_type,
    })
}
