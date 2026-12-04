//! Load a static x86_64 ELF kernel, collect UEFI boot data, exit boot
//! services and jump to the kernel.
//!
//! Sequence:
//!
//! 1. read `\EFI\BOOT\rkos-kernel-x86.elf` from the boot volume,
//! 2. parse the ELF64 program headers and copy every `PT_LOAD` segment to its
//!    physical address (the kernel is linked at 0x0010_0000),
//! 3. collect GOP framebuffer, UEFI memory map and ACPI RSDP,
//! 4. allocate and fill `rkos_common::X86BootInfo`,
//! 5. call `ExitBootServices` with a freshly fetched map key,
//! 6. jump to the kernel entry with `RDI = BootInfo` (see `X86BootInfo` docs).

use alloc::vec::Vec;
use core::mem::size_of;
use core::ptr;

use rkos_common::{FrameBuffer, MemoryEntry, MemoryKind, X86BootInfo};
use uefi::boot::{self, AllocateType, MemoryType, OpenProtocolAttributes, OpenProtocolParams};
use uefi::fs::{FileSystem, PathBuf};
use uefi::mem::memory_map::{MemoryDescriptor, MemoryMap, MemoryMapOwned};
use uefi::proto::console::gop::{GraphicsOutput, PixelFormat};
use uefi::table::cfg::ConfigTableEntry;
use uefi::Status;

use crate::bootlog;

/// Link address of the x86 kernel (see `crates/kernel/kernel-x86/linker.ld`).
pub const KERNEL_BASE: u64 = 0x0010_0000;
/// Upper bound for the loaded image (32 MiB).
const KERNEL_MAX_END: u64 = 0x0200_0000;
/// Largest kernel file we accept.
const MAX_KERNEL_FILE: usize = 16 * 1024 * 1024;
/// Keep BootInfo below 1 GiB so the kernel's low identity map always covers it.
const BOOTINFO_MAX_ADDR: u64 = 0x3fff_ffff;
/// Size of the raw `GetMemoryMap` buffer used right before EBS.
const EXIT_MAP_BUF: usize = 64 * 1024;

/// Why the kernel could not be started.
#[derive(Debug, Clone, Copy)]
pub struct BootError {
    pub reason: &'static str,
}

impl BootError {
    const fn new(reason: &'static str) -> Self {
        Self { reason }
    }
}

struct ElfHeader {
    entry: u64,
    phoff: u64,
    phentsize: u16,
    phnum: u16,
}

