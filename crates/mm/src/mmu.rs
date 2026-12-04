//! AArch64 MMU: 4-level translation tables, 4 KiB granule, 48-bit VA.
//!
//! Layout after [`init`]:
//!
//! * `TTBR0` (low virtual addresses) holds the identity map:
//!   - `[0x0000_0000, 0x4000_0000)` - selected MMIO windows as Device-nGnRnE
//!     (GIC, PL011/RTC, virtio-mmio, PCIe ECAM/MMIO); everything else is left
//!     unmapped.
//!   - `[0x4000_0000, 0x4000_0000 + RAM)` - the machine RAM as Normal WBWA;
//!     `RAM` is detected from the bootloader memory map or the QEMU DTB
//!     (`arch::fdt`), falling back to 1 GiB
//!     (inner shareable, 512 x 2 MiB block descriptors). The kernel image,
//!     stack, page tables and heap all live here, so the identity map keeps the
//!     running code reachable when the MMU is switched on.
//! * `TTBR1` (high virtual addresses) maps the very same memory at
//!   [`HIGH_BASE`] + physical address, i.e. the kernel linear map
//!   `0xFFFF_0000_4000_0000` for RAM and `0xFFFF_0000_0900_0000` for the UART.
//!   The kernel keeps executing at the identity address for now; a later stage
//!   can move to the high half and drop the identity mapping.
//!
//! Attributes: `MAIR_EL1` index 0 = Normal WBWA (`0xFF`), index 1 =
//! Device-nGnRnE (`0x00`). `TCR_EL1`: T0SZ=T1SZ=16 (48-bit VA), 4 KiB granule,
//! WBWA walks, inner-shareable, IPS=40 (1 TiB physical).
//!
//! The page-table allocator is a bump allocator over a static, 4096-byte
//! aligned pool of 128 tables (512 KiB) in `.bss`; table and block descriptors
//! can be mapped, unmapped and walked at run time. Blocks are split into
//! smaller tables lazily when a 4 KiB page is mapped into them.
use core::arch::asm;

use rkos_common::{BootInfo, MemoryKind};


/// Smallest translation unit.
pub const PAGE_SIZE: u64 = 4096;
/// Base of the QEMU `virt` RAM.
pub const RAM_BASE: u64 = 0x4000_0000;
/// Fallback RAM size when nothing better can be detected.
pub const RAM_SIZE_FALLBACK: u64 = 1024 * 1024 * 1024;
/// Upper bound accepted from a suspicious device tree / memory map.
pub const RAM_SIZE_MAX: u64 = 64 * 1024 * 1024 * 1024;

/// RAM length detected at boot (2 MiB aligned), in bytes.
static mut RAM_LEN: u64 = RAM_SIZE_FALLBACK;

/// Detected usable RAM length in bytes.
pub fn ram_len() -> u64 {
    // SAFETY: written once during single-threaded boot, read afterwards.
    unsafe { *core::ptr::addr_of!(RAM_LEN) }
}

/// Detected end of usable RAM (exclusive).
pub fn ram_end() -> u64 {
    RAM_BASE + ram_len()
}

fn set_ram_len(len: u64) {
    let len = len.clamp(BLOCK_2M, RAM_SIZE_MAX) & !(BLOCK_2M - 1);
    // SAFETY: single-threaded boot.
    unsafe { *core::ptr::addr_of_mut!(RAM_LEN) = len };
}

