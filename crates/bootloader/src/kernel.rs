//! Load the bare-metal rkos kernel ELF from the ESP and hand over control.
//!
//! The sequence follows the usual UEFI OS-loader pattern:
//!
//! 1. read `\EFI\BOOT\rkos-kernel.elf` through the image's Simple File System,
//! 2. parse the ELF64 program headers and copy every `PT_LOAD` segment to its
//!    physical address (kernel is linked at `0x4020_0000`),
//! 3. build a [`rkos_common::BootInfo`] in a dedicated page allocation,
//! 4. clean the data caches, call `ExitBootServices`, disable the MMU and jump
//!    to the kernel entry point with `x0 = BootInfo`, `x1 = entry`.
//!
//! After `ExitBootServices` no UEFI service (allocation, console, protocol)
//! may be used. All error handling therefore happens before that point.

use alloc::vec::Vec;
use core::mem::size_of;
use core::ptr;

use crate::bootlog::boot;
use rkos_common::{BootInfo, FrameBuffer, MemoryEntry, MemoryKind};
use rkos_terminal::io::TextIo;
use uefi::boot::{self, AllocateType, MemoryType, OpenProtocolAttributes, OpenProtocolParams};
use uefi::fs::{FileSystem, PathBuf};
use uefi::mem::memory_map::{MemoryDescriptor, MemoryMap, MemoryMapOwned};
use uefi::proto::console::gop::{GraphicsOutput, PixelFormat};
use uefi::proto::loaded_image::LoadedImage;
use uefi::Status;

