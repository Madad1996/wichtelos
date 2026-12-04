//! `System` allocator on top of `mmap`/`munmap`.
//!
//! No libc, so every allocation is one anonymous private mapping:
//!
//! ```text
//! page-aligned base ──► [ 16-byte header ][ padding ][ user data ... ][ pad ]
//!                         base | len            ▲
//!                                               └── returned pointer (aligned)
//! ```
//!
//! The header stores the mapping base and its page-rounded length so `dealloc`
//! can `munmap` without knowing the layout. This is correct but not fast: the
//! M2 milestone replaces it with a size-class heap on top of `brk`/`mmap`
//! (see `docs/STD-PORT.md`). For M1 it keeps `Vec`, `String` and `format!`
//! small and simple.

use crate::alloc::Layout;

/// Minimum alignment guaranteed by the allocator (AArch64).
const MIN_ALIGN: usize = 16;

/// Page size of the rkos user address space.
const PAGE_SIZE: usize = 4096;
/// Bytes stored in front of every user pointer: base + mapped length.
const HEADER: usize = 2 * core::mem::size_of::<usize>();

#[inline]
fn round_up(value: usize, align: usize) -> Option<usize> {
    value.checked_add(align - 1).map(|v| v & !(align - 1))
}

/// Read `(base, mapped_len)` from the header in front of `ptr`.
#[inline]
unsafe fn header(ptr: *mut u8) -> (*mut u8, usize) {
    // SAFETY: every pointer returned by `alloc` has a 16-byte header.
    unsafe {
        let header = ptr.sub(HEADER) as *const usize;
        let base = header.read() as *mut u8;
        let len = header.add(1).read();
        (base, len)
    }
}

/// Allocate `layout.size()` bytes with `layout.align()` alignment.
///
/// # Safety
/// `layout` must have a non-zero size (Rust's `GlobalAlloc` contract).
pub unsafe fn alloc(layout: Layout) -> *mut u8 {
    let size = layout.size().max(1);
    let align = layout.align().max(MIN_ALIGN);
    let Some(total) = size
        .checked_add(align)
        .and_then(|v| v.checked_add(HEADER))
        .and_then(|v| round_up(v, PAGE_SIZE))
    else {
        return core::ptr::null_mut();
    };

    // SAFETY: anonymous mapping of `total` bytes; the kernel returns a
    // page-aligned address or an errno.
    let base = match unsafe { rkos_sys::mm::mmap_anon(total) } {
        Ok(ptr) if !ptr.is_null() => ptr,
        _ => return core::ptr::null_mut(),
    };

    let user = (base as usize + HEADER + align - 1) & !(align - 1);
    // SAFETY: the mapping is at least `HEADER + align + size` bytes, so the
    // header slot in front of `user` is inside the mapping.
    unsafe {
        let slot = (user - HEADER) as *mut usize;
        slot.write(base as usize);
        slot.add(1).write(total);
    }
    user as *mut u8
}

/// Allocate zeroed memory. Anonymous `mmap` already returns zeroed pages.
///
/// # Safety
/// See [`alloc`].
pub unsafe fn alloc_zeroed(layout: Layout) -> *mut u8 {
    unsafe { alloc(layout) }
}

/// Free a pointer returned by [`alloc`].
///
/// # Safety
/// `ptr` must come from [`alloc`]/[`alloc_zeroed`]/[`realloc`] with the same
/// layout.
pub unsafe fn dealloc(ptr: *mut u8, _layout: Layout) {
    if ptr.is_null() {
        return;
    }
    // SAFETY: the header was written by `alloc`.
    let (base, len) = unsafe { header(ptr) };
    let _ = rkos_sys::mm::munmap(base as usize, len);
}

/// Resize an allocation, copying the overlapping prefix.
///
/// # Safety
/// `ptr` must be a live allocation for `layout`.
pub unsafe fn realloc(ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
    if layout.align() <= MIN_ALIGN && layout.align() <= new_size {
        // Fall through to the generic copy: we cannot grow in place without
        // `mremap`'s exact semantics.
    }
    // SAFETY: `ptr`/`layout` are valid, `new_size` is the requested size.
    unsafe {
        let new_layout = Layout::from_size_align_unchecked(new_size, layout.align());
        let new_ptr = alloc(new_layout);
        if !new_ptr.is_null() {
            let copy = layout.size().min(new_size);
            core::ptr::copy_nonoverlapping(ptr, new_ptr, copy);
            dealloc(ptr, layout);
        }
        new_ptr
    }
}