/// Work out how much RAM the machine has.
///
/// Sources, best first:
/// 1. the bootloader's `BootInfo` memory map (`Conventional` regions),
/// 2. the device tree QEMU passes in `x0` on the `-kernel` path,
/// 3. the 1 GiB fallback used by earlier bring-up builds.
fn detect_ram(boot: Option<&BootInfo>, dtb: u64) -> u64 {
    let mut best = 0u64;
    if let Some(bi) = boot {
        for entry in bi.memory_map.entries.iter().take(bi.memory_map.count.min(128)) {
            if entry.kind != MemoryKind::Conventional {
                continue;
            }
            let end = entry.base.saturating_add(entry.len);
            if entry.base < RAM_BASE {
                continue;
            }
            best = best.max(end.saturating_sub(RAM_BASE));
        }
    }
    if best == 0 && dtb != 0 {
        // SAFETY: `memory_region` validates the FDT magic and bounds.
        if let Some((base, size)) = unsafe { rkos_arch::fdt::memory_region(dtb) } {
            if base == RAM_BASE {
                best = size;
            } else if base > RAM_BASE && base < RAM_BASE + RAM_SIZE_MAX {
                best = base + size - RAM_BASE;
            }
        }
    }
    if best == 0 {
        RAM_SIZE_FALLBACK
    } else {
        best
    }
}
/// Start of the high-half kernel linear map (`TTBR1`).
pub const HIGH_BASE: u64 = 0xFFFF_0000_0000_0000;
/// Number of virtual address bits (T0SZ/T1SZ = 16).
pub const VA_BITS: u32 = 48;
/// Physical address bits configured through TCR_EL1.IPS.
pub const IPS_BITS: u32 = 40;

const TABLES_PER_POOL: usize = 128;
const TABLE_BYTES: usize = 512 * 8;
const PA_MASK: u64 = 0x0000_FFFF_FFFF_F000;
const BLOCK_2M: u64 = 2 * 1024 * 1024;

// Descriptor bits.
const DESC_TABLE: u64 = 0b11;
const DESC_BLOCK: u64 = 0b01;
const DESC_PAGE: u64 = 0b11;
const AF: u64 = 1 << 10;
const SH_INNER: u64 = 3 << 8;
const ATTR_DEVICE: u64 = 1 << 2;
const AP_USER: u64 = 1 << 6;
const AP_RO: u64 = 1 << 7;
const PXN: u64 = 1 << 53;
const UXN: u64 = 1 << 54;

// MAIR attribute indices.
const MAIR_NORMAL_WBWA: u64 = 0xFF;
const MAIR_DEVICE_NGNRNE: u64 = 0x00;
const MAIR: u64 = MAIR_NORMAL_WBWA | (MAIR_DEVICE_NGNRNE << 8);

// TCR_EL1: 48-bit VA both halves, 4 KiB granule, WBWA walks,
// inner-shareable, IPS = 40 bit (encoding 0b010).
const TCR: u64 = 16                // T0SZ
    | (1 << 8)        // IRGN0 = WBWA
    | (1 << 10)       // ORGN0 = WBWA
    | (3 << 12)       // SH0 = inner shareable
    | (0 << 14)       // TG0 = 4 KiB
    | (16 << 16)      // T1SZ
    | (1 << 24)       // IRGN1 = WBWA
    | (1 << 26)       // ORGN1 = WBWA
    | (3 << 28)       // SH1 = inner shareable
    | (2 << 30)       // TG1 = 4 KiB
    | (2 << 32); // IPS = 40 bit

/// Memory type used for a mapping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemKind {
    /// Normal memory, write-back write-allocate, inner shareable.
    Normal,
    /// Device memory, Device-nGnRnE, never executable.
    Device,
}

/// Per-mapping attributes.
#[derive(Clone, Copy, Debug)]
pub struct MapFlags {
    pub kind: MemKind,
    pub executable: bool,
    pub user: bool,
    pub writable: bool,
}

impl MapFlags {
    /// Kernel read/write/execute normal memory.
    pub const KERNEL_RWX: Self = Self {
        kind: MemKind::Normal,
        executable: true,
        user: false,
        writable: true,
    };
    /// Kernel read-only/execute normal memory.
    pub const KERNEL_ROX: Self = Self {
        kind: MemKind::Normal,
        executable: true,
        user: false,
        writable: false,
    };
    /// Kernel read/write data (no execute).
    pub const KERNEL_RW: Self = Self {
        kind: MemKind::Normal,
        executable: false,
        user: false,
        writable: true,
    };
    /// EL0 read/write data (no execute).
    pub const USER_RW: Self = Self {
        kind: MemKind::Normal,
        executable: false,
        user: true,
        writable: true,
    };
    /// MMIO window.
    pub const DEVICE: Self = Self {
        kind: MemKind::Device,
        executable: false,
        user: false,
        writable: true,
    };
}

