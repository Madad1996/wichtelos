//! Per-process user address space with its own TTBR0 page tables.
//!
//! # Design and the kernel-identity limitation
//!
//! The rkos kernel currently executes at its **identity-mapped** address
//! (`0x4020_0000`, TTBR0) and merely *also* maps RAM at
//! `HIGH_BASE + pa` through TTBR1 (`rkos-mm`). A real process switch would
//! move the kernel to TTBR1 and give EL0 an empty TTBR0. That is not possible
//! without changing `rkos-mm`/the kernel, so this module uses the documented
//! pragmatic variant:
//!
//! * [`UserSpace::new`] reads the current `TTBR0_EL1` and **deep-copies** the
//!   kernel's identity mappings (device windows + all RAM) into a *fresh*
//!   table tree owned by the process. Kernel code, the exception vector, the
//!   kernel stack, page tables and kernel heap therefore stay reachable while
//!   the user TTBR0 is active.
//! * The copy is privileged (`AP_USER = 0`), so EL0 cannot touch it.
//! * User mappings are added as 4 KiB pages in that same tree. A mapping that
//!   would overlap a copied kernel entry is rejected with
//!   [`MapError::KernelReserved`]; the kernel's own tables are never modified.
//!
//! The 2 MiB block at [`HEAP_BASE`] (the very start of identity RAM, below the
//! kernel image) is *not* copied: it is reserved for the process `brk` range.
//! The kernel no longer reads its `BootInfo` page there after boot. Everything
//! from the kernel link address upwards stays mapped for EL1.
//!
//! Consequences for the user address layout:
//!
//! * `0x0000_0000_0000_1000` .. `0x0000_0040_0000_0000` (256 GiB) is the
//!   allowed user window, but the parts covered by copied kernel mappings
//!   (the MMIO windows and identity RAM from `0x4020_0000` to `ram_end`) are
//!   unavailable to EL0.
//! * The stack lives at [`STACK_TOP`] (252 GiB), far above RAM, so it is
//!   unaffected.
//! * `brk` starts at [`HEAP_BASE`] (1 GiB) and is limited to
//!   [`HEAP_LIMIT`] (`0x4020_0000`, 2 MiB) before the kernel image. Larger
//!   allocations must use `mmap` in a free high region.
//!
//! All page-table frames and user frames come from [`crate::frame`] (a bump
//! allocator over free RAM on the target, the Rust allocator in host tests).
//! Malformed addresses return [`MapError`]; nothing here panics.

use core::cell::UnsafeCell;
use core::marker::PhantomData;
use core::ptr;
use core::sync::atomic::{AtomicU16, AtomicU64, Ordering};

use alloc::vec::Vec;

use rkos_linux_abi::{Errno, UserMemory, UserPtr};

use crate::frame;

/// Smallest mapping granularity.
pub const PAGE_SIZE: u64 = 4096;
/// First address usable by EL0 (the zero page is never mapped).
pub const USER_MIN: u64 = 0x0000_0000_0000_1000;
/// End (exclusive) of the user virtual address window: 256 GiB.
pub const USER_MAX: u64 = 0x0000_0040_0000_0000;
/// Top of the user stack (252 GiB). The stack grows downwards.
pub const STACK_TOP: u64 = 0x0000_003F_0000_0000;
/// Default user stack reservation: 8 MiB.
pub const STACK_SIZE: u64 = 8 * 1024 * 1024;
/// Start of the `brk` heap (1 GiB).
pub const HEAP_BASE: u64 = 0x0000_0000_4000_0000;
/// First address of the kernel image; [`HEAP_BASE`] .. here is the brk window.
pub const HEAP_LIMIT: u64 = 0x0000_0000_4020_0000;
/// rkos kernel link address (`crates/kernel/kernel-boot/boot.ld`).
pub const KERNEL_BASE: u64 = 0x0000_0000_4020_0000;
/// Provisional userland desktop/application window.
///
/// The freestanding `de.elf`/app images are linked at `0x6000_0000`; the
/// kernel identity clone must leave this VA range free for ET_EXEC loading.
/// 16 MiB covers the 160 KiB text, 8 MiB static heap and BSS.
pub const APP_WINDOW_BASE: u64 = 0x0000_0000_6000_0000;
pub const APP_WINDOW_SIZE: u64 = 64 * 1024 * 1024;

const PA_MASK: u64 = 0x0000_FFFF_FFFF_F000;
const BLOCK_2M: u64 = 2 * 1024 * 1024;
const MAX_TABLES: usize = 1024;

// Descriptor bits (same encoding as `rkos_mm::mmu`).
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

/// Memory type for a mapping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemKind {
    /// Normal memory, write-back write-allocate, inner shareable.
    Normal,
    /// Device memory, Device-nGnRnE, never executable.
    Device,
}

/// Per-mapping attributes.
///
/// Mirrors `rkos_mm::mmu::MapFlags` field for field so the kernel can pass its
/// flags straight through. The MMU crate itself only compiles for AArch64,
/// which is why the struct is defined here as well.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    /// EL0 read/write data (no execute).
    pub const USER_RW: Self = Self {
        kind: MemKind::Normal,
        executable: false,
        user: true,
        writable: true,
    };
    /// EL0 read/execute (no write).
    pub const USER_RX: Self = Self {
        kind: MemKind::Normal,
        executable: true,
        user: true,
        writable: false,
    };
    /// EL0 read-only data (no execute).
    pub const USER_RO: Self = Self {
        kind: MemKind::Normal,
        executable: false,
        user: true,
        writable: false,
    };
    /// EL0 read/write/execute (e.g. a JIT); avoid for normal images.
    pub const USER_RWX: Self = Self {
        kind: MemKind::Normal,
        executable: true,
        user: true,
        writable: true,
    };
    /// Privileged MMIO window.
    pub const DEVICE: Self = Self {
        kind: MemKind::Device,
        executable: false,
        user: false,
        writable: true,
    };

    /// Merge two flag sets for a shared page (permissions are OR'ed).
    pub const fn merged(self, other: Self) -> Self {
        let kind = match (self.kind, other.kind) {
            (MemKind::Device, _) | (_, MemKind::Device) => MemKind::Device,
            _ => MemKind::Normal,
        };
        Self {
            kind,
            executable: self.executable || other.executable,
            user: self.user || other.user,
            writable: self.writable || other.writable,
        }
    }
}

