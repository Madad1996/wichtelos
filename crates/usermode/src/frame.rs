//! Physical frame source for user pages and page tables.
//!
//! On the bare-metal target user memory is backed by a **bump allocator over
//! free RAM** plus a small free list, not by the 8 MiB kernel heap: an 8 MiB
//! EL0 stack alone would already fill the kernel heap. Frames start at
//! [`FRAME_BASE_MARGIN`] above `RAM_BASE`, which leaves the kernel image,
//! `.bss` (kernel heap, page-table pool, ramfb) and stack untouched. The
//! kernel currently maps all of RAM identity in TTBR0 and at
//! `HIGH_BASE + pa` in TTBR1, so a returned physical address is directly
//! dereferenceable by EL1.
//!
//! Host test builds use the normal Rust allocator instead; a "physical
//! address" is then simply an aligned heap pointer, which keeps the
//! page-table walk and the `UserMemory` copies testable without hardware.

use crate::space::PAGE_SIZE;

/// First usable frame on the bare-metal target: `RAM_BASE + 64 MiB`.
///
/// The rkos kernel image starts at `0x4020_0000` (2 MiB above `RAM_BASE`); its
/// `.bss` holds the 8 MiB kernel heap, the 512 KiB page-table pool and the
/// 3 MiB ramfb backing store. 64 MiB leaves ample headroom for a growing
/// kernel while yielding ~960 MiB of user frames on the default 1 GiB QEMU
/// machine (and ~3.9 GiB with `-m 4096`).
pub const FRAME_BASE_MARGIN: u64 = 64 * 1024 * 1024;

#[cfg(not(target_arch = "aarch64"))]
pub fn reserve_package(_start: u64, _len: u64) {}

#[cfg(target_arch = "aarch64")]
pub use target::*;

#[cfg(not(target_arch = "aarch64"))]
pub use host::*;

#[cfg(not(target_arch = "aarch64"))]
mod host {
    use super::*;
    use alloc::alloc::{alloc_zeroed, dealloc};
    use core::alloc::Layout;

    #[inline]
    fn layout() -> Option<Layout> {
        Layout::from_size_align(PAGE_SIZE as usize, PAGE_SIZE as usize).ok()
    }

    /// Allocate one zeroed 4 KiB "frame" from the host allocator.
    pub fn alloc_frame() -> Option<u64> {
        let layout = layout()?;
        // SAFETY: non-zero layout, alloc_zeroed returns null on failure.
        let ptr = unsafe { alloc_zeroed(layout) };
        if ptr.is_null() {
            None
        } else {
            Some(ptr as u64)
        }
    }

    /// Return a frame previously obtained from [`alloc_frame`].
    ///
    /// # Safety
    /// `pa` must come from [`alloc_frame`] and must not be used any more.
    pub unsafe fn free_frame(pa: u64) {
        if pa == 0 {
            return;
        }
        if let Some(layout) = layout() {
            // SAFETY: guaranteed by the caller (allocated with the same layout).
            unsafe { dealloc(pa as *mut u8, layout) };
        }
    }

    /// No cache maintenance is needed on the host.
    pub fn clean_inval_dcache(_pa: u64) {}

    /// No cache maintenance is needed on the host.
    pub fn inval_icache(_pa: u64) {}

    /// No-op on the host.
    pub fn sync_caches() {}
}

#[cfg(target_arch = "aarch64")]
mod target {
    use super::*;
    use core::sync::atomic::{AtomicU64, Ordering};

    use rkos_mm::mmu::{ram_end, RAM_BASE};

    const NULL: u64 = 0;

    /// VA/PA range reserved for the ET_EXEC app window (see `space`).
    const APP_START: u64 = 0x0000_0000_6000_0000;
    const APP_END: u64 = APP_START + 64 * 1024 * 1024;

    /// Next never-used frame (0 = not initialised yet).
    static NEXT: AtomicU64 = AtomicU64::new(NULL);
    /// System package range (bootloader-owned, never allocatable).
    static PKG_START: AtomicU64 = AtomicU64::new(NULL);
    static PKG_END: AtomicU64 = AtomicU64::new(NULL);
    /// Head of the singly linked free list; the next pointer is stored in the
    /// first eight bytes of each freed frame.
    static FREE: AtomicU64 = AtomicU64::new(NULL);