/// Errors returned by the mapping API.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MapError {
    /// Address or length is not 4 KiB aligned.
    Alignment,
    /// `mmu::init` has not run successfully.
    NotInitialized,
    /// The static page-table pool is exhausted.
    OutOfTables,
    /// A descriptor in the walk had an unexpected type.
    InvalidDescriptor,
}

/// Result of [`walk`].
#[derive(Clone, Copy, Debug)]
pub struct Walk {
    /// Physical address backing `va`.
    pub pa: u64,
    /// Translation level: 1 (1 GiB block), 2 (2 MiB block), 3 (4 KiB page).
    pub level: u8,
    /// `true` for a block mapping, `false` for a 4 KiB page.
    pub block: bool,
    /// Raw descriptor (for debugging).
    pub desc: u64,
}

/// Information about the active page tables.
#[derive(Clone, Copy, Debug)]
pub struct Layout {
    pub ttbr0: u64,
    pub ttbr1: u64,
    pub tables: usize,
    pub ram_sections: usize,
    pub device_sections: usize,
}

#[repr(C, align(4096))]
#[derive(Clone, Copy)]
struct PageTable {
    entries: [u64; 512],
}

impl PageTable {
    const fn new() -> Self {
        Self { entries: [0; 512] }
    }
}

#[repr(C, align(4096))]
struct TablePool {
    tables: [PageTable; TABLES_PER_POOL],
}

static mut TABLE_POOL: TablePool = TablePool {
    tables: [PageTable::new(); TABLES_PER_POOL],
};
static mut TABLES_USED: usize = 0;

struct State {
    root0: *mut PageTable,
    root1: *mut PageTable,
    ttbr0: u64,
    ttbr1: u64,
    tables: usize,
    active: bool,
}

static mut STATE: State = State {
    root0: core::ptr::null_mut(),
    root1: core::ptr::null_mut(),
    ttbr0: 0,
    ttbr1: 0,
    tables: 0,
    active: false,
};

/// MMIO windows mapped as Device memory (all 2 MiB aligned).
const DEVICE_REGIONS: &[(u64, &str)] = &[
    (0x0800_0000, "GICD/GICC"),
    (0x0900_0000, "PL011/RTC"),
    (0x0A00_0000, "virtio-mmio"),
    (0x1000_0000, "PCIe MMIO"),
    (0x3F00_0000, "PCIe ECAM (legacy)"),
];

/// Device windows above the first 1 GiB L1 window. QEMU `virt` (QEMU >= 5)
/// exposes the PCIe ECAM at `0x4010_0000_00`, i.e. in the 256 GiB L1 window;
/// the old 0x3F00_0000 address is only the legacy fallback.
const HIGH_DEVICE_REGIONS: &[(u64, &str)] = &[(0x4010_0000_00, "PCIe ECAM (high)")];

#[inline]
fn state() -> *mut State {
    core::ptr::addr_of_mut!(STATE)
}

unsafe fn alloc_table() -> Option<*mut PageTable> {
    let used = core::ptr::addr_of_mut!(TABLES_USED);
    if *used >= TABLES_PER_POOL {
        return None;
    }
    let index = *used;
    *used = index + 1;
    let base = core::ptr::addr_of_mut!(TABLE_POOL) as *mut PageTable;
    // SAFETY: `index < TABLES_PER_POOL` and the pool is 4096-byte aligned, so
    // every table is properly aligned for `PageTable`.
    let table = base.add(index);
    (*table).entries.fill(0);
    Some(table)
}

fn table_desc(next: *mut PageTable) -> u64 {
    (next as u64) | DESC_TABLE
}

fn attr_bits(flags: MapFlags) -> u64 {
    let mut bits = AF;
    match flags.kind {
        MemKind::Normal => bits |= SH_INNER, // AttrIndx = 0
        MemKind::Device => {
            bits |= ATTR_DEVICE | PXN | UXN; // AttrIndx = 1, never executable
        }
    }
    if !flags.executable {
        bits |= PXN | UXN;
    }
    if flags.user {
        bits |= AP_USER;
    }
    if !flags.writable {
        bits |= AP_RO;
    }
    bits
}

fn block_desc(pa: u64, flags: MapFlags) -> u64 {
    (pa & !(BLOCK_2M - 1)) | DESC_BLOCK | attr_bits(flags)
}

