//! x86_64 page tables for M1: a 1:1 identity map of the low 4 GiB with 2 MiB
//! pages, plus an explicit 2 MiB mapping for a GOP framebuffer above 4 GiB.
//!
//! M1 deliberately has no high-half kernel, no per-process address spaces and
//! no W^X yet. The kernel runs at 0x0010_0000 and every physical address it
//! touches (kernel, stack, BootInfo, framebuffer) is reachable with its
//! physical address. That keeps the handoff simple and is enough for a
//! visible screen; M2 can replace this with a proper high-half layout.

use core::arch::asm;
use core::ptr::addr_of_mut;

const PRESENT: u64 = 1 << 0;
const WRITABLE: u64 = 1 << 1;
const HUGE: u64 = 1 << 7;
const GLOBAL: u64 = 1 << 8;
const ADDR_MASK: u64 = 0x000f_ffff_ffff_f000;

/// Low identity mapping is built for this many GiB (2 MiB pages).
const LOW_GIB: usize = 4;
/// 2 MiB page size.
const PAGE_2M: u64 = 0x20_0000;
/// Upper bound of the 4-level paging address space (512 GiB).
const MAX_PHYS: u64 = 512 * 1024 * 1024 * 1024;

#[repr(C, align(4096))]
pub struct PageTable {
    pub entries: [u64; 512],
}

impl PageTable {
    pub const fn zeroed() -> Self {
        Self { entries: [0; 512] }
    }
}

static mut PML4: PageTable = PageTable::zeroed();
static mut PDPT_LOW: PageTable = PageTable::zeroed();
static mut PD_LOW: [PageTable; LOW_GIB] = [const { PageTable::zeroed() }; LOW_GIB];
/// Number of spare tables for a framebuffer outside the low identity map.
const EXTRA_TABLES: usize = 8;
static mut EXTRA: [PageTable; EXTRA_TABLES] = [const { PageTable::zeroed() }; EXTRA_TABLES];
static mut EXTRA_USED: usize = 0;

unsafe fn alloc_table() -> *mut PageTable {
    // SAFETY: single-threaded boot path; EXTRA_USED is only touched here.
    unsafe {
        let used = addr_of_mut!(EXTRA_USED);
        if *used >= EXTRA_TABLES {
            // Out of static tables: return null and let the caller skip the
            // mapping (the screen will then fault visibly instead of writing
            // through a bogus pointer).
            return core::ptr::null_mut();
        }
        let base = addr_of_mut!(EXTRA) as *mut PageTable;
        let table = base.add(*used);
        *used += 1;
        table
    }
}

/// Map one 2 MiB page at physical address `addr` (must be 2 MiB aligned).
unsafe fn map_2m(addr: u64) {
    let pml4_idx = ((addr >> 39) & 0x1ff) as usize;
    let pdpt_idx = ((addr >> 30) & 0x1ff) as usize;
    let pd_idx = ((addr >> 21) & 0x1ff) as usize;

    // SAFETY: PML4 lives for the whole kernel lifetime and this is the boot
    // thread.
    unsafe {
        let pml4 = addr_of_mut!(PML4);

        if (*pml4).entries[pml4_idx] & PRESENT == 0 {
            let table = alloc_table();
            if table.is_null() {
                return;
            }
            (*pml4).entries[pml4_idx] = table as u64 | PRESENT | WRITABLE;
        }
        let pdpt = ((*pml4).entries[pml4_idx] & ADDR_MASK) as *mut PageTable;

        if (*pdpt).entries[pdpt_idx] & PRESENT == 0 {
            let table = alloc_table();
            if table.is_null() {
                return;
            }
            (*pdpt).entries[pdpt_idx] = table as u64 | PRESENT | WRITABLE;
        }
        let pd = ((*pdpt).entries[pdpt_idx] & ADDR_MASK) as *mut PageTable;

        (*pd).entries[pd_idx] = addr | PRESENT | WRITABLE | HUGE | GLOBAL;
    }
}

/// Add a 2 MiB mapping for `[base, base + size)` when it lies above 4 GiB.
///
/// Framebuffers below 4 GiB are already covered by the low identity map. A
/// missing mapping above 4 GiB would page-fault on the first pixel write; that
/// is exactly what this function prevents on hardware whose GOP BAR is high.
unsafe fn map_framebuffer(base: u64, size: u64) {
    if base == 0 || size == 0 {
        return;
    }
    let start = base & !(PAGE_2M - 1);
    let end = match base.checked_add(size) {
        Some(end) => end.saturating_add(PAGE_2M - 1) & !(PAGE_2M - 1),
        None => return,
    };
    let mut addr = start;
    while addr < end {
        // The low identity map already covers [0, 4 GiB).
        if addr >= 4 * 1024 * 1024 * 1024 && addr < MAX_PHYS {
            // SAFETY: addr is 2 MiB aligned and inside the 4-level range.
            unsafe { map_2m(addr) };
        }
        addr = match addr.checked_add(PAGE_2M) {
            Some(next) => next,
            None => break,
        };
    }
}

/// Enable `EFER.NXE` so future mappings can carry the no-execute bit.
unsafe fn enable_nxe() {
    let (mut lo, mut hi): (u32, u32);
    // SAFETY: EFER is a valid architectural MSR on x86_64.
    unsafe {
        asm!("rdmsr", in("ecx") 0xC000_0080u32, out("eax") lo, out("edx") hi, options(nomem, nostack));
        lo |= 1 << 11; // NXE
        asm!("wrmsr", in("ecx") 0xC000_0080u32, in("eax") lo, in("edx") hi, options(nomem, nostack));
    }
}

/// Build the kernel page tables and return the physical PML4 address (CR3).
///
/// # Safety
/// Must be called exactly once during boot, before the caller switches CR3.
pub unsafe fn init(fb_base: u64, fb_size: u64) -> u64 {
    // SAFETY: single-threaded boot path; all tables are static and zeroed.
    unsafe {
        let pml4 = addr_of_mut!(PML4);
        let pdpt = addr_of_mut!(PDPT_LOW);
        let pds = addr_of_mut!(PD_LOW) as *mut PageTable;

        (*pml4).entries[0] = pdpt as u64 | PRESENT | WRITABLE;

        for i in 0..LOW_GIB {
            let pd = pds.add(i);
            (*pdpt).entries[i] = pd as u64 | PRESENT | WRITABLE;
            for j in 0..512 {
                let addr = (i * 512 + j) as u64 * PAGE_2M;
                (*pd).entries[j] = addr | PRESENT | WRITABLE | HUGE | GLOBAL;
            }
        }

        map_framebuffer(fb_base, fb_size);
        enable_nxe();

        pml4 as u64
    }
}

/// Load CR3 with the kernel page tables.
///
/// The kernel's code, stack and data are identity mapped both before and
/// after the switch, so no instruction pointer fixup is needed.
///
/// # Safety
/// `cr3` must be a valid PML4 physical address with the current instruction,
/// stack and data mapped.
pub unsafe fn activate(cr3: u64) {
    // SAFETY: caller guarantees a valid PML4 and a self-mapped switch.
    unsafe {
        asm!("mov cr3, {}", in(reg) cr3, options(nostack, preserves_flags));
        asm!("mfence", options(nostack, preserves_flags));
    }
}

/// Current CR3 (for log output).
pub fn current_cr3() -> u64 {
    let cr3: u64;
    // SAFETY: CR3 is always readable at CPL0.
    unsafe {
        asm!("mov {}, cr3", out(reg) cr3, options(nomem, nostack, preserves_flags));
    }
    cr3
}
