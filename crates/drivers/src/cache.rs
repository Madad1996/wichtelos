//! AArch64 data-cache maintenance helpers for DMA-scanned framebuffers and
//! virtio rings. Kept separate from `ramfb` so drivers can use them without
//! pulling in the graphics crate.
use core::arch::asm;

/// Read CTR_EL0 and return the smallest data cache line size in bytes.
fn dcache_line_bytes() -> usize {
    let ctr: u64;
    // SAFETY: reading a system register has no side effects.
    unsafe { asm!("mrs {}, ctr_el0", out(reg) ctr, options(nostack, nomem)) };
    let dmin_line = ((ctr >> 16) & 0xf) as u32;
    (4usize << dmin_line).clamp(16, 2048)
}

fn caches_enabled() -> bool {
    let sctlr: u64;
    // SAFETY: reading a system register has no side effects.
    unsafe { asm!("mrs {}, sctlr_el1", out(reg) sctlr, options(nostack, nomem)) };
    sctlr & (1 << 2) != 0
}

/// Clean+invalidate the data cache for `[addr, addr+len)` (by VA).
///
/// The kernel's RAM is mapped as Normal WBWA inner-shareable with VA == PA, so
/// cache maintenance by VA is the correct operation here.
pub fn dc_clean_invalidate(addr: usize, len: usize) {
    if len == 0 || !caches_enabled() {
        return;
    }
    let line = dcache_line_bytes();
    let start = addr & !(line - 1);
    let end = addr.saturating_add(len);
    let mut p = start;
    while p < end {
        // SAFETY: `dc civac` on a Normal memory mapping. The instruction has
        // memory side effects, hence no `nomem`.
        unsafe { asm!("dc civac, {}", in(reg) p, options(nostack)) };
        p = p.saturating_add(line);
    }
    // SAFETY: ordering the maintenance with respect to memory accesses.
    unsafe { asm!("dsb ish", options(nostack)) };
}

/// Invalidate the data cache for `[addr, addr+len)` without writing back.
pub fn dc_invalidate(addr: usize, len: usize) {
    if len == 0 || !caches_enabled() {
        return;
    }
    let line = dcache_line_bytes();
    let start = addr & !(line - 1);
    let end = addr.saturating_add(len);
    let mut p = start;
    while p < end {
        // SAFETY: `dc ivac` on a Normal memory mapping.
        unsafe { asm!("dc ivac, {}", in(reg) p, options(nostack)) };
        p = p.saturating_add(line);
    }
    // SAFETY: ordering the maintenance with respect to memory accesses.
    unsafe { asm!("dsb ish", options(nostack)) };
}