fn page_desc(pa: u64, flags: MapFlags) -> u64 {
    (pa & PA_MASK) | DESC_PAGE | attr_bits(flags)
}

fn flags_from_desc(desc: u64) -> MapFlags {
    let kind = if (desc >> 2) & 1 != 0 {
        MemKind::Device
    } else {
        MemKind::Normal
    };
    MapFlags {
        kind,
        executable: desc & (PXN | UXN) == 0,
        user: desc & AP_USER != 0,
        writable: desc & AP_RO == 0,
    }
}

/// Split a 1 GiB (level 1) or 2 MiB (level 2) block into the next level.
///
/// # Safety
/// `desc` must be a block descriptor for `level` and the state lock is held by
/// the caller (single-threaded kernel).
unsafe fn split_block(
    desc: u64,
    level: u32,
    tables: &mut usize,
) -> Result<*mut PageTable, MapError> {
    let child = alloc_table().ok_or(MapError::OutOfTables)?;
    *tables += 1;
    let flags = flags_from_desc(desc);
    // ARMv8 4 KiB granule: a level-L block covers 2^(39 - 9L) bytes
    // (L0 = 512 GiB, L1 = 1 GiB, L2 = 2 MiB); its children are one level deeper.
    let block_size = 1u64 << (39 - 9 * level);
    let child_size = 1u64 << (30 - 9 * level);
    let base = desc & !(block_size - 1);
    for i in 0..512usize {
        let pa = base + i as u64 * child_size;
        (*child).entries[i] = if level == 1 {
            block_desc(pa, flags)
        } else {
            page_desc(pa, flags)
        };
    }
    Ok(child)
}

#[inline]
fn flush_tlb() {
    unsafe {
        asm!(
            "dsb ishst",
            "tlbi vmalle1",
            "dsb ish",
            "isb",
            options(nostack)
        );
    }
}