/// Errors returned by the address-space API.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MapError {
    /// Address or length is not 4 KiB aligned.
    Alignment,
    /// Address or length lies outside the user window.
    OutOfRange,
    /// A user page is already mapped at this address.
    AlreadyMapped,
    /// No user page is mapped at this address.
    NotMapped,
    /// A copied kernel (privileged) mapping covers this address.
    KernelReserved,
    /// No free physical frame is left.
    OutOfMemory,
    /// The per-process page-table budget is exhausted.
    OutOfTables,
    /// The MMU is not enabled (or the target has no MMU support).
    NotInitialized,
    /// The operation is not available on this build (host tests).
    Unsupported,
    /// A page-table descriptor had an unexpected type.
    InvalidDescriptor,
}

impl MapError {
    /// Linux errno matching this failure.
    pub const fn errno(self) -> Errno {
        match self {
            MapError::Alignment
            | MapError::OutOfRange
            | MapError::AlreadyMapped
            | MapError::NotMapped
            | MapError::KernelReserved
            | MapError::InvalidDescriptor
            | MapError::NotInitialized => Errno::Inval,
            MapError::OutOfMemory | MapError::OutOfTables => Errno::NoMem,
            MapError::Unsupported => Errno::NoSys,
        }
    }
}

/// A page-table entry resolved by [`UserSpace::walk`].
#[derive(Clone, Copy, Debug)]
pub struct Walk {
    /// Physical address backing the virtual address.
    pub pa: u64,
    /// Translation level (1 = 1 GiB block, 2 = 2 MiB block, 3 = 4 KiB page).
    pub level: u8,
    /// `true` for a block mapping.
    pub block: bool,
    /// Raw descriptor.
    pub desc: u64,
}

impl Walk {
    /// `true` when the mapping is accessible from EL0.
    pub const fn is_user(&self) -> bool {
        self.desc & AP_USER != 0
    }

    /// `true` when EL0 may write through this mapping.
    pub const fn is_writable(&self) -> bool {
        self.desc & AP_USER != 0 && self.desc & AP_RO == 0
    }

    /// `true` when EL0 may execute from this mapping.
    pub const fn is_executable(&self) -> bool {
        self.desc & AP_USER != 0 && self.desc & UXN == 0
    }
}

#[repr(C)]
struct TableRef {
    pa: u64,
    level: u8,
}

/// A process' user address space.
///
/// Not `Send`/`Sync`: page tables and the TTBR0 switch are per-CPU,
/// single-threaded state.
pub struct UserSpace {
    root: u64,
    tables: Vec<TableRef>,
    asid: u16,
    brk: u64,
    brk_base: u64,
    brk_limit: u64,
    kernel_cloned: bool,
    destroyed: bool,
    /// `(va, pa, len)` ranges mapped to physical pages that this space does
    /// **not** own (e.g. `/dev/fb0`). `unmap`/`destroy` must never return
    /// these frames to the frame allocator.
    foreign: Vec<(u64, u64, u64)>,
    /// Scratch buffer for [`UserMemory::copy_string_from_user`].
    string_scratch: UnsafeCell<Vec<u8>>,
    _not_send: PhantomData<*mut ()>,
}

// SAFETY: only used from the single kernel CPU; the raw PhantomData above
// intentionally suppresses auto traits.
unsafe impl Send for UserSpace {}

static NEXT_ASID: AtomicU16 = AtomicU16::new(0);

/// Kernel TTBR0 saved while a user process is active.
///
/// `UserSpace::new` must clone the *kernel* map even when it is called from an
/// `execve` syscall (where TTBR0 currently points at the old user space).
static KERNEL_ROOT: AtomicU64 = AtomicU64::new(0);

/// Remember the kernel TTBR0 for nested `UserSpace::new` calls.
pub(crate) fn set_kernel_root(ttbr0: u64) {
    KERNEL_ROOT.store(ttbr0 & PA_MASK, Ordering::Relaxed);
}

pub(crate) fn kernel_root() -> u64 {
    KERNEL_ROOT.load(Ordering::Relaxed)
}

fn next_asid() -> u16 {
    let n = NEXT_ASID.fetch_add(1, Ordering::Relaxed);
    ((n % 255) + 1) as u16
}

#[inline]
fn table_entry(table: u64, index: usize) -> *mut u64 {
    debug_assert!(index < 512);
    // SAFETY: every table is a 4 KiB aligned frame of 512 u64 entries.
    unsafe { (table as *mut u64).add(index) }
}

#[inline]
fn read_entry(table: u64, index: usize) -> u64 {
    // SAFETY: `table` is a valid table frame and `index < 512`.
    unsafe { ptr::read(table_entry(table, index)) }
}

#[inline]
fn write_entry(table: u64, index: usize, value: u64) {
    // SAFETY: `table` is a valid table frame and `index < 512`.
    unsafe { ptr::write(table_entry(table, index), value) }
}