// Low-RAM handoff trampoline. The UEFI image can be loaded at a high virtual
// address (seen on macOS/HVF: 0x13c750000). Once the MMU is switched off the
// next instruction fetch uses the PC as a physical address, so the code that
// performs the switch must itself live in low identity-mapped RAM. This stub
// is copied to a page below 4 GiB at runtime; the two `.quad` slots are
// patched with BootInfo and the kernel entry point.
core::arch::global_asm!(
    r#"
.section .text.rkos_handoff, "ax"
.global rkos_handoff_start
rkos_handoff_start:
    msr daifset, #0xf
    ldr x0, 2f
    ldr x1, 3f
    mrs x3, sctlr_el1
    bic x3, x3, #1
    bic x3, x3, #4
    bic x3, x3, #4096
    msr sctlr_el1, x3
    isb
    /* 'J' after MMU/caches are off: proves the low-RAM stub executes. */
    movz x6, #0x0900, lsl #16
1:
    ldr w7, [x6, #0x18]
    tbnz w7, #5, 1b
    mov w7, #'J'
    str w7, [x6]
    br x1
    .balign 8
2:
.global rkos_handoff_bootinfo
rkos_handoff_bootinfo:
    .quad 0
3:
.global rkos_handoff_entry
rkos_handoff_entry:
    .quad 0
.global rkos_handoff_end
rkos_handoff_end:

/* MMU-on variant. If the firmware started us on EL2 (UTM/QEMU with
   virtualization=on), drop to EL1 first: configure HCR_EL2, FP/SIMD access,
   the EL1 physical timer, ELR/SPSR and eret to the low-RAM "el1" label. The
   kernel then adopts/rebuilds the EL1 identity map as usual. */
.global rkos_handoff_on_start
rkos_handoff_on_start:
    msr daifset, #0xf
    ldr x0, 2f
    ldr x1, 3f
    mrs x2, currentel
    lsr x2, x2, #2
    cmp x2, #2
    b.ne 4f

    /* EL2 -> EL1 */
    mrs x3, hcr_el2
    mov x4, #0x80000000      /* RW = 1: EL1 is AArch64 */
    orr x3, x3, x4
    mov x4, #0x38            /* IMO|FMO|AMO = 1: route IRQ/FIQ/SError to EL1 */
    orr x3, x3, x4
    mov x4, #0x08000000      /* TGE = 0 */
    bic x3, x3, x4
    mov x4, #0x04000000      /* TVM = 0: EL1 may write SCTLR/TTBR */
    bic x3, x3, x4
    msr hcr_el2, x3

    mrs x3, cpacr_el1
    mov x4, #0x00300000      /* FPEN = 0b11 */
    orr x3, x3, x4
    msr cpacr_el1, x3

    mrs x3, cnthctl_el2
    orr x3, x3, #3           /* EL1PCTEN|EL1PCEN: EL1 physical timer/counter */
    msr cnthctl_el2, x3

    /* EL1 starts with its own MMU/caches off; the kernel builds and enables
       its identity map in mmu::init. */
    mrs x3, sctlr_el1
    bic x3, x3, #1
    bic x3, x3, #4
    bic x3, x3, #4096
    msr sctlr_el1, x3
    isb

    mov x3, #0x3c5          /* SPSR_EL2: EL1h, DAIF masked */
    msr spsr_el2, x3
    msr sp_el1, xzr         /* kernel installs its own stack in _start */
    adr x3, 5f              /* low-RAM EL1 resume address (PA == VA) */
    msr elr_el2, x3
    eret

5:
    movz x6, #0x0900, lsl #16
6:
    ldr w7, [x6, #0x18]
    tbnz w7, #5, 6b
    mov w7, #'K'
    str w7, [x6]
    br x1

4:
    movz x6, #0x0900, lsl #16
7:
    ldr w7, [x6, #0x18]
    tbnz w7, #5, 7b
    mov w7, #'K'
    str w7, [x6]
    br x1
    .balign 8
2:
.global rkos_handoff_on_bootinfo
rkos_handoff_on_bootinfo:
    .quad 0
3:
.global rkos_handoff_on_entry
rkos_handoff_on_entry:
    .quad 0
.global rkos_handoff_on_end
rkos_handoff_on_end:
"#
);

extern "C" {
    static rkos_handoff_start: u8;
    static rkos_handoff_end: u8;
    static rkos_handoff_bootinfo: u8;
    static rkos_handoff_entry: u8;
    static rkos_handoff_on_start: u8;
    static rkos_handoff_on_end: u8;
    static rkos_handoff_on_bootinfo: u8;
    static rkos_handoff_on_entry: u8;
}

/// Link address of the kernel (see `crates/kernel/kernel-boot/boot.ld`).
pub const KERNEL_BASE: u64 = 0x4020_0000;
/// Upper bound for the loaded image (32 MiB): the kernel's `.bss` currently
/// holds an 8 MiB heap plus the 3 MiB ramfb backing store.
const KERNEL_MAX_END: u64 = KERNEL_BASE + 64 * 1024 * 1024;
/// Maximum size of the kernel file we are willing to read (32 MiB).
const MAX_KERNEL_FILE: usize = 32 * 1024 * 1024;
/// Maximum size of the RKPK system package (16 MiB).
const MAX_PACKAGE_FILE: usize = 16 * 1024 * 1024;
/// Page-table pool / app window starts at 0x5000_0000; keep the system package
/// and the BootInfo below it so the kernel can load app images there later.
const APP_WINDOW_START: u64 = 0x5000_0000;
/// Pages reserved for the BootInfo structure (one page would suffice).
const BOOTINFO_PAGES: usize = 2;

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

/// 64-bit ELF header fields we care about.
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
    /// PF_X: allocate as LOADER_CODE so the firmware maps it executable.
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

/// Load and validate the kernel ELF file from the boot volume.
fn load_kernel_file() -> Result<Vec<u8>, BootError> {
    let fs = boot::get_image_file_system(boot::image_handle())
        .map_err(|_| BootError::new("kernel not found, falling back to UEFI shell"))?;
    let mut fs = FileSystem::new(fs);
    let path = PathBuf::from(uefi::cstr16!("\\EFI\\BOOT\\rkos-kernel.elf"));
    let data = fs
        .read(&path)
        .map_err(|_| BootError::new("kernel not found, falling back to UEFI shell"))?;
    if data.len() > MAX_KERNEL_FILE {
        return Err(BootError::new("kernel image too large"));
    }
    Ok(data)
}

/// Read `\EFI\BOOT\system.rkos` (RKPK) and copy it into reserved pages below
/// the app window. The blob is passed to the kernel unchanged.
///
/// A missing or invalid package is a hard handover error: the caller falls
/// back to the UEFI terminal with a clear message. There is intentionally no
/// ustar/`apps.rkos` fallback anymore.
fn load_package() -> Result<(u64, u64), BootError> {
    let fs = match boot::get_image_file_system(boot::image_handle()) {
        Ok(fs) => fs,
        Err(_) => {
            boot!("[boot] bootloader: package missing (filesystem unavailable)");
            return Err(BootError::new(
                "package missing: boot filesystem unavailable, falling back to UEFI shell",
            ));
        }
    };
    let mut fs = FileSystem::new(fs);
    let path = PathBuf::from(uefi::cstr16!("\\EFI\\BOOT\\system.rkos"));
    let data = match fs.read(&path) {
        Ok(data) => data,
        Err(_) => {
            boot!("[boot] bootloader: package missing (\\EFI\\BOOT\\system.rkos)");
            return Err(BootError::new(
                "package missing: \\EFI\\BOOT\\system.rkos not found, falling back to UEFI shell",
            ));
        }
    };
    if data.len() < 24 || &data[..4] != b"RKP1" {
        boot!("[boot] bootloader: package invalid (no RKP1 magic)");
        return Err(BootError::new(
            "package invalid: not an RKP1 system package, falling back to UEFI shell",
        ));
    }
    if read_u16(&data, 4) != Some(1) {
        boot!("[boot] bootloader: package invalid (unsupported RKP1 version)");
        return Err(BootError::new(
            "package invalid: unsupported RKP1 version, falling back to UEFI shell",
        ));
    }
    if data.len() > MAX_PACKAGE_FILE {
        boot!(
            "[boot] bootloader: package too large ({} bytes)",
            data.len()
        );
        return Err(BootError::new("package too large (16 MiB limit)"));
    }
    let pages = data.len().div_ceil(4096);
    // MaxAddress keeps the allocation below 0x5000_0000, out of the window the
    // kernel later maps for app images.
    let allocation = match boot::allocate_pages(
        AllocateType::MaxAddress(APP_WINDOW_START - 1),
        MemoryType::LOADER_DATA,
        pages,
    ) {
        Ok(allocation) => allocation,
        Err(err) => {
            boot!(
                "[boot] bootloader: package allocate FAILED status={:?}",
                err.status()
            );
            return Err(BootError::new("cannot allocate package memory"));
        }
    };
    let address = allocation.as_ptr() as u64;
    // SAFETY: the allocation holds `pages * 4096 >= data.len()` bytes and does
    // not overlap the source (UEFI pool allocation).
    unsafe {
        ptr::copy_nonoverlapping(data.as_ptr(), allocation.as_ptr(), data.len());
    }
    boot!(
        "[boot] bootloader: package @0x{:x} size=0x{:x} (RKP1)",
        address,
        data.len()
    );
    Ok((address, data.len() as u64))
}

fn parse_elf(data: &[u8]) -> Result<(ElfHeader, Vec<Segment>), BootError> {
    if data.len() < 64 || &data[..4] != b"\x7fELF" {
        return Err(BootError::new("kernel is not a valid ELF image"));
    }
    if data[4] != 2 || data[5] != 1 {
        return Err(BootError::new("kernel ELF is not 64-bit little endian"));
    }
    let machine = read_u16(data, 18).ok_or(BootError::new("kernel ELF header truncated"))?;
    if machine != 183 {
        return Err(BootError::new("kernel ELF is not AArch64"));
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
        if (p_offset + p_filesz) as usize > data.len() {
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

/// Copy all segments to their physical addresses and zero the BSS parts.
///
/// Each `PT_LOAD` segment is allocated with its own memory type: executable
/// segments (`PF_X`) as `LOADER_CODE`, writable data/BSS as `LOADER_DATA`.
/// EDK2 marks `LOADER_DATA` as non-executable on AArch64, which matters for
/// the MMU-on handoff path used on HVF hosts.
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
            boot!(
                "[boot] bootloader: overlapping segments 0x{:x} < 0x{:x}",
                alloc_start,
                previous_end
            );
            return Err(BootError::new("kernel segments overlap in memory"));
        }
        previous_end = segment_end;
        let pages = ((segment_end - alloc_start).div_ceil(4096)) as usize;
        let memory_type = if segment.executable {
            MemoryType::LOADER_CODE
        } else {
            MemoryType::LOADER_DATA
        };
        let allocated =
            match boot::allocate_pages(AllocateType::Address(alloc_start), memory_type, pages) {
                Ok(allocated) => allocated,
                Err(err) => {
                    boot!(
                        "[boot] bootloader: allocate 0x{:x}..0x{:x} {} FAILED status={:?}",
                        alloc_start,
                        segment_end,
                        if segment.executable { "code" } else { "data" },
                        err.status()
                    );
                    return Err(BootError::new("kernel memory range is not available"));
                }
            };
        boot!(
            "[boot] bootloader: allocate 0x{:x}..0x{:x} {} ok pages={}",
            alloc_start,
            segment_end,
            if segment.executable { "code" } else { "data" },
            pages
        );
        // UEFI uses an identity mapping; the returned pointer is the physical
        // address of the allocation.
        let _ = allocated;

        // SAFETY: the destination was just allocated and the bounds were
        // validated in `parse_elf`.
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
    boot!("[boot] bootloader: segments copied, bss zeroed");
    Ok((start, end - start))
}

/// Map a UEFI memory type to the BootInfo memory kind.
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

/// Append `len` bytes of `kind` at `base`, splitting kernel and BootInfo
/// ranges out of firmware descriptors.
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
        attributes: 0,
    };
    *count += 1;
}

/// Maximum number of pieces a descriptor can be split into (two disjoint
/// override ranges cut an interval into at most five pieces).
const MAX_PIECES: usize = 8;

fn put_piece(
    pieces: &mut [(u64, u64, MemoryKind); MAX_PIECES],
    count: &mut usize,
    base: u64,
    len: u64,
    kind: MemoryKind,
) {
    if *count < pieces.len() {
        pieces[*count] = (base, len, kind);
        *count += 1;
    }
}

fn add_split(
    entries: &mut [MemoryEntry],
    count: &mut usize,
    base: u64,
    len: u64,
    kind: MemoryKind,
    overrides: &[(u64, u64, MemoryKind)],
) {
    let mut pieces = [(base, len, kind); MAX_PIECES];
    let mut piece_count = 1usize;
    pieces[0] = (base, len, kind);
    for &(ob, ol, ok) in overrides {
        let mut next = [(0u64, 0u64, kind); MAX_PIECES];
        let mut next_count = 0usize;
        for &(b, l, k) in pieces.iter().take(piece_count) {
            let end = b.saturating_add(l);
            let oend = ob.saturating_add(ol);
            if ol == 0 || oend <= b || ob >= end {
                put_piece(&mut next, &mut next_count, b, l, k);
                continue;
            }
            if b < ob {
                put_piece(&mut next, &mut next_count, b, ob - b, k);
            }
            let s = b.max(ob);
            let e = end.min(oend);
            put_piece(&mut next, &mut next_count, s, e - s, ok);
            if end > oend {
                put_piece(&mut next, &mut next_count, oend, end - oend, k);
            }
        }
        pieces = next;
        piece_count = next_count;
    }
    for &(b, l, k) in pieces.iter().take(piece_count) {
        push_piece(entries, count, b, l, k);
    }
}

/// Fill the BootInfo memory map from the current UEFI memory map.
fn fill_memory_map(
    boot: &mut BootInfo,
    map: &MemoryMapOwned,
    kernel_base: u64,
    kernel_size: u64,
    bootinfo_base: u64,
    bootinfo_size: u64,
    package_base: u64,
    package_size: u64,
) {
    let overrides = [
        (kernel_base, kernel_size, MemoryKind::Kernel),
        (bootinfo_base, bootinfo_size, MemoryKind::Reserved),
        (package_base, package_size, MemoryKind::Reserved),
    ];
    let mut count = 0usize;
    for desc in map.entries() {
        let base = desc.phys_start;
        let len = desc.page_count.saturating_mul(4096);
        let kind = memory_kind(desc.ty);
        // Device descriptors keep attributes = 1, everything else 0.
        let is_device = kind == MemoryKind::Device;
        let before = count;
        add_split(
            &mut boot.memory_map.entries,
            &mut count,
            base,
            len,
            kind,
            &overrides,
        );
        if is_device {
            for entry in boot.memory_map.entries[before..count].iter_mut() {
                entry.attributes = 1;
            }
        }
    }
    boot.memory_map.count = count;
    boot.memory_map.descriptor_size = map.meta().desc_size;
}

/// Query GOP for the current framebuffer, if any.
fn framebuffer_info() -> Option<FrameBuffer> {
    let handle = boot::get_handle_for_protocol::<GraphicsOutput>().ok()?;
    let params = OpenProtocolParams {
        handle,
        agent: boot::image_handle(),
        controller: None,
    };
    // SAFETY: the GOP interface is read-only for us and stays valid until
    // ExitBootServices.
    let mut gop = unsafe {
        boot::open_protocol::<GraphicsOutput>(params, OpenProtocolAttributes::GetProtocol)
    }
    .ok()?;
    let info = gop.current_mode_info();
    let format = info.pixel_format();
    if format == PixelFormat::BltOnly {
        return None;
    }
    let (width, height) = info.resolution();
    let mut fb = gop.frame_buffer();
    Some(FrameBuffer {
        base: fb.as_mut_ptr() as u64,
        size: fb.size() as u64,
        width: width as u32,
        height: height as u32,
        stride: info.stride() as u32,
        // `rkos_common::FbFormat::Rgb32` is the word `0x00RRGGBB` (memory
        // B,G,R,X), while `Bgr32` is `0x00BBGGRR` (memory R,G,B,X). UEFI's
        // `PixelBgr` means B,G,R,X bytes in memory, so it maps to `Rgb32`;
        // `PixelRgb` (R,G,B,X bytes) maps to `Bgr32`. Getting this backwards
        // swaps red and blue on every GOP surface.
        pixel_format: match format {
            PixelFormat::Rgb => 1,
            PixelFormat::Bgr => 0,
            _ => 2,
        },
    })
}

/// Allocate and populate the BootInfo structure in normal RAM.
fn build_boot_info(
    kernel_base: u64,
    kernel_size: u64,
    cmdline: &[u8],
    package_base: u64,
    package_size: u64,
) -> Result<(*mut BootInfo, u64), BootError> {
    let allocation = boot::allocate_pages(
        AllocateType::MaxAddress(APP_WINDOW_START - 1),
        MemoryType::LOADER_DATA,
        BOOTINFO_PAGES,
    )
    .map_err(|_| BootError::new("cannot allocate BootInfo memory"))?;
    let address = allocation.as_ptr() as u64;
    let mut boot = BootInfo::new();
    boot.kernel_base = kernel_base;
    boot.kernel_size = kernel_size;
    boot.package_base = package_base;
    boot.package_size = package_size;

    if let Ok(map) = boot::memory_map(MemoryType::LOADER_DATA) {
        fill_memory_map(
            &mut boot,
            &map,
            kernel_base,
            kernel_size,
            address,
            (BOOTINFO_PAGES * 4096) as u64,
            package_base,
            package_size,
        );
    }

    boot.framebuffer = framebuffer_info().unwrap_or(FrameBuffer {
        base: 0,
        size: 0,
        width: 0,
        height: 0,
        stride: 0,
        pixel_format: 0,
    });

    let n = cmdline.len().min(boot.cmdline.len());
    boot.cmdline[..n].copy_from_slice(&cmdline[..n]);
    boot.cmdline_len = n;

    boot!(
        "[boot] bootloader: bootinfo @0x{:x} memregions={} fb={}x{} fb_base=0x{:x}",
        address,
        boot.memory_map.count,
        boot.framebuffer.width,
        boot.framebuffer.height,
        boot.framebuffer.base
    );

    // SAFETY: the page allocation is at least `size_of::<BootInfo>()` and
    // suitably aligned (page aligned); BootInfo is `repr(C)` plain data.
    let ptr = address as *mut BootInfo;
    unsafe {
        ptr::write(ptr, boot);
    }
    Ok((ptr, address))
}

/// Clean the data cache for `[start, start + len)` and synchronise.
///
/// # Safety
/// Must run with the MMU still enabled.
unsafe fn clean_dcache_range(start: u64, len: u64) {
    let mut addr = start & !63;
    let end = start.saturating_add(len);
    while addr < end {
        // SAFETY: cache maintenance on a normal-memory address range.
        unsafe {
            core::arch::asm!("dc civac, {}", in(reg) addr, options(nostack, preserves_flags));
        }
        addr += 64;
    }
    // SAFETY: barrier only.
    unsafe {
        core::arch::asm!("dsb sy", options(nostack, preserves_flags));
    }
}

/// Copy the low-RAM handoff stub into a page below 4 GiB and patch its
/// BootInfo/entry slots.
///
/// The stub switches the MMU off and jumps to the kernel. Once `SCTLR_EL1.M`
/// is cleared the next instruction fetch uses the PC as a *physical* address,
/// so the switching code must live in identity-mapped low RAM. UEFI images can
/// be loaded at a high VA (macOS/HVF: 0x13c750000), where the post-MMU-off
/// fetch would fail.
fn install_trampoline(kernel_end: u64, bootinfo: u64, entry: u64) -> Result<u64, BootError> {
    // SAFETY: taking the address of a linker symbol does not dereference it.
    let mmu_on = cfg!(feature = "handoff-mmu-on") && !cfg!(feature = "handoff-mmu-off");
    let (start, end, bi_symbol, entry_symbol) = if mmu_on {
        (
            core::ptr::addr_of!(rkos_handoff_on_start) as usize,
            core::ptr::addr_of!(rkos_handoff_on_end) as usize,
            core::ptr::addr_of!(rkos_handoff_on_bootinfo) as usize,
            core::ptr::addr_of!(rkos_handoff_on_entry) as usize,
        )
    } else {
        (
            core::ptr::addr_of!(rkos_handoff_start) as usize,
            core::ptr::addr_of!(rkos_handoff_end) as usize,
            core::ptr::addr_of!(rkos_handoff_bootinfo) as usize,
            core::ptr::addr_of!(rkos_handoff_entry) as usize,
        )
    };
    let bi_off = bi_symbol - start;
    let entry_off = entry_symbol - start;
    let size = end.saturating_sub(start);
    if size == 0 || size > 4096 || bi_off + 8 > size || entry_off + 8 > size {
        return Err(BootError::new("handoff trampoline is invalid"));
    }

    // Prefer the first page above the kernel image, still far below 4 GiB.
    let mut first_candidate = (kernel_end + 0xfffff) & !0xfffff;
    if first_candidate < 0x40f0_0000 {
        first_candidate = 0x40f0_0000;
    }
    let mut allocation = None;
    for i in 0..16u64 {
        let address = first_candidate + i * 0x10_0000;
        if address >= 0x8000_0000 {
            break;
        }
        if let Ok(page) =
            boot::allocate_pages(AllocateType::Address(address), MemoryType::LOADER_CODE, 1)
        {
            allocation = Some(page);
            break;
        }
    }
    let page = match allocation {
        Some(page) => page,
        None => match boot::allocate_pages(
            AllocateType::MaxAddress(0x7fff_ffff),
            MemoryType::LOADER_CODE,
            1,
        ) {
            Ok(page) => page,
            Err(err) => {
                boot!(
                    "[boot] bootloader: trampoline allocate FAILED status={:?}",
                    err.status()
                );
                return Err(BootError::new("cannot allocate handoff trampoline"));
            }
        },
    };

    let destination = page.as_ptr();
    // SAFETY: the page is writable, `size` bytes fit into one page and the
    // slots were bounds-checked above.
    unsafe {
        ptr::copy_nonoverlapping(start as *const u8, destination, size);
        ptr::write_unaligned(destination.add(bi_off).cast::<u64>(), bootinfo);
        ptr::write_unaligned(destination.add(entry_off).cast::<u64>(), entry);
    }
    let address = destination as u64;
    // Make the copied instructions visible to the instruction fetcher.
    // SAFETY: page-aligned normal memory, caches are on.
    unsafe {
        clean_dcache_range(address, 4096);
        core::arch::asm!(
            "dsb sy",
            "ic iallu",
            "isb",
            options(nostack, preserves_flags)
        );
    }
    boot!(
        "[boot] bootloader: trampoline @0x{:x} mode={} code={}B bootinfo=0x{:x} entry=0x{:x}",
        address,
        if mmu_on {
            "mmu-on (default)"
        } else {
            "mmu-off (fallback)"
        },
        size,
        bootinfo,
        entry
    );
    Ok(address)
}

/// Jump to the low-RAM handoff stub (identity mapped, below 4 GiB).
///
/// # Safety
/// The stub must have been installed and all kernel/BootInfo caches cleaned.
unsafe fn enter_trampoline(address: u64) -> ! {
    // SAFETY: caller guarantees a valid, executable trampoline page.
    unsafe { core::arch::asm!("br {}", in(reg) address, options(noreturn)) }
}

/// Log EL, SCTLR and CPU identification registers. Cache-line size and
/// feature bits differ between QEMU TCG and Apple HVF; this makes a host
/// specific failure visible in the serial log.
fn log_sysregs() {
    let current_el: u64;
    let sctlr: u64;
    let ctr: u64;
    let midr: u64;
    let cntfrq: u64;
    // SAFETY: all registers are readable at EL1 on ARMv8-A.
    unsafe {
        core::arch::asm!("mrs {}, currentel", out(reg) current_el, options(nostack, preserves_flags));
        core::arch::asm!("mrs {}, sctlr_el1", out(reg) sctlr, options(nostack, preserves_flags));
        core::arch::asm!("mrs {}, ctr_el0", out(reg) ctr, options(nostack, preserves_flags));
        core::arch::asm!("mrs {}, midr_el1", out(reg) midr, options(nostack, preserves_flags));
        core::arch::asm!("mrs {}, cntfrq_el0", out(reg) cntfrq, options(nostack, preserves_flags));
    }
    boot!(
        "[boot] bootloader: sysreg el={} sctlr=0x{:x} ctr=0x{:x} midr=0x{:x} cntfrq={}",
        (current_el >> 2) & 3,
        sctlr,
        ctr,
        midr,
        cntfrq
    );
}

/// Log the first instruction word at the kernel entry as a copy sanity check.
fn log_entry_bytes(entry: u64) {
    // SAFETY: the kernel pages were allocated and filled above.
    let word = unsafe { core::ptr::read_volatile(entry as *const u32) };
    boot!(
        "[boot] bootloader: entry 0x{:x} first_insn=0x{:08x}",
        entry,
        word
    );
}

/// Size of the memory-map buffer used for the raw `ExitBootServices` path.
const EXIT_MAP_BUF: usize = 64 * 1024;

/// Log the UEFI image base/size: the bootloader image must not overlap the
/// kernel load address (0x4020_0000) or the allocation below will fail.
fn log_image_info() {
    if let Ok(image) = boot::open_protocol_exclusive::<LoadedImage>(boot::image_handle()) {
        let (base, size) = image.info();
        boot!(
            "[boot] bootloader: uefi image base=0x{:x} size=0x{:x} end=0x{:x}",
            base as u64,
            size,
            base as u64 + size
        );
    }
}

/// Exit boot services manually.
///
/// `uefi::boot::exit_boot_services` resets the machine when the firmware
/// rejects the map key; on HVF/EDK2 that looks like a silent hang. This
/// implementation retrieves the map into a buffer allocated beforehand, logs
/// each attempt and retries with a freshly fetched map key.
///
/// # Safety
/// All boot-services-owned resources must be prepared to become invalid.
unsafe fn exit_boot_services_raw() -> Result<(), Status> {
    let table = uefi::table::system_table_raw().ok_or(Status::UNSUPPORTED)?;
    // SAFETY: the system table is live until ExitBootServices succeeds.
    let bt = unsafe { (*table.as_ptr()).boot_services };
    if bt.is_null() {
        return Err(Status::UNSUPPORTED);
    }

    // Allocate the map buffer before GetMemoryMap: no allocation may happen
    // between GetMemoryMap and ExitBootServices or the key becomes stale.
    let buffer = match boot::allocate_pool(MemoryType::LOADER_DATA, EXIT_MAP_BUF) {
        Ok(buffer) => buffer,
        Err(err) => {
            boot!(
                "[boot] bootloader: exit map allocation failed status={:?}",
                err.status()
            );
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
        // SAFETY: raw firmware call with a valid buffer large enough for the
        // map (64 KiB); the returned key belongs to this exact map state.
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
            boot!(
                "[boot] bootloader: get_memory_map failed status={:?}",
                status
            );
            last = status;
            continue;
        }
        boot!(
            "[boot] bootloader: exit_boot_services try={} map={}B desc={} key=0x{:x}",
            attempt,
            size,
            desc_size,
            key
        );
        // SAFETY: the key was returned by the GetMemoryMap call immediately
        // above and no boot-services allocation happened in between.
        let status = unsafe { ((*bt).exit_boot_services)(image, key) };
        if status.is_success() {
            return Ok(());
        }
        boot!(
            "[boot] bootloader: exit_boot_services FAILED status={:?}",
            status
        );
        last = status;
    }
    Err(last)
}

/// Try to start the kernel. Returns only on failure (before ExitBootServices).
pub fn boot_kernel(io: &mut crate::console::UefiTextIo, cmdline: &[u8]) -> Result<(), BootError> {
    boot!("[boot] bootloader: handover start");
    log_image_info();

    let data = load_kernel_file()?;
    boot!("[boot] bootloader: kernel file {} bytes", data.len());
    let (header, segments) = parse_elf(&data)?;
    boot!(
        "[boot] bootloader: elf ok entry=0x{:x} segments={} phnum={}",
        header.entry,
        segments.len(),
        header.phnum
    );
    let (kernel_base, kernel_size) = load_segments(&data, &segments)?;
    boot!(
        "[boot] bootloader: kernel loaded base=0x{:x} size=0x{:x} end=0x{:x}",
        kernel_base,
        kernel_size,
        kernel_base + kernel_size
    );
    let entry = header.entry;
    if entry >= kernel_base && entry < kernel_base + kernel_size {
        log_entry_bytes(entry);
    }
    if entry < kernel_base || entry >= kernel_base + kernel_size {
        boot!(
            "[boot] bootloader: entry 0x{:x} outside 0x{:x}..0x{:x}",
            entry,
            kernel_base,
            kernel_base + kernel_size
        );
        return Err(BootError::new("kernel entry point is outside the image"));
    }
    drop(data);
    log_sysregs();
    {
        let el: u64;
        // SAFETY: CurrentEL is readable at EL1 and EL2.
        unsafe {
            core::arch::asm!("mrs {}, currentel", out(reg) el, options(nostack, preserves_flags));
        }
        let el = (el >> 2) & 3;
        if el == 2 {
            boot!("[boot] bootloader: el=2 -> dropping to EL1");
        } else {
            boot!("[boot] bootloader: el={} (no drop)", el);
        }
    }

    let (package_base, package_size) = load_package()?;
    if package_size > 0 {
        boot!(
            "[boot] bootloader: package base=0x{:x} size=0x{:x}",
            package_base,
            package_size
        );
        io.write(b"System-Paket: system.rkos loaded below 0x50000000\r\n");
    } else {
        boot!("[boot] bootloader: package missing");
    }

    let (_bootinfo, bootinfo_address) = build_boot_info(
        kernel_base,
        kernel_size,
        cmdline,
        package_base,
        package_size,
    )?;

    let trampoline = install_trampoline(kernel_base + kernel_size, bootinfo_address, entry)?;

    boot!(
        "[boot] bootloader: cache clean kernel=0x{:x}+0x{:x} package=0x{:x}+0x{:x} bootinfo=0x{:x} trampoline=0x{:x}",
        kernel_base,
        kernel_size,
        package_base,
        package_size,
        bootinfo_address,
        trampoline
    );
    // Everything the kernel needs must be in RAM before boot services die.
    // SAFETY: caches are on, all ranges are valid allocations.
    unsafe {
        clean_dcache_range(kernel_base, kernel_size);
        clean_dcache_range(bootinfo_address, size_of::<BootInfo>() as u64);
        if package_size > 0 {
            clean_dcache_range(package_base, package_size);
        }
    }
    boot!("[boot] bootloader: cache clean done");

    // The serial protocol stays open until the jump: if ExitBootServices fails
    // we return to the UEFI terminal, which needs it. On success the protocol
    // record becomes irrelevant and is never dropped.
    match unsafe { exit_boot_services_raw() } {
        Ok(()) => boot!("[boot] bootloader: exit_boot_services -> Ok"),
        Err(status) => {
            boot!(
                "[boot] bootloader: exit_boot_services -> Err({:?}), fallback to UEFI shell",
                status
            );
            return Err(BootError::new(
                "exit_boot_services failed, falling back to UEFI shell",
            ));
        }
    }

    // From here on the UEFI console is gone; the panic handler uses raw PL011.
    crate::console::mark_boot_services_exited();

    boot!(
        "[boot] bootloader: post-ebs cache clean bootinfo=0x{:x}",
        bootinfo_address
    );
    // Cache maintenance again after the firmware ran its final code, then
    // disable MMU/caches and hand over.
    // SAFETY: boot services are gone; only raw memory accesses follow.
    unsafe {
        clean_dcache_range(kernel_base, kernel_size);
        clean_dcache_range(bootinfo_address, size_of::<BootInfo>() as u64);
        if package_size > 0 {
            clean_dcache_range(package_base, package_size);
        }
        boot!(
            "[boot] bootloader: jump via trampoline=0x{:x} entry=0x{:x} bootinfo=0x{:x}",
            trampoline,
            entry,
            bootinfo_address
        );
        enter_trampoline(trampoline);
    }
}