/// Configure page tables, enable the MMU and return the layout.
///
/// The function prints a compact report through the PL011 UART. If a table
/// cannot be allocated it returns `None`; the caller may keep running with the
/// MMU off (the boot then still reaches the shell).
///
/// # Safety
/// Must be called once, at EL1, with interrupts masked. `boot_info` must point
/// to a validated, mapped `BootInfo` (or be `None`).
pub unsafe fn init(boot_info: Option<&BootInfo>, dtb: u64) -> Option<Layout> {
    let st = state();
    if (*st).active {
        return Some(Layout {
            ttbr0: (*st).ttbr0,
            ttbr1: (*st).ttbr1,
            tables: (*st).tables,
            ram_sections: ((ram_len() + BLOCK_2M - 1) / BLOCK_2M) as usize,
            device_sections: DEVICE_REGIONS.len() + HIGH_DEVICE_REGIONS.len(),
        });
    }

    let detected = detect_ram(boot_info, dtb);
    set_ram_len(detected);
    // 2 MiB sections; one L2 table covers 1 GiB of VA per L1 slot.
    let ram_sections = ((detected + BLOCK_2M - 1) / BLOCK_2M) as usize;
    let gib_tables = ram_sections.div_ceil(512);

    let root0 = alloc_table()?;
    let root1 = alloc_table()?;
    let l1_dev = alloc_table()?;
    let l2_dev = alloc_table()?;
    let l1_high = alloc_table()?;
    let mut ram_tables: [*mut PageTable; 64] = [core::ptr::null_mut(); 64];

    // --- TTBR0: identity map -------------------------------------------------
    // L0[0] spans the first 512 GiB; within it, L1[0] is the MMIO window and
    // L1[1] is the QEMU virt RAM starting at 0x4000_0000 (1 GiB).
    (*root0).entries[0] = table_desc(l1_dev);
    (*l1_dev).entries[0] = table_desc(l2_dev);
    for &(base, _) in DEVICE_REGIONS {
        let index = ((base >> 21) & 0x1ff) as usize;
        (*l2_dev).entries[index] = block_desc(base, MapFlags::DEVICE);
    }
    // High ECAM window: needs its own L2 table under the matching L1 entry
    // (the first 1 GiB table only covers L1[0]).
    for &(base, _) in HIGH_DEVICE_REGIONS {
        let l1_index = ((base >> 30) & 0x1ff) as usize;
        if l1_index == 0 {
            continue;
        }
        let table = alloc_table()?;
        (*l1_dev).entries[l1_index] = table_desc(table);
        let l2_index = ((base >> 21) & 0x1ff) as usize;
        (*table).entries[l2_index] = block_desc(base, MapFlags::DEVICE);
    }

    // RAM: `gib_tables` L2 tables, one per 1 GiB window starting at RAM_BASE.
    let ram_l1_first = ((RAM_BASE >> 30) & 0x1ff) as usize;
    for chunk in 0..gib_tables {
        let table = alloc_table()?;
        ram_tables[chunk] = table;
        let remaining = ram_sections.saturating_sub(chunk * 512).min(512);
        for i in 0..remaining {
            let pa = RAM_BASE + (chunk * 512 + i) as u64 * BLOCK_2M;
            (*table).entries[i] = block_desc(pa, MapFlags::KERNEL_RWX);
        }
        (*l1_dev).entries[ram_l1_first + chunk] = table_desc(table);
    }

    // --- TTBR1: high-half linear map of the same physical memory -------------
    // HIGH_BASE is 512 GiB aligned, so the L1 indices are identical and the
    // identity-map page tables can be shared.
    (*root1).entries[0] = table_desc(l1_high);
    (*l1_high).entries[0] = table_desc(l2_dev);
    for chunk in 0..gib_tables {
        (*l1_high).entries[ram_l1_first + chunk] = table_desc(ram_tables[chunk]);
    }

    let ttbr0 = root0 as u64;
    let ttbr1 = root1 as u64;
    (*st).root0 = root0;
    (*st).root1 = root1;
    (*st).ttbr0 = ttbr0;
    (*st).ttbr1 = ttbr1;
    (*st).tables = 5 + gib_tables;
    (*st).active = true;

    // Print the plan before switching so a broken mapping is diagnosable.
    rkos_log::logln!(
        "MMU: 4-Level aktiv, {}-bit VA, 4 KiB Granularitaet, IPS={} bit, MAIR={:#04x}",
        VA_BITS, IPS_BITS, MAIR
    );
    rkos_log::logln!(
        "MMU: TTBR0={:#018x} (identity) TTBR1={:#018x} (high half {:#018x})",
        ttbr0, ttbr1, HIGH_BASE
    );
    rkos_log::logln!(
        "MMU: RAM {:#x}..{:#x} ({} MiB, {} Sections a 2 MiB, {} L2-Tabellen), Normal WBWA",
        RAM_BASE,
        ram_end(),
        ram_len() / (1024 * 1024),
        ram_sections,
        gib_tables
    );
    rkos_log::log!("MMU: device Sections:");
    for &(base, name) in DEVICE_REGIONS {
        rkos_log::log!(" {}={:#x}", name, base);
    }
    for &(base, name) in HIGH_DEVICE_REGIONS {
        rkos_log::log!(" {}=0x{:x}", name, base);
    }
    rkos_log::logln!(" (Device-nGnRnE)");

    // Memory map from the bootloader: report usable RAM and the regions.
    report_memory_map(boot_info);

    enable(ttbr0, ttbr1);

    // After the switch, verify the mapping we are executing from.
    if let Some(w) = walk(0x4020_0000) {
        rkos_log::logln!(
            "MMU: walk(0x40200000) -> pa={:#x} L{} {}",
            w.pa,
            w.level,
            if w.block { "Section" } else { "Page" }
        );
    } else {
        rkos_log::logln!("MMU: WARNUNG - walk(0x40200000) nicht aufloesbar");
    }
    rkos_log::logln!(
        "MMU: Tabellen: {} von {} Pool-Tabellen benutzt ({} KiB)",
        (*st).tables,
        TABLES_PER_POOL,
        TABLES_PER_POOL * TABLE_BYTES / 1024
    );

    Some(Layout {
        ttbr0,
        ttbr1,
        tables: (*st).tables,
        ram_sections: 512,
        device_sections: DEVICE_REGIONS.len() + HIGH_DEVICE_REGIONS.len(),
    })
}