fn attr_bits(flags: MapFlags) -> u64 {
    let mut bits = AF;
    match flags.kind {
        MemKind::Normal => bits |= SH_INNER, // AttrIndx = 0 (Normal WBWA)
        MemKind::Device => bits |= ATTR_DEVICE | PXN | UXN, // AttrIndx = 1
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

fn flags_from_descriptor(desc: u64) -> MapFlags {
    MapFlags {
        kind: if desc & ATTR_DEVICE != 0 {
            MemKind::Device
        } else {
            MemKind::Normal
        },
        executable: desc & (PXN | UXN) == 0,
        user: desc & AP_USER != 0,
        writable: desc & AP_RO == 0,
    }
}

fn page_desc(pa: u64, flags: MapFlags) -> u64 {
    (pa & PA_MASK) | DESC_PAGE | attr_bits(flags)
}

impl UserSpace {
    /// Create an empty address space.
    ///
    /// On the bare-metal target this snapshots the kernel's current TTBR0
    /// identity map into a fresh private tree (see the module docs); on the
    /// host it only allocates a root table.
    pub fn new() -> Result<Self, MapError> {
        let root = frame::alloc_frame().ok_or(MapError::OutOfMemory)?;
        let mut tables = Vec::new();
        tables.try_reserve(1).map_err(|_| MapError::OutOfMemory)?;
        tables.push(TableRef { pa: root, level: 0 });
        let mut space = Self {
            root,
            tables,
            asid: next_asid(),
            brk: HEAP_BASE,
            brk_base: HEAP_BASE,
            brk_limit: HEAP_LIMIT,
            kernel_cloned: false,
            destroyed: false,
            foreign: Vec::new(),
            string_scratch: UnsafeCell::new(Vec::new()),
            _not_send: PhantomData,
        };
        space.clone_kernel_mappings()?;
        Ok(space)
    }

    /// Physical address of the TTBR0 root table.
    pub const fn root_pa(&self) -> u64 {
        self.root
    }

    /// ASID assigned to this address space.
    pub const fn asid(&self) -> u16 {
        self.asid
    }

    /// Value to write into `TTBR0_EL1` (root | ASID << 48).
    pub const fn ttbr0_value(&self) -> u64 {
        (self.root & PA_MASK) | ((self.asid as u64) << 48)
    }

    /// Current `brk` value.
    pub const fn brk_current(&self) -> u64 {
        self.brk
    }

    /// Move the `brk` window (page aligned, inside the user range).
    ///
    /// The default is [`HEAP_BASE`]..[`HEAP_LIMIT`]. The kernel relocates it
    /// because the rkos identity map occupies `0x4020_0000` upwards; the free
    /// gap below the MMIO window (`0x2000_0000` .. `0x4000_0000`) is a better
    /// place for a Linux process heap.
    pub fn set_brk_window(&mut self, base: u64, limit: u64) -> Result<(), MapError> {
        if base & (PAGE_SIZE - 1) != 0 || limit & (PAGE_SIZE - 1) != 0 {
            return Err(MapError::Alignment);
        }
        if base < USER_MIN || base >= limit || limit > USER_MAX {
            return Err(MapError::OutOfRange);
        }
        self.brk_base = base;
        self.brk_limit = limit;
        self.brk = base;
        Ok(())
    }

    /// `true` if the space contains a copy of the kernel identity map.
    pub const fn has_kernel_mappings(&self) -> bool {
        self.kernel_cloned
    }

    // -- page-table construction --------------------------------------------

    fn alloc_table(&mut self, level: u8) -> Result<u64, MapError> {
        if self.tables.len() >= MAX_TABLES {
            return Err(MapError::OutOfTables);
        }
        let pa = frame::alloc_frame().ok_or(MapError::OutOfMemory)?;
        if self.tables.try_reserve(1).is_err() {
            // SAFETY: the frame is not referenced anywhere yet.
            unsafe { frame::free_frame(pa) };
            return Err(MapError::OutOfMemory);
        }
        self.tables.push(TableRef { pa, level });
        Ok(pa)
    }

    #[cfg(target_arch = "aarch64")]
    fn clone_kernel_mappings(&mut self) -> Result<(), MapError> {
        if !rkos_mm::mmu::is_enabled() {
            return Ok(());
        }
        let saved = kernel_root();
        let ttbr0 = if saved != 0 { saved } else { read_ttbr0_el1() };
        let root = ttbr0 & PA_MASK;
        if root == 0 {
            return Ok(());
        }
        self.kernel_cloned = true;
        // Deep-copy the complete lower-half tree so later kernel updates of
        // its own tables cannot leak into the process (and vice versa).
        self.clone_table(root, self.root, 0)?;
        // Hand [HEAP_BASE, HEAP_LIMIT) to the process brk allocator.
        self.clear_range(HEAP_BASE, HEAP_LIMIT - HEAP_BASE)?;
        // Free the provisional ET_EXEC app window from the copied identity map
        // so de.elf/apps linked at 0x6000_0000 can be loaded.
        self.clear_range(APP_WINDOW_BASE, APP_WINDOW_SIZE)?;
        Ok(())
    }

    #[cfg(not(target_arch = "aarch64"))]
    fn clone_kernel_mappings(&mut self) -> Result<(), MapError> {
        Ok(())
    }

    fn clone_table(&mut self, src: u64, dst: u64, level: u32) -> Result<(), MapError> {
        for index in 0..512usize {
            let desc = read_entry(src, index);
            if desc & 1 == 0 {
                continue;
            }
            let kind = desc & 0b11;
            if kind == DESC_TABLE && level < 3 {
                let child = self.alloc_table((level + 1) as u8)?;
                write_entry(dst, index, child | DESC_TABLE);
                self.clone_table(desc & PA_MASK, child, level + 1)?;
            } else {
                write_entry(dst, index, desc);
            }
        }
        Ok(())
    }

    /// Split a level-1 (1 GiB) or level-2 (2 MiB) block into the next level.
    fn split_block(&mut self, table: u64, index: usize, level: u32) -> Result<(), MapError> {
        if level == 0 || level >= 3 {
            return Err(MapError::InvalidDescriptor);
        }
        let desc = read_entry(table, index);
        if desc & 0b11 != DESC_BLOCK {
            return Err(MapError::InvalidDescriptor);
        }
        let block_size = 1u64 << (39 - 9 * level);
        let child_size = block_size / 512;
        let base = desc & !(block_size - 1);
        let attrs = desc & !PA_MASK;
        let child = self.alloc_table((level + 1) as u8)?;
        for i in 0..512usize {
            let pa = base + i as u64 * child_size;
            let entry = if level == 1 {
                (pa & !(BLOCK_2M - 1)) | (attrs & !0b11) | DESC_BLOCK
            } else {
                (pa & PA_MASK) | (attrs & !0b11) | DESC_PAGE
            };
            write_entry(child, i, entry);
        }
        write_entry(table, index, child | DESC_TABLE);
        Ok(())
    }

    /// Remove the mappings covering `[va, va + len)` from the private tree.
    ///
    /// Unlike [`UserSpace::unmap`] this does not require the pages to be user
    /// pages and never frees the backing frames; it is used once at creation
    /// time to carve out the brk window from the copied kernel map.
    fn clear_range(&mut self, va: u64, len: u64) -> Result<(), MapError> {
        let pages = len.div_ceil(PAGE_SIZE);
        for i in 0..pages {
            self.clear_page(va + i * PAGE_SIZE)?;
        }
        Ok(())
    }

    fn clear_page(&mut self, va: u64) -> Result<(), MapError> {
        let mut table = self.root;
        for level in 0..3u32 {
            let index = ((va >> (39 - 9 * level)) & 0x1ff) as usize;
            let desc = read_entry(table, index);
            if desc & 1 == 0 {
                return Ok(());
            }
            match desc & 0b11 {
                DESC_TABLE => table = desc & PA_MASK,
                DESC_BLOCK => {
                    self.split_block(table, index, level)?;
                    table = read_entry(table, index) & PA_MASK;
                }
                _ => return Ok(()),
            }
        }
        let index = ((va >> 12) & 0x1ff) as usize;
        write_entry(table, index, 0);
        Ok(())
    }

    // -- mapping -------------------------------------------------------------

    fn check_range(&self, va: u64, len: u64) -> Result<(), MapError> {
        if va & (PAGE_SIZE - 1) != 0 || len & (PAGE_SIZE - 1) != 0 {
            return Err(MapError::Alignment);
        }
        let end = va.checked_add(len).ok_or(MapError::OutOfRange)?;
        if va < USER_MIN || end > USER_MAX {
            return Err(MapError::OutOfRange);
        }
        Ok(())
    }

    fn check_byte_range(&self, va: u64, len: u64) -> Result<(), MapError> {
        let end = va.checked_add(len).ok_or(MapError::OutOfRange)?;
        if len != 0 && (va < USER_MIN || end > USER_MAX) {
            return Err(MapError::OutOfRange);
        }
        Ok(())
    }

    /// Map `len` bytes at `va` to freshly allocated zeroed frames.
    ///
    /// `va` and `len` must be 4 KiB aligned and inside the user window. The
    /// whole range is rolled back if one page cannot be mapped.
    pub fn map(&mut self, va: u64, len: u64, flags: MapFlags) -> Result<(), MapError> {
        self.check_range(va, len)?;
        if len == 0 {
            return Ok(());
        }
        let pages = len / PAGE_SIZE;
        for i in 0..pages {
            if let Err(error) = self.map_page(va + i * PAGE_SIZE, flags) {
                // Roll back only the pages this call already installed.
                if i > 0 {
                    let _ = self.unmap(va, i * PAGE_SIZE);
                }
                return Err(error);
            }
        }
        self.flush_tlb_all();
        Ok(())
    }

    fn map_page(&mut self, va: u64, flags: MapFlags) -> Result<(), MapError> {
        let (table, index) = self.ensure_l3(va)?;
        let existing = read_entry(table, index);
        if existing & 1 != 0 {
            return Err(if existing & AP_USER != 0 {
                MapError::AlreadyMapped
            } else {
                MapError::KernelReserved
            });
        }
        let pa = frame::alloc_frame().ok_or(MapError::OutOfMemory)?;
        write_entry(table, index, page_desc(pa, flags));
        Ok(())
    }

    /// Map an existing physical range (e.g. the framebuffer) into the process.
    ///
    /// Unlike [`UserSpace::map`] this does **not** allocate frames; the range
    /// is recorded as *foreign* so `unmap`/`destroy` leave the physical pages
    /// alone. The caller owns the physical memory and must keep it alive.
    pub fn map_physical(
        &mut self,
        va: u64,
        pa: u64,
        len: u64,
        flags: MapFlags,
    ) -> Result<(), MapError> {
        self.check_range(va, len)?;
        if pa & (PAGE_SIZE - 1) != 0 {
            return Err(MapError::Alignment);
        }
        if len == 0 {
            return Ok(());
        }
        let pages = len / PAGE_SIZE;
        for i in 0..pages {
            if let Some(existing) = self.walk(va + i * PAGE_SIZE) {
                return Err(if existing.is_user() {
                    MapError::AlreadyMapped
                } else {
                    MapError::KernelReserved
                });
            }
        }
        for i in 0..pages {
            let (table, index) = match self.ensure_l3(va + i * PAGE_SIZE) {
                Ok(found) => found,
                Err(error) => {
                    self.clear_user_entries(va, i * PAGE_SIZE);
                    return Err(error);
                }
            };
            if read_entry(table, index) & 1 != 0 {
                self.clear_user_entries(va, i * PAGE_SIZE);
                return Err(MapError::AlreadyMapped);
            }
            write_entry(
                table,
                index,
                page_desc(pa + i * PAGE_SIZE, flags),
            );
        }
        self.foreign.push((va, pa, len));
        self.flush_tlb_all();
        Ok(())
    }

    /// Remove a mapping created by [`UserSpace::map_physical`] without freeing
    /// the physical frames.
    pub fn unmap_physical(&mut self, va: u64, len: u64) -> Result<(), MapError> {
        self.check_range(va, len)?;
        let Some(position) = self
            .foreign
            .iter()
            .position(|&(start, _, length)| start == va && length == len)
        else {
            return Err(MapError::NotMapped);
        };
        self.clear_user_entries(va, len);
        self.foreign.remove(position);
        self.flush_tlb_all();
        Ok(())
    }

    /// `true` when at least one page of `[va, va + len)` is a foreign mapping.
    pub fn is_foreign_range(&self, va: u64, len: u64) -> bool {
        if len == 0 {
            return false;
        }
        let end = match va.checked_add(len) {
            Some(end) => end,
            None => return false,
        };
        self.foreign
            .iter()
            .any(|&(start, _, length)| va < start + length && start < end)
    }

    fn is_foreign_page(&self, va: u64) -> bool {
        let page = va & !(PAGE_SIZE - 1);
        self.foreign
            .iter()
            .any(|&(start, _, length)| page >= start && page < start + length)
    }

    /// Clear user PTEs without freeing their frames.
    fn clear_user_entries(&mut self, va: u64, len: u64) {
        if len == 0 {
            return;
        }
        let pages = len / PAGE_SIZE;
        for i in 0..pages {
            let address = va + i * PAGE_SIZE;
            if let Ok((table, index, _)) = self.lookup_leaf(address) {
                write_entry(table, index, 0);
            }
        }
    }

    /// Walk/create levels 0..3 and return the level-3 table plus index.
    fn ensure_l3(&mut self, va: u64) -> Result<(u64, usize), MapError> {
        let mut table = self.root;
        for level in 0..3u32 {
            let index = ((va >> (39 - 9 * level)) & 0x1ff) as usize;
            let desc = read_entry(table, index);
            let next = if desc & 1 == 0 {
                let child = self.alloc_table((level + 1) as u8)?;
                write_entry(table, index, child | DESC_TABLE);
                child
            } else {
                match desc & 0b11 {
                    DESC_TABLE => desc & PA_MASK,
                    DESC_BLOCK => return Err(MapError::KernelReserved),
                    _ => return Err(MapError::InvalidDescriptor),
                }
            };
            table = next;
        }
        Ok((table, ((va >> 12) & 0x1ff) as usize))
    }

    /// Remove a user mapping and free its frames.
    pub fn unmap(&mut self, va: u64, len: u64) -> Result<(), MapError> {
        self.check_range(va, len)?;
        if len == 0 {
            return Ok(());
        }
        let pages = len / PAGE_SIZE;
        // Validate first so a failure leaves the space untouched.
        for i in 0..pages {
            let (_, _, desc) = self.lookup_leaf(va + i * PAGE_SIZE)?;
            if desc & AP_USER == 0 {
                return Err(MapError::KernelReserved);
            }
        }
        for i in 0..pages {
            let address = va + i * PAGE_SIZE;
            let (table, index, desc) = self.lookup_leaf(address)?;
            write_entry(table, index, 0);
            if !self.is_foreign_page(address) {
                // SAFETY: user pages are always backed by frames from our
                // allocator; the mapping is gone now.
                unsafe { frame::free_frame(desc & PA_MASK) };
            }
        }
        self.foreign
            .retain(|&(start, _, length)| !(va < start + length && start < va + len));
        self.flush_tlb_all();
        Ok(())
    }

    /// Remove one 4 KiB user mapping.
    pub fn unmap_page(&mut self, va: u64) -> Result<bool, MapError> {
        if va & (PAGE_SIZE - 1) != 0 {
            return Err(MapError::Alignment);
        }
        if va < USER_MIN || va >= USER_MAX {
            return Err(MapError::OutOfRange);
        }
        match self.lookup_leaf(va) {
            Ok((_, _, desc)) if desc & AP_USER == 0 => Err(MapError::KernelReserved),
            Ok((table, index, desc)) => {
                write_entry(table, index, 0);
                if !self.is_foreign_page(va) {
                    // SAFETY: see `unmap`.
                    unsafe { frame::free_frame(desc & PA_MASK) };
                }
                self.foreign
                    .retain(|&(start, _, length)| !(va >= start && va < start + length));
                self.flush_tlb_all();
                Ok(true)
            }
            Err(MapError::NotMapped) => Ok(false),
            Err(error) => Err(error),
        }
    }

    fn lookup_leaf(&self, va: u64) -> Result<(u64, usize, u64), MapError> {
        let mut table = self.root;
        for level in 0..3u32 {
            let index = ((va >> (39 - 9 * level)) & 0x1ff) as usize;
            let desc = read_entry(table, index);
            if desc & 1 == 0 {
                return Err(MapError::NotMapped);
            }
            match desc & 0b11 {
                DESC_TABLE => table = desc & PA_MASK,
                DESC_BLOCK => return Err(MapError::KernelReserved),
                _ => return Err(MapError::InvalidDescriptor),
            }
        }
        let index = ((va >> 12) & 0x1ff) as usize;
        let desc = read_entry(table, index);
        if desc & 1 == 0 || desc & 0b11 != DESC_PAGE {
            return Err(MapError::NotMapped);
        }
        Ok((table, index, desc))
    }

    /// Translate a virtual address to its physical address.
    ///
    /// Returns mappings for copied kernel entries as well; use
    /// [`UserSpace::walk`] and [`Walk::is_user`] to distinguish them.
    pub fn translate(&self, va: u64) -> Option<u64> {
        self.walk(va).map(|w| w.pa)
    }

    /// Walk the page tables.
    pub fn walk(&self, va: u64) -> Option<Walk> {
        if va >> 48 != 0 {
            return None;
        }
        let mut table = self.root;
        let mut level = 0u32;
        loop {
            let index = ((va >> (39 - 9 * level)) & 0x1ff) as usize;
            let desc = read_entry(table, index);
            if desc & 1 == 0 {
                return None;
            }
            match desc & 0b11 {
                DESC_TABLE if level < 3 => {
                    table = desc & PA_MASK;
                    level += 1;
                }
                DESC_BLOCK if level > 0 => {
                    let block_size = 1u64 << (39 - 9 * level);
                    return Some(Walk {
                        pa: (desc & !(block_size - 1)) | (va & (block_size - 1)),
                        level: level as u8,
                        block: true,
                        desc,
                    });
                }
                DESC_PAGE if level == 3 => {
                    return Some(Walk {
                        pa: (desc & PA_MASK) | (va & (PAGE_SIZE - 1)),
                        level: 3,
                        block: false,
                        desc,
                    });
                }
                _ => return None,
            }
        }
    }

    /// `true` when no mapping exists anywhere in `[va, va + len)`.
    pub fn region_is_free(&self, va: u64, len: u64) -> bool {
        if self.check_range(va, len).is_err() {
            return false;
        }
        let pages = len.div_ceil(PAGE_SIZE);
        (0..pages).all(|i| self.walk(va + i * PAGE_SIZE).is_none())
    }

    // -- user memory access --------------------------------------------------

    fn user_mapping(&self, va: u64) -> Result<Walk, MapError> {
        let walk = self.walk(va).ok_or(MapError::NotMapped)?;
        if !walk.is_user() {
            return Err(MapError::KernelReserved);
        }
        Ok(walk)
    }

    /// Copy bytes **out of** user memory (kernel destination).
    pub fn read_bytes(&self, va: u64, dst: &mut [u8]) -> Result<(), MapError> {
        self.check_byte_range(va, dst.len() as u64)?;
        let mut done = 0usize;
        while done < dst.len() {
            let address = va + done as u64;
            let walk = self.user_mapping(address)?;
            let page_left = PAGE_SIZE - (address & (PAGE_SIZE - 1));
            let n = core::cmp::min(dst.len() - done, page_left as usize);
            // SAFETY: the mapping is present and user-owned; the frame is
            // identity mapped in the kernel's current TTBR0.
            unsafe {
                ptr::copy_nonoverlapping(walk.pa as *const u8, dst.as_mut_ptr().add(done), n);
            }
            done += n;
        }
        Ok(())
    }

    /// Copy bytes **into** user memory (kernel source).
    ///
    /// Permissions are not enforced here: the ELF loader writes read-only
    /// segments through their physical frames. Use [`UserMemory::copy_to_user`]
    /// for syscall paths that must honour `AP_RO`.
    pub fn write_bytes(&self, va: u64, src: &[u8]) -> Result<(), MapError> {
        self.check_byte_range(va, src.len() as u64)?;
        let mut done = 0usize;
        while done < src.len() {
            let address = va + done as u64;
            let walk = self.user_mapping(address)?;
            let page_left = PAGE_SIZE - (address & (PAGE_SIZE - 1));
            let n = core::cmp::min(src.len() - done, page_left as usize);
            // SAFETY: see `read_bytes`.
            unsafe {
                ptr::copy_nonoverlapping(src.as_ptr().add(done), walk.pa as *mut u8, n);
            }
            done += n;
        }
        Ok(())
    }

    /// Write one `u64` into user memory (relocations).
    pub fn write_u64(&self, va: u64, value: u64) -> Result<(), MapError> {
        if va & 7 != 0 {
            return Err(MapError::Alignment);
        }
        self.write_bytes(va, &value.to_le_bytes())
    }

    /// Read one `u64` from user memory.
    pub fn read_u64(&self, va: u64) -> Result<u64, MapError> {
        if va & 7 != 0 {
            return Err(MapError::Alignment);
        }
        let mut bytes = [0u8; 8];
        self.read_bytes(va, &mut bytes)?;
        Ok(u64::from_le_bytes(bytes))
    }

    /// Clean the D-cache and invalidate the I-cache for an executable range.
    pub fn flush_icache(&self, va: u64, len: u64) {
        let pages = len.div_ceil(PAGE_SIZE);
        for i in 0..pages {
            if let Some(walk) = self.walk(va + i * PAGE_SIZE) {
                let pa = walk.pa & !(PAGE_SIZE - 1);
                frame::clean_inval_dcache(pa);
                frame::inval_icache(pa);
            }
        }
        frame::sync_caches();
    }

    // -- brk -----------------------------------------------------------------

    /// Grow or shrink the `brk` heap.
    ///
    /// Returns the new (page rounded) break, or the unchanged old value when
    /// the request is outside `[HEAP_BASE, HEAP_LIMIT]` or cannot be mapped.
    pub fn brk(&mut self, requested: u64) -> u64 {
        if requested == 0 {
            return self.brk;
        }
        if requested < self.brk_base || requested > self.brk_limit {
            return self.brk;
        }
        let new = (requested + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
        if new > self.brk {
            if self
                .map(self.brk, new - self.brk, MapFlags::USER_RW)
                .is_err()
            {
                return self.brk;
            }
        } else if new < self.brk {
            if self.unmap(new, self.brk - new).is_err() {
                return self.brk;
            }
        }
        self.brk = new;
        self.brk
    }

    // -- activation ----------------------------------------------------------

    /// Switch `TTBR0_EL1` to this address space.
    ///
    /// The returned guard restores the previous TTBR0 on drop. The caller
    /// **must** drop it before the `UserSpace` (otherwise the CPU would keep
    /// walking freed tables).
    ///
    /// # Safety
    /// Must run at EL1 with the MMU enabled and the copied kernel identity map
    /// in place. Only one address space may be active per CPU.
    pub unsafe fn activate(&mut self) -> Result<Activation, MapError> {
        #[cfg(target_arch = "aarch64")]
        {
            if self.destroyed || !self.kernel_cloned {
                return Err(MapError::NotInitialized);
            }
            if !rkos_mm::mmu::is_enabled() {
                return Err(MapError::NotInitialized);
            }
            let previous = read_ttbr0_el1();
            // SAFETY: caller guarantees EL1/MMU and exclusive use.
            unsafe { write_ttbr0_el1(self.ttbr0_value()) };
            self.flush_tlb_all();
            Ok(Activation { previous })
        }
        #[cfg(not(target_arch = "aarch64"))]
        {
            let _ = self;
            Err(MapError::Unsupported)
        }
    }

    /// Install this address space in `TTBR0_EL1` without a restore guard.
    ///
    /// Used by `execve`: the runner's outer [`Activation`] guard still holds
    /// the kernel TTBR0 and restores it when the process finally exits.
    ///
    /// # Safety
    /// Must run at EL1 with the MMU enabled and the copied kernel identity map
    /// in place.
    pub unsafe fn install(&mut self) -> Result<(), MapError> {
        #[cfg(target_arch = "aarch64")]
        {
            if self.destroyed || !self.kernel_cloned {
                return Err(MapError::NotInitialized);
            }
            if !rkos_mm::mmu::is_enabled() {
                return Err(MapError::NotInitialized);
            }
            // SAFETY: caller guarantees EL1/MMU.
            unsafe { write_ttbr0_el1(self.ttbr0_value()) };
            self.flush_tlb_all();
            Ok(())
        }
        #[cfg(not(target_arch = "aarch64"))]
        {
            let _ = self;
            Err(MapError::Unsupported)
        }
    }

    /// Free all user frames and page tables.
    ///
    /// The space must not be active.
    pub fn destroy(&mut self) {
        if self.destroyed {
            return;
        }
        self.release();
        self.destroyed = true;
    }

    /// Fork: duplicate all user mappings into a new address space.
    ///
    /// Owned pages are copied eagerly (no COW yet); foreign device mappings
    /// (e.g. the framebuffer) are shared by physical address. Kernel mappings
    /// are cloned by [`UserSpace::new`] as usual.
    pub fn fork_from(parent: &UserSpace) -> Result<Self, MapError> {
        if parent.destroyed {
            return Err(MapError::NotInitialized);
        }
        let mut child = Self::new()?;
        child.brk = parent.brk;
        child.brk_base = parent.brk_base;
        child.brk_limit = parent.brk_limit;
        if let Err(error) = child.copy_user_tree(parent, parent.root, 0, 0) {
            child.destroy();
            return Err(error);
        }
        Ok(child)
    }

    /// Alias used by the process layer.
    pub fn clone_for_child(&self) -> Result<Self, MapError> {
        Self::fork_from(self)
    }

    fn copy_user_tree(
        &mut self,
        parent: &UserSpace,
        table: u64,
        level: u32,
        va_base: u64,
    ) -> Result<(), MapError> {
        for index in 0..512usize {
            let desc = read_entry(table, index);
            if desc & 1 == 0 {
                continue;
            }
            let kind = desc & 0b11;
            if level < 3 && kind == DESC_TABLE {
                let shift = 39 - 9 * level;
                let child_base = va_base | ((index as u64) << shift);
                self.copy_user_tree(parent, desc & PA_MASK, level + 1, child_base)?;
                continue;
            }
            if level != 3 || kind != DESC_PAGE || desc & AP_USER == 0 {
                continue;
            }
            let va = va_base + index as u64 * PAGE_SIZE;
            let pa = desc & PA_MASK;
            let flags = flags_from_descriptor(desc);
            if parent.is_foreign_pa(pa) {
                // Device windows (framebuffer) must not be inherited writable:
                // a forked app must not get DE-only write access.
                let mut child_flags = flags;
                child_flags.writable = false;
                self.map_physical(va, pa, PAGE_SIZE, child_flags)?;
            } else {
                let new_pa = frame::alloc_frame().ok_or(MapError::OutOfMemory)?;
                // SAFETY: both frames are 4 KiB RAM frames.
                unsafe {
                    ptr::copy_nonoverlapping(
                        pa as *const u8,
                        new_pa as *mut u8,
                        PAGE_SIZE as usize,
                    );
                }
                if let Err(error) = self.map_owned_page(va, new_pa, flags) {
                    // SAFETY: the frame is not mapped anywhere yet.
                    unsafe { frame::free_frame(new_pa) };
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    /// Map an already allocated frame that this space owns.
    fn map_owned_page(&mut self, va: u64, pa: u64, flags: MapFlags) -> Result<(), MapError> {
        let (table, index) = self.ensure_l3(va)?;
        if read_entry(table, index) & 1 != 0 {
            return Err(MapError::AlreadyMapped);
        }
        write_entry(table, index, page_desc(pa, flags));
        Ok(())
    }

    /// Replace the complete address space (used by `execve`).
    ///
    /// Frees all previous mappings/tables, then builds a fresh root with the
    /// kernel mappings. Foreign mappings (framebuffer) are dropped *without*
    /// freeing their frames. The ASID is kept, so stale TLB entries are
    /// invalidated before the new image runs.
    pub fn reset(&mut self) -> Result<(), MapError> {
        if !self.destroyed {
            self.release();
        }
        let root = frame::alloc_frame().ok_or(MapError::OutOfMemory)?;
        self.root = root;
        self.tables.clear();
        self.tables.try_reserve(1).map_err(|_| MapError::OutOfMemory)?;
        self.tables.push(TableRef { pa: root, level: 0 });
        self.brk = HEAP_BASE;
        self.brk_base = HEAP_BASE;
        self.brk_limit = HEAP_LIMIT;
        self.kernel_cloned = false;
        self.destroyed = false;
        self.foreign.clear();
        self.string_scratch.get_mut().clear();
        self.clone_kernel_mappings()?;
        Ok(())
    }

    /// Free frames/tables but keep the `UserSpace` value usable.
    fn release(&mut self) {
        self.flush_tlb_all();
        // Free user-backed 4 KiB pages first (level-3 tables only). Foreign
        // ranges belong to a device and are never returned to the allocator.
        for table in &self.tables {
            if table.level != 3 {
                continue;
            }
            for index in 0..512usize {
                let desc = read_entry(table.pa, index);
                if desc & 1 != 0 && desc & 0b11 == DESC_PAGE && desc & AP_USER != 0 {
                    let pa = desc & PA_MASK;
                    if self.is_foreign_pa(pa) {
                        continue;
                    }
                    // SAFETY: user pages come from `frame::alloc_frame`.
                    unsafe { frame::free_frame(pa) };
                }
            }
        }
        // Then return the page-table frames themselves.
        for table in &self.tables {
            // SAFETY: every tracked frame was allocated by `alloc_table`.
            unsafe { frame::free_frame(table.pa) };
        }
        self.tables.clear();
        self.foreign.clear();
        self.string_scratch.get_mut().clear();
    }

    /// `true` when `pa` belongs to a foreign (device) mapping.
    fn is_foreign_pa(&self, pa: u64) -> bool {
        self.foreign
            .iter()
            .any(|&(_, start, length)| pa >= start && pa < start + length)
    }

    /// Invalidate the complete TLB of this PE.
    ///
    /// Not `aside1is`: the kernel does not depend on ASID-tagged TLB entries.
    /// On HVF (Apple silicon, `-accel hvf -cpu host`) an `aside1is` for the
    /// ASID in `TTBR0_EL1[55:48]` did **not** remove the previous process'
    /// translation of a user VA. Every rkos application is linked at the same
    /// `0x6000_0000` base, so after `de` -> `terminal` the new process fetched
    /// the old image's instructions through the stale entry (the memory and
    /// the page tables were correct; `at s1e0r` reported the new frame). A
    /// full invalidate is the operation that is guaranteed here, and it also
    /// covers the map/unmap/mprotect sites below.
    fn flush_tlb_all(&self) {
        #[cfg(target_arch = "aarch64")]
        // SAFETY: TLB maintenance is valid at EL1.
        unsafe {
            core::arch::asm!(
                "dsb ishst",
                "tlbi vmalle1is",
                "dsb ish",
                "isb",
                options(nostack)
            );
        }
    }
}

impl Drop for UserSpace {
    fn drop(&mut self) {
        self.destroy();
    }
}

/// Guard returned by [`UserSpace::activate`].
pub struct Activation {
    previous: u64,
}

impl Activation {
    /// The `TTBR0_EL1` value that was active before the switch.
    pub const fn previous_ttbr0(&self) -> u64 {
        self.previous
    }

    /// Restore the previous TTBR0 without waiting for `Drop`.
    pub fn restore(mut self) {
        self.apply();
    }

    fn apply(&mut self) {
        #[cfg(target_arch = "aarch64")]
        {
            // SAFETY: restoring a value previously read from TTBR0_EL1.
            unsafe { write_ttbr0_el1(self.previous) };
            // SAFETY: barrier/isb only.
            unsafe {
                core::arch::asm!(
                    "dsb ishst",
                    "tlbi vmalle1is",
                    "dsb ish",
                    "isb",
                    options(nostack)
                );
            }
        }
    }
}

impl Drop for Activation {
    fn drop(&mut self) {
        self.apply();
    }
}

// -- UserMemory --------------------------------------------------------------

impl UserMemory for UserSpace {
    fn copy_from_user(&self, src: UserPtr, dst: &mut [u8]) -> Result<(), Errno> {
        if dst.is_empty() {
            return Ok(());
        }
        self.validate_read(src, dst.len() as u64)?;
        self.read_bytes(src.0, dst).map_err(|_| Errno::Fault)
    }

    fn copy_to_user(&self, dst: UserPtr, src: &[u8]) -> Result<(), Errno> {
        if src.is_empty() {
            return Ok(());
        }
        self.validate_write(dst, src.len() as u64)?;
        self.write_bytes(dst.0, src).map_err(|_| Errno::Fault)
    }

    fn copy_string_from_user(&self, src: UserPtr, max: usize) -> Result<&str, Errno> {
        if src.is_null() {
            return Err(Errno::Fault);
        }
        if max == 0 {
            return Ok("");
        }
        // SAFETY: the runner is single-threaded; the scratch buffer is only
        // borrowed for the duration of this call.
        let buffer = unsafe { &mut *self.string_scratch.get() };
        buffer.clear();
        if buffer.try_reserve(max.min(4096)).is_err() {
            return Err(Errno::NoMem);
        }
        let mut terminated = false;
        for offset in 0..max {
            let va = src.0.checked_add(offset as u64).ok_or(Errno::Fault)?;
            let walk = self.user_mapping(va).map_err(|_| Errno::Fault)?;
            // SAFETY: the byte is inside a user-owned mapped frame.
            let byte = unsafe { ptr::read(walk.pa as *const u8) };
            if byte == 0 {
                terminated = true;
                break;
            }
            buffer.push(byte);
        }
        if !terminated {
            return Err(Errno::Inval);
        }
        let text = core::str::from_utf8(buffer).map_err(|_| Errno::Inval)?;
        Ok(text)
    }

    fn validate_read(&self, start: UserPtr, len: u64) -> Result<(), Errno> {
        self.validate_user_range(start.0, len, false)
    }

    fn validate_write(&self, start: UserPtr, len: u64) -> Result<(), Errno> {
        self.validate_user_range(start.0, len, true)
    }

    fn map_anon(&mut self, va: u64, len: u64, prot: u64) -> Result<(), Errno> {
        let flags = MapFlags {
            kind: MemKind::Normal,
            executable: prot & crate::devices::PROT_EXEC != 0,
            user: true,
            writable: prot & crate::devices::PROT_WRITE != 0,
        };
        self.map(va, len, flags).map_err(|error| error.errno())
    }

    fn map_phys(&mut self, va: u64, phys: u64, len: u64, prot: u64) -> Result<(), Errno> {
        // Device windows (fb0) are mapped uncached; the normal-user flag is
        // still set so EL0 can access them.
        let flags = MapFlags {
            kind: MemKind::Device,
            executable: false,
            user: true,
            writable: prot & crate::devices::PROT_WRITE != 0,
        };
        self.map_physical(va, phys, len, flags)
            .map_err(|error| error.errno())
    }

    fn unmap(&mut self, va: u64, len: u64) -> Result<(), Errno> {
        UserSpace::unmap(self, va, len).map_err(|error| error.errno())
    }
}

impl UserSpace {
    fn validate_user_range(&self, va: u64, len: u64, write: bool) -> Result<(), Errno> {
        if len == 0 {
            return Ok(());
        }
        let end = va.checked_add(len).ok_or(Errno::Fault)?;
        if va < USER_MIN || end > USER_MAX {
            return Err(Errno::Fault);
        }
        let first = va & !(PAGE_SIZE - 1);
        let last = (end - 1) & !(PAGE_SIZE - 1);
        let mut page = first;
        loop {
            let walk = self.walk(page).ok_or(Errno::Fault)?;
            if !walk.is_user() || (write && !walk.is_writable()) {
                return Err(Errno::Fault);
            }
            if page == last {
                break;
            }
            page += PAGE_SIZE;
        }
        Ok(())
    }
}

// -- system register helpers -------------------------------------------------

#[cfg(target_arch = "aarch64")]
pub(crate) fn read_ttbr0_el1() -> u64 {
    let value: u64;
    // SAFETY: read-only system register access at EL1.
    unsafe { core::arch::asm!("mrs {}, ttbr0_el1", out(reg) value, options(nostack)) };
    value
}

#[cfg(not(target_arch = "aarch64"))]
pub(crate) fn read_ttbr0_el1() -> u64 {
    0
}

#[cfg(target_arch = "aarch64")]
pub(crate) unsafe fn write_ttbr0_el1(value: u64) {
    // SAFETY: caller guarantees EL1.
    unsafe {
        core::arch::asm!("msr ttbr0_el1, {value}", "isb", value = in(reg) value, options(nostack));
    }
}

#[cfg(target_arch = "aarch64")]
pub(crate) fn read_vbar_el1() -> u64 {
    let value: u64;
    // SAFETY: read-only system register access at EL1.
    unsafe { core::arch::asm!("mrs {}, vbar_el1", out(reg) value, options(nostack)) };
    value
}

#[cfg(not(target_arch = "aarch64"))]
pub(crate) fn read_vbar_el1() -> u64 {
    0
}

#[cfg(target_arch = "aarch64")]
pub(crate) unsafe fn write_vbar_el1(value: u64) {
    // SAFETY: caller guarantees a valid 2 KiB aligned vector table.
    unsafe {
        core::arch::asm!("msr vbar_el1, {value}", "isb", value = in(reg) value, options(nostack));
    }
}