struct Segment {
    offset: u64,
    paddr: u64,
    filesz: u64,
    memsz: u64,
    executable: bool,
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

fn load_kernel_file() -> Result<Vec<u8>, BootError> {
    let fs = boot::get_image_file_system(boot::image_handle())
        .map_err(|_| BootError::new("boot volume unavailable"))?;
    let mut fs = FileSystem::new(fs);
    let path = PathBuf::from(uefi::cstr16!("\\EFI\\BOOT\\rkos-kernel-x86.elf"));
    let data = fs
        .read(&path)
        .map_err(|_| BootError::new("kernel not found: \\EFI\\BOOT\\rkos-kernel-x86.elf"))?;
    if data.len() > MAX_KERNEL_FILE {
        return Err(BootError::new("kernel image too large"));
    }
    Ok(data)
}

fn parse_elf(data: &[u8]) -> Result<(ElfHeader, Vec<Segment>), BootError> {
    if data.len() < 64 || &data[..4] != b"\x7fELF" {
        return Err(BootError::new("kernel is not a valid ELF image"));
    }
    if data[4] != 2 || data[5] != 1 {
        return Err(BootError::new("kernel ELF is not 64-bit little endian"));
    }
    let machine = read_u16(data, 18).ok_or(BootError::new("kernel ELF header truncated"))?;
    if machine != 62 {
        return Err(BootError::new("kernel ELF is not x86_64"));
    }
    let e_type = read_u16(data, 16).ok_or(BootError::new("kernel ELF header truncated"))?;
    if e_type != 2 {
        return Err(BootError::new("kernel ELF is not an executable"));
    }
    let header = ElfHeader {
        entry: read_u64(data, 24).ok_or(BootError::new("kernel ELF header truncated"))?,
        phoff: read_u64(data, 32).ok_or(BootError::new("kernel ELF header truncated"))?,
        phentsize: read_u16(data, 54).ok_or(BootError::new("kernel ELF header truncated"))?,
        phnum: read_u16(data, 56).ok_or(BootError::new("kernel ELF header truncated"))?,
    };
    if header.phentsize < 56 || header.phnum == 0 || header.phnum > 64 {
        return Err(BootError::new("kernel ELF has no usable program headers"));
    }
    if header.phoff > data.len() as u64 {
        return Err(BootError::new(
            "kernel ELF program headers are outside the file",
        ));
    }

    let mut segments = Vec::new();
    for index in 0..header.phnum as usize {
        let off = header.phoff as usize + index * header.phentsize as usize;
        let p_type = read_u32(data, off).ok_or(BootError::new("kernel ELF is truncated"))?;
        if p_type != 1 {
            continue; // only PT_LOAD
        }
        let p_flags = read_u32(data, off + 4).ok_or(BootError::new("kernel ELF is truncated"))?;
        let p_offset = read_u64(data, off + 8).ok_or(BootError::new("kernel ELF is truncated"))?;
        let p_paddr = read_u64(data, off + 24).ok_or(BootError::new("kernel ELF is truncated"))?;
        let p_filesz = read_u64(data, off + 32).ok_or(BootError::new("kernel ELF is truncated"))?;
        let p_memsz = read_u64(data, off + 40).ok_or(BootError::new("kernel ELF is truncated"))?;

        if p_filesz > p_memsz {
            return Err(BootError::new("kernel segment has filesz > memsz"));
        }
        let file_end = p_offset
            .checked_add(p_filesz)
            .ok_or(BootError::new("kernel segment offset overflows"))?;
        if file_end > data.len() as u64 {
            return Err(BootError::new("kernel segment points outside the file"));
        }
        if p_paddr < KERNEL_BASE
            || p_paddr.saturating_add(p_memsz) > KERNEL_MAX_END
            || p_paddr & 0xfff != 0
        {
            return Err(BootError::new(
                "kernel segment is outside the expected load range",
            ));
        }
        segments.push(Segment {
            offset: p_offset,
            paddr: p_paddr,
            filesz: p_filesz,
            memsz: p_memsz,
            executable: p_flags & 1 != 0,
        });
    }
    if segments.is_empty() {
        return Err(BootError::new("kernel ELF has no PT_LOAD segment"));
    }
    Ok((header, segments))
}

fn load_segments(data: &[u8], segments: &[Segment]) -> Result<(u64, u64), BootError> {
    let start = segments
        .iter()
        .map(|s| s.paddr)
        .min()
        .unwrap_or(KERNEL_BASE);
    let end = segments
        .iter()
        .map(|s| s.paddr + s.memsz)
        .max()
        .unwrap_or(start);
    let mut previous_end = start;

    for segment in segments {
        if segment.memsz == 0 {
            continue;
        }
        let alloc_start = segment.paddr & !0xfff;
        let segment_end = segment.paddr + segment.memsz;
        if alloc_start < previous_end {
            return Err(BootError::new("kernel segments overlap in memory"));
        }
        previous_end = segment_end;
        let pages = ((segment_end - alloc_start).div_ceil(4096)) as usize;
        let memory_type = if segment.executable {
            MemoryType::LOADER_CODE
        } else {
            MemoryType::LOADER_DATA
        };
        match boot::allocate_pages(AllocateType::Address(alloc_start), memory_type, pages) {
            Ok(_) => {}
            Err(err) => {
                bootlog!(
                    "allocate 0x{:x}..0x{:x} FAILED status={:?}",
                    alloc_start,
                    segment_end,
                    err.status()
                );
                return Err(BootError::new("kernel memory range is not available"));
            }
        }
        bootlog!(
            "segment 0x{:x}..0x{:x} {} pages={} filesz=0x{:x} memsz=0x{:x}",
            alloc_start,
            segment_end,
            if segment.executable { "code" } else { "data" },
            pages,
            segment.filesz,
            segment.memsz
        );

        // SAFETY: the destination was just allocated and the file bounds were
        // validated in `parse_elf`; the source is a live Vec.
        unsafe {
            let dst = segment.paddr as *mut u8;
            if segment.filesz > 0 {
                ptr::copy_nonoverlapping(
                    data.as_ptr().add(segment.offset as usize),
                    dst,
                    segment.filesz as usize,
                );
            }
            let bss = segment.memsz - segment.filesz;
            if bss > 0 {
                ptr::write_bytes(dst.add(segment.filesz as usize), 0, bss as usize);
            }
        }
    }
    Ok((start, end - start))
}

/// Query GOP for the current linear framebuffer.
fn framebuffer_info() -> Result<FrameBuffer, BootError> {
    let handle = boot::get_handle_for_protocol::<GraphicsOutput>()
        .map_err(|_| BootError::new("no GOP framebuffer"))?;
    let params = OpenProtocolParams {
        handle,
        agent: boot::image_handle(),
        controller: None,
    };
    // SAFETY: the GOP interface stays valid until ExitBootServices.
    let mut gop = unsafe {
        boot::open_protocol::<GraphicsOutput>(params, OpenProtocolAttributes::GetProtocol)
    }
    .map_err(|_| BootError::new("cannot open GOP"))?;
    let info = gop.current_mode_info();
    let format = info.pixel_format();
    if format == PixelFormat::BltOnly {
        return Err(BootError::new("GOP has no linear framebuffer (BltOnly)"));
    }
    let (width, height) = info.resolution();
    let mut fb = gop.frame_buffer();
    bootlog!(
        "GOP {}x{} stride={} px format={:?} base=0x{:x} size=0x{:x}",
        width,
        height,
        info.stride(),
        format,
        fb.as_mut_ptr() as u64,
        fb.size()
    );
    Ok(FrameBuffer {
        base: fb.as_mut_ptr() as u64,
        size: fb.size() as u64,
        width: width as u32,
        height: height as u32,
        stride: info.stride() as u32,
        // UEFI `PixelBgr` means B,G,R,X bytes in memory -> `FbFormat::Rgb32`.
        pixel_format: match format {
            PixelFormat::Rgb => 1,
            PixelFormat::Bgr => 0,
            _ => 2,
        },
    })
}

/// Find the ACPI RSDP in the UEFI configuration table (ACPI 2.0 preferred).
fn rsdp_address() -> u64 {
    uefi::system::with_config_table(|entries| {
        for entry in entries {
            if entry.guid == ConfigTableEntry::ACPI2_GUID {
                return entry.address as u64;
            }
        }
        for entry in entries {
            if entry.guid == ConfigTableEntry::ACPI_GUID {
                return entry.address as u64;
            }
        }
        0
    })
}

fn memory_kind(ty: MemoryType) -> MemoryKind {
    if ty == MemoryType::CONVENTIONAL {
        MemoryKind::Conventional
    } else if ty == MemoryType::UNUSABLE {
        MemoryKind::Bad
    } else if ty == MemoryType::MMIO || ty == MemoryType::MMIO_PORT_SPACE {
        MemoryKind::Device
    } else if ty == MemoryType::ACPI_RECLAIM || ty == MemoryType::ACPI_NON_VOLATILE {
        MemoryKind::Reclaimable
    } else if ty == MemoryType::LOADER_CODE
        || ty == MemoryType::LOADER_DATA
        || ty == MemoryType::BOOT_SERVICES_CODE
        || ty == MemoryType::BOOT_SERVICES_DATA
    {
        MemoryKind::BootServices
    } else {
        MemoryKind::Reserved
    }
}

fn push_piece(
    entries: &mut [MemoryEntry],
    count: &mut usize,
    base: u64,
    len: u64,
    kind: MemoryKind,
) {
    if len == 0 || *count >= entries.len() {
        return;
    }
    entries[*count] = MemoryEntry {
        base,
        len,
        kind,
        attributes: if kind == MemoryKind::Device { 1 } else { 0 },
    };
    *count += 1;
}

/// Append `[base, base+len)` cut by the kernel and BootInfo ranges.
fn add_split(
    entries: &mut [MemoryEntry],
    count: &mut usize,
    base: u64,
    len: u64,
    kind: MemoryKind,
    cuts: &[(u64, u64, MemoryKind); 2],
) {
    let mut start = base;
    let end = base.saturating_add(len);
    for &(cut_base, cut_len, cut_kind) in cuts {
        let cut_end = cut_base.saturating_add(cut_len);
        if cut_len == 0 || cut_end <= start || cut_base >= end {
            continue;
        }
        if start < cut_base {
            push_piece(entries, count, start, cut_base - start, kind);
        }
        let overlap_start = start.max(cut_base);
        let overlap_end = end.min(cut_end);
        if overlap_start < overlap_end {
            push_piece(
                entries,
                count,
                overlap_start,
                overlap_end - overlap_start,
                cut_kind,
            );
        }
        start = overlap_end;
    }
    if start < end {
        push_piece(entries, count, start, end - start, kind);
    }
}

fn fill_memory_map(
    boot: &mut X86BootInfo,
    map: &MemoryMapOwned,
    kernel_base: u64,
    kernel_size: u64,
    bootinfo_base: u64,
    bootinfo_size: u64,
) {
    let mut cuts = [
        (kernel_base, kernel_size, MemoryKind::Kernel),
        (bootinfo_base, bootinfo_size, MemoryKind::Reserved),
    ];
    // Sort by base so `add_split` can walk the intervals in order.
    if cuts[0].0 > cuts[1].0 {
        cuts.swap(0, 1);
    }
    let mut count = 0usize;
    for desc in map.entries() {
        let base = desc.phys_start;
        let len = desc.page_count.saturating_mul(4096);
        let kind = memory_kind(desc.ty);
        add_split(
            &mut boot.memory_map.entries,
            &mut count,
            base,
            len,
            kind,
            &cuts,
        );
    }
    boot.memory_map.count = count;
    boot.memory_map.descriptor_size = map.meta().desc_size;
}

/// Allocate and populate the BootInfo structure.
fn build_boot_info(
    kernel_base: u64,
    kernel_size: u64,
    rsdp: u64,
    framebuffer: FrameBuffer,
) -> Result<(u64, *mut X86BootInfo), BootError> {
    // Prefer a page below 1 GiB (always covered by the kernel's low identity
    // map), but fall back to any free page: the kernel copies the structure
    // onto its stack before it switches CR3.
    let allocation = boot::allocate_pages(
        AllocateType::MaxAddress(BOOTINFO_MAX_ADDR),
        MemoryType::LOADER_DATA,
        1,
    )
    .or_else(|_| boot::allocate_pages(AllocateType::AnyPages, MemoryType::LOADER_DATA, 1))
    .map_err(|_| BootError::new("cannot allocate BootInfo memory"))?;
    let address = allocation.as_ptr() as u64;

    let mut boot = X86BootInfo::new();
    boot.kernel_base = kernel_base;
    boot.kernel_size = kernel_size;
    boot.rsdp = rsdp;
    boot.framebuffer = framebuffer;
    boot.panel_rotation = 0; // M1: DE/compositor rotation is P1.

    let cmdline = b"rkos x86_64 M1";
    let n = cmdline.len().min(boot.cmdline.len());
    boot.cmdline[..n].copy_from_slice(&cmdline[..n]);
    boot.cmdline_len = n as u32;

    // The map is captured after the BootInfo allocation, so the bootinfo page
    // is already accounted for; `add_split` marks it Reserved.
    if let Ok(map) = boot::memory_map(MemoryType::LOADER_DATA) {
        fill_memory_map(
            &mut boot,
            &map,
            kernel_base,
            kernel_size,
            address,
            size_of::<X86BootInfo>() as u64,
        );
    } else {
        bootlog!("WARNING: GetMemoryMap failed, BootInfo has an empty map");
    }

    bootlog!(
        "BootInfo @0x{:x} size={} memregions={} fb={}x{} fb_base=0x{:x} rsdp=0x{:x}",
        address,
        size_of::<X86BootInfo>(),
        boot.memory_map.count,
        boot.framebuffer.width,
        boot.framebuffer.height,
        boot.framebuffer.base,
        boot.rsdp
    );

    // SAFETY: one page was allocated (>= size_of::<X86BootInfo>()) and is
    // page-aligned; X86BootInfo is plain repr(C) data.
    let ptr = address as *mut X86BootInfo;
    unsafe {
        ptr::write(ptr, boot);
    }
    Ok((address, ptr))
}

/// Exit boot services with a freshly fetched memory-map key.
///
/// # Safety
/// All boot-services resources must be ready to become invalid.
unsafe fn exit_boot_services_raw() -> Result<(), Status> {
    let table = uefi::table::system_table_raw().ok_or(Status::UNSUPPORTED)?;
    // SAFETY: the system table is live until ExitBootServices succeeds.
    let bt = unsafe { (*table.as_ptr()).boot_services };
    if bt.is_null() {
        return Err(Status::UNSUPPORTED);
    }

    let buffer = match boot::allocate_pool(MemoryType::LOADER_DATA, EXIT_MAP_BUF) {
        Ok(buffer) => buffer,
        Err(err) => {
            bootlog!("exit map allocation failed status={:?}", err.status());
            return Err(err.status());
        }
    };
    let image = boot::image_handle().as_ptr();
    let mut last = Status::ABORTED;
    for attempt in 1..=3 {
        let mut size = EXIT_MAP_BUF;
        let mut key = 0usize;
        let mut desc_size = 0usize;
        let mut desc_version = 0u32;
        // SAFETY: raw firmware call with a 64 KiB buffer; the key belongs to
        // this exact map state.
        let status = unsafe {
            ((*bt).get_memory_map)(
                &mut size,
                buffer.as_ptr().cast::<MemoryDescriptor>(),
                &mut key,
                &mut desc_size,
                &mut desc_version,
            )
        };
        if !status.is_success() {
            bootlog!("GetMemoryMap failed status={:?}", status);
            last = status;
            continue;
        }
        bootlog!(
            "ExitBootServices try={} map={}B desc={} key=0x{:x}",
            attempt,
            size,
            desc_size,
            key
        );
        // SAFETY: no boot-services allocation happened between GetMemoryMap
        // and this call, so `key` is current.
        let status = unsafe { ((*bt).exit_boot_services)(image, key) };
        if status.is_success() {
            return Ok(());
        }
        bootlog!("ExitBootServices FAILED status={:?}", status);
        last = status;
    }
    Err(last)
}

/// Jump into the kernel with `RDI = BootInfo`.
///
/// # Safety
/// Boot services must be gone, the kernel loaded, and `entry`/`bootinfo`
/// mapped identity.
unsafe fn jump_to_kernel(entry: u64, bootinfo: u64, kernel_size: u64) -> ! {
    crate::serial::_print(format_args!(
        "[boot] jumping to kernel entry=0x{:016x} bootinfo=0x{:016x} size={} KiB\n",
        entry,
        bootinfo,
        kernel_size / 1024
    ));
    // SAFETY: caller guarantees the target and BootInfo are valid; interrupts
    // are masked so no firmware handler can run after EBS.
    unsafe {
        core::arch::asm!(
            "cli",
            "jmp {}",
            in(reg) entry,
            in("rdi") bootinfo,
            in("rsi") 0u64,
            options(noreturn)
        );
    }
}

/// Load the kernel and hand over. Returns only on failure before
/// `ExitBootServices`.
pub fn boot_kernel() -> Result<(), BootError> {
    let data = load_kernel_file()?;
    bootlog!("kernel file {} bytes", data.len());
    let (header, segments) = parse_elf(&data)?;
    bootlog!(
        "ELF ok entry=0x{:x} segments={} phnum={}",
        header.entry,
        segments.len(),
        header.phnum
    );
    let (kernel_base, kernel_size) = load_segments(&data, &segments)?;
    bootlog!(
        "kernel loaded base=0x{:x} size=0x{:x} end=0x{:x}",
        kernel_base,
        kernel_size,
        kernel_base + kernel_size
    );
    let entry = header.entry;
    if entry < kernel_base || entry >= kernel_base + kernel_size {
        return Err(BootError::new("kernel entry point is outside the image"));
    }
    drop(data);
    drop(segments);

    let framebuffer = framebuffer_info()?;
    let rsdp = rsdp_address();
    bootlog!("RSDP={}0x{:x}", if rsdp == 0 { "none " } else { "" }, rsdp);

    let (bootinfo_address, _bootinfo) =
        build_boot_info(kernel_base, kernel_size, rsdp, framebuffer)?;
    bootlog!("entry point 0x{:x}", entry);

    // SAFETY: all kernel/BootInfo data is in RAM, and we no longer need any
    // boot-services protocol or allocation.
    match unsafe { exit_boot_services_raw() } {
        Ok(()) => {
            crate::serial::_print(format_args!("[boot] ExitBootServices ok, kernel handoff\n"))
        }
        Err(status) => {
            bootlog!("ExitBootServices -> Err({:?})", status);
            return Err(BootError::new("ExitBootServices failed"));
        }
    }

    // SAFETY: boot services are gone; the loader must not touch UEFI again.
    unsafe { jump_to_kernel(entry, bootinfo_address, kernel_size) }
}