/// Print the bootloader's memory map over the UART.
///
/// This is the "free ranges" view used by the MMU setup: it sums every region
/// the kernel may allocate from and lists the first entries. A real frame
/// allocator can later consume the same list.
pub fn report_memory_map(boot_info: Option<&BootInfo>) {
    if let Some(bi) = boot_info {
        let count = bi
            .memory_map
            .count
            .min(rkos_common::bootinfo::MAX_MEMORY_ENTRIES);
        let mut usable: u64 = 0;
        let mut free_regions = 0usize;
        for entry in &bi.memory_map.entries[..count] {
            if matches!(
                entry.kind,
                MemoryKind::Conventional | MemoryKind::BootServices | MemoryKind::Reclaimable
            ) {
                usable = usable.saturating_add(entry.len);
                free_regions += 1;
            }
        }
        rkos_log::logln!(
            "MMU: BootInfo memory map: {} Regionen ({} nutzbar), nutzbar {} MiB",
            count,
            free_regions,
            usable / (1024 * 1024)
        );
        for entry in bi.memory_map.entries[..count].iter().take(8) {
            rkos_log::logln!(
                "MMU:   {:#012x}..{:#012x} {:?}",
                entry.base,
                entry.base.saturating_add(entry.len),
                entry.kind
            );
        }
        if count > 8 {
            rkos_log::logln!("MMU:   ... {} weitere Regionen", count - 8);
        }
    } else {
        rkos_log::logln!("MMU: kein BootInfo - feste QEMU-virt-Karte wird verwendet");
    }
}

unsafe fn enable(ttbr0: u64, ttbr1: u64) {
    // Caches are off at this point, so the just-written tables are already in
    // memory; a DSB orders them before the translation walk uses them.
    asm!(
        "dsb ishst",
        "msr mair_el1, {mair}",
        "msr tcr_el1, {tcr}",
        "msr ttbr0_el1, {ttbr0}",
        "msr ttbr1_el1, {ttbr1}",
        "isb",
        "tlbi vmalle1",
        "dsb ish",
        "isb",
        mair = in(reg) MAIR,
        tcr = in(reg) TCR,
        ttbr0 = in(reg) ttbr0,
        ttbr1 = in(reg) ttbr1,
        options(nostack)
    );

    let mut sctlr: u64;
    asm!("mrs {}, sctlr_el1", out(reg) sctlr, options(nostack));
    // M = enable MMU, C = data cache, I = instruction cache.
    sctlr |= (1 << 0) | (1 << 2) | (1 << 12);
    asm!("msr sctlr_el1, {}", "isb", in(reg) sctlr, options(nostack));
}

/// Is the MMU currently enabled?
pub fn is_enabled() -> bool {
    let sctlr: u64;
    unsafe { asm!("mrs {}, sctlr_el1", out(reg) sctlr, options(nostack)) };
    sctlr & 1 != 0
}

/// Translate a virtual address through the active tables.
pub fn walk(va: u64) -> Option<Walk> {
    unsafe {
        let st = &*state();
        if !st.active {
            return None;
        }
        let mut table = if va & (1 << 63) != 0 {
            st.root1
        } else {
            st.root0
        };
        if table.is_null() {
            return None;
        }
        let mut level: u32 = 0;
        loop {
            let idx = ((va >> (39 - 9 * level)) & 0x1ff) as usize;
            let desc = (*table).entries[idx];
            if desc & 1 == 0 {
                return None;
            }
            let kind = desc & 0b11;
            if level == 3 {
                if kind != 0b11 {
                    return None;
                }
                return Some(Walk {
                    pa: (desc & PA_MASK) | (va & (PAGE_SIZE - 1)),
                    level: 3,
                    block: false,
                    desc,
                });
            }
            if kind == 0b11 {
                table = (desc & PA_MASK) as *mut PageTable;
                level += 1;
            } else if kind == 0b01 {
                let size = 1u64 << (39 - 9 * level);
                return Some(Walk {
                    pa: (desc & !(size - 1)) | (va & (size - 1)),
                    level: level as u8,
                    block: true,
                    desc,
                });
            } else {
                return None;
            }
        }
    }
}