    fn first_frame() -> u64 {
        let base = RAM_BASE.saturating_add(FRAME_BASE_MARGIN);
        (base + PAGE_SIZE - 1) & !(PAGE_SIZE - 1)
    }

    #[inline]
    fn zero(pa: u64) {
        // SAFETY: pa is a 4 KiB aligned, identity-mapped RAM frame.
        unsafe { core::ptr::write_bytes(pa as *mut u8, 0, PAGE_SIZE as usize) };
    }

    /// Reserve the bootloader-owned system package so user pages never
    /// overwrite it. Must be called before the first `alloc_frame`.
    pub fn reserve_package(start: u64, len: u64) {
        if start == NULL || len == 0 {
            return;
        }
        let end = (start.saturating_add(len) + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
        PKG_START.store(start & !(PAGE_SIZE - 1), Ordering::Release);
        PKG_END.store(end, Ordering::Release);
    }

    /// Allocate one zeroed 4 KiB frame, or `None` when free RAM is exhausted.
    pub fn alloc_frame() -> Option<u64> {
        // Reuse a freed frame first.
        loop {
            let head = FREE.load(Ordering::Acquire);
            if head == NULL {
                break;
            }
            // SAFETY: freed frames store their successor in the first 8 bytes.
            let next = unsafe { core::ptr::read(head as *const u64) };
            if FREE
                .compare_exchange(head, next, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                zero(head);
                return Some(head);
            }
        }

        let mut cur = NEXT.load(Ordering::Relaxed);
        if cur == NULL {
            cur = first_frame();
            NEXT.store(cur, Ordering::Relaxed);
        }
        if cur >= APP_START && cur < APP_END {
            cur = APP_END;
            NEXT.store(cur, Ordering::Relaxed);
        }
        let pkg_start = PKG_START.load(Ordering::Acquire);
        let pkg_end = PKG_END.load(Ordering::Acquire);
        if pkg_start != NULL && cur >= pkg_start && cur < pkg_end {
            cur = pkg_end;
            NEXT.store(cur, Ordering::Relaxed);
        }
        let end = ram_end();
        loop {
            let next = cur.checked_add(PAGE_SIZE)?;
            if next > end {
                return None;
            }
            match NEXT.compare_exchange(cur, next, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => {
                    zero(cur);
                    return Some(cur);
                }
                Err(actual) => {
                    if actual.checked_add(PAGE_SIZE)? > end {
                        return None;
                    }
                    cur = actual;
                }
            }
        }
    }

    /// Return a frame to the free list.
    ///
    /// # Safety
    /// `pa` must come from [`alloc_frame`], must be a 4 KiB aligned RAM frame
    /// and must no longer be mapped anywhere.
    pub unsafe fn free_frame(pa: u64) {
        if pa == NULL {
            return;
        }
        loop {
            let head = FREE.load(Ordering::Acquire);
            // SAFETY: the frame is free; park the old head in its first word.
            unsafe { core::ptr::write(pa as *mut u64, head) };
            if FREE
                .compare_exchange(head, pa, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return;
            }
        }
    }

    /// Clean and invalidate the D-cache line(s) covering a physical frame.
    ///
    /// `pa` is also a valid identity-mapped virtual address in the kernel's
    /// current TTBR0, which is what the cache-maintenance instruction needs.
    pub fn clean_inval_dcache(pa: u64) {
        let mut line = pa & !63;
        let end = pa + PAGE_SIZE;
        while line < end {
            // SAFETY: `dc civac` is available at EL1 and `line` is mapped.
            unsafe { core::arch::asm!("dc civac, {}", in(reg) line, options(nostack)) };
            line += 64;
        }
    }

    /// Invalidate the I-cache line(s) covering a physical frame.
    pub fn inval_icache(pa: u64) {
        let mut line = pa & !63;
        let end = pa + PAGE_SIZE;
        while line < end {
            // SAFETY: `ic ivau` is available at EL1 and `line` is mapped.
            unsafe { core::arch::asm!("ic ivau, {}", in(reg) line, options(nostack)) };
            line += 64;
        }
    }

    /// Ensure the cache-maintenance operations have completed.
    pub fn sync_caches() {
        // SAFETY: plain barrier instructions.
        unsafe {
            core::arch::asm!("dsb ish", "isb", options(nostack));
        }
    }
}