/// Map one 4 KiB page, splitting existing blocks as needed.
pub fn map_page(va: u64, pa: u64, flags: MapFlags) -> Result<(), MapError> {
    if va & (PAGE_SIZE - 1) != 0 || pa & (PAGE_SIZE - 1) != 0 {
        return Err(MapError::Alignment);
    }
    if va >> VA_BITS != 0 && va >> VA_BITS != (1 << (64 - VA_BITS)) - 1 {
        // Non-canonical for the configured 48-bit VA layout.
        return Err(MapError::Alignment);
    }
    unsafe {
        let st = &mut *state();
        if !st.active {
            return Err(MapError::NotInitialized);
        }
        let mut table = if va & (1 << 63) != 0 {
            st.root1
        } else {
            st.root0
        };
        for level in 0..3u32 {
            let idx = ((va >> (39 - 9 * level)) & 0x1ff) as usize;
            let desc = (*table).entries[idx];
            let next = if desc & 1 == 0 {
                let child = alloc_table().ok_or(MapError::OutOfTables)?;
                st.tables += 1;
                (*table).entries[idx] = table_desc(child);
                child
            } else {
                match desc & 0b11 {
                    0b11 => (desc & PA_MASK) as *mut PageTable,
                    0b01 => {
                        // Replace the block with a table of smaller blocks /
                        // pages in the *parent* entry. Forgetting this link
                        // made every subsequent page re-split the same block
                        // and exhaust the table pool.
                        let child = split_block(desc, level, &mut st.tables)?;
                        (*table).entries[idx] = table_desc(child);
                        child
                    }
                    _ => return Err(MapError::InvalidDescriptor),
                }
            };
            table = next;
        }
        let idx = ((va >> 12) & 0x1ff) as usize;
        (*table).entries[idx] = page_desc(pa, flags);
        flush_tlb();
        Ok(())
    }
}

/// Alias for [`map_page`], matching the `map(va, pa, flags)` API name.
pub fn map(va: u64, pa: u64, flags: MapFlags) -> Result<(), MapError> {
    map_page(va, pa, flags)
}

/// Map `len` bytes starting at `va` to `pa` with 4 KiB granularity.
pub fn map_range(va: u64, pa: u64, len: u64, flags: MapFlags) -> Result<(), MapError> {
    if va & (PAGE_SIZE - 1) != 0 || pa & (PAGE_SIZE - 1) != 0 {
        return Err(MapError::Alignment);
    }
    let pages = len.div_ceil(PAGE_SIZE);
    for i in 0..pages {
        map_page(va + i * PAGE_SIZE, pa + i * PAGE_SIZE, flags)?;
    }
    Ok(())
}

/// Remove a 4 KiB mapping (splitting a covering block first).
///
/// Returns `Ok(true)` if a mapping was present.
pub fn unmap_page(va: u64) -> Result<bool, MapError> {
    if va & (PAGE_SIZE - 1) != 0 {
        return Err(MapError::Alignment);
    }
    unsafe {
        let st = &mut *state();
        if !st.active {
            return Err(MapError::NotInitialized);
        }
        let mut table = if va & (1 << 63) != 0 {
            st.root1
        } else {
            st.root0
        };
        for level in 0..3u32 {
            let idx = ((va >> (39 - 9 * level)) & 0x1ff) as usize;
            let desc = (*table).entries[idx];
            if desc & 1 == 0 {
                return Ok(false);
            }
            table = match desc & 0b11 {
                0b11 => (desc & PA_MASK) as *mut PageTable,
                0b01 => split_block(desc, level, &mut st.tables)?,
                _ => return Ok(false),
            };
        }
        let idx = ((va >> 12) & 0x1ff) as usize;
        if (*table).entries[idx] & 1 == 0 {
            return Ok(false);
        }
        (*table).entries[idx] = 0;
        flush_tlb();
        Ok(true)
    }
}

/// Alias for [`unmap_page`], matching the `map`/`unmap` naming used in docs.
pub fn unmap(va: u64) -> Result<bool, MapError> {
    unmap_page(va)
}

/// Number of page tables currently allocated from the pool.
pub fn tables_used() -> usize {
    unsafe { *core::ptr::addr_of!(TABLES_USED) }
}

/// Total number of tables in the static pool.
pub const TABLE_POOL_CAPACITY: usize = TABLES_PER_POOL;
