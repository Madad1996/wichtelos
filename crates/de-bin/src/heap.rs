//! A small first-fit free-list allocator for the desktop process.
//!
//! The DE lives on a fixed 32 MiB BSS heap. The original bump allocator never
//! released memory, which is fine for the steady-state desktop but fatal for
//! wallpaper changes: every decoded image is several MiB and switching a few
//! times would exhaust the heap. This allocator keeps the same fixed region
//! but supports `dealloc` with coalescing, so decoded/scale buffers are
//! returned when the wallpaper changes.
//!
//! Layout: every block starts with a [`HEADER`]-byte allocation header stored
//! immediately in front of the payload (`{block_start, block_size}`). Free
//! blocks use the block start for `{next_free, block_size}`. Free blocks are
//! kept in an address-sorted singly linked list so neighbours coalesce.
//!
//! Only pointers inside the heap are freed; foreign pointers (the DE maps
//! surface shm buffers and wraps them in `Vec`s) are ignored, matching the old
//! no-op dealloc for those mappings.
//!
//! The struct itself is not synchronised. [`crate::sys`] guards the static
//! instance with a spin lock, because the process is single-threaded but a
//! signal/syscall can in principle re-enter the allocator.

use core::alloc::Layout;
use core::ptr;

/// Bytes between a block start and the aligned payload region.
const HEADER: usize = 16;
/// Minimum block size: a free node needs two `usize`s; a split must leave at
/// least this much.
const MIN_BLOCK: usize = 32;
/// End-of-list marker.
pub const NONE: usize = usize::MAX;

/// A first-fit allocator over one caller-owned memory region.
pub struct FreeList {
    base: usize,
    size: usize,
    head: usize,
    used: usize,
}

impl FreeList {
    /// Empty allocator; call [`FreeList::init`] before the first allocation.
    pub const fn new() -> Self {
        Self {
            base: 0,
            size: 0,
            head: NONE,
            used: 0,
        }
    }

    /// Initialise the allocator over `[base, base + size)`.
    ///
    /// # Safety
    ///
    /// The region must be valid, writable, and not used by anything else for
    /// the lifetime of this allocator. It must be at least [`MIN_BLOCK`] bytes
    /// and aligned to at least 16 bytes.
    pub unsafe fn init(&mut self, base: *mut u8, size: usize) {
        self.base = base as usize;
        self.size = size;
        self.used = 0;
        self.head = NONE;
        if size >= MIN_BLOCK {
            // SAFETY: the region is valid and at least MIN_BLOCK bytes.
            unsafe { write_node(self.base, NONE, size) };
            self.head = self.base;
        }
    }

    /// Bytes currently handed out (allocated block size, including headers).
    pub fn used(&self) -> usize {
        self.used
    }

    /// Total size of the region.
    pub fn capacity(&self) -> usize {
        self.size
    }

    /// Whether `ptr` lies inside the managed region.
    fn contains(&self, ptr: *mut u8) -> bool {
        let address = ptr as usize;
        self.size >= MIN_BLOCK && address >= self.base && address < self.base + self.size
    }

    /// Allocate `layout`, or return null when the heap is exhausted.
    ///
    /// # Safety
    ///
    /// The caller must treat the returned pointer as owned by it.
    pub unsafe fn allocate(&mut self, layout: Layout) -> *mut u8 {
        if self.size < MIN_BLOCK {
            return ptr::null_mut();
        }
        let align = layout.align().max(1);
        let size = layout.size().max(1);
        let mut previous = NONE;
        let mut current = self.head;
        while current != NONE {
            // SAFETY: `current` is a free node inside the region.
            let (next, block_size) = unsafe { read_node(current) };
            let payload = match align_up(current + HEADER, align) {
                Some(payload) => payload,
                None => return ptr::null_mut(),
            };
            let end = match payload.checked_add(size) {
                Some(end) => end,
                None => return ptr::null_mut(),
            };
            let required = match align_up(end, 16) {
                Some(required) => required.saturating_sub(current),
                None => return ptr::null_mut(),
            };
            if required <= block_size && required >= HEADER + size {
                // SAFETY: the free node is valid; `required <= block_size`
                // keeps the split inside it.
                unsafe {
                    let leftover = block_size - required;
                    if leftover >= MIN_BLOCK {
                        // Split: the remainder becomes the free node at
                        // `current + required`.
                        write_node(current + required, next, leftover);
                        if previous == NONE {
                            self.head = current + required;
                        } else {
                            let (_, previous_size) = read_node(previous);
                            write_node(previous, current + required, previous_size);
                        }
                        write_header(payload - HEADER, current, required);
                        self.used += required;
                    } else {
                        // Use the whole block.
                        if previous == NONE {
                            self.head = next;
                        } else {
                            let (_, previous_size) = read_node(previous);
                            write_node(previous, next, previous_size);
                        }
                        write_header(payload - HEADER, current, block_size);
                        self.used += block_size;
                    }
                    return payload as *mut u8;
                }
            }
            previous = current;
            current = next;
        }
        ptr::null_mut()
    }

    /// Return an allocation to the free list.
    ///
    /// Pointers outside the managed region and obviously corrupt headers are
    /// ignored, so foreign mappings (surface shm) never touch the heap.
    ///
    /// # Safety
    ///
    /// `ptr` must have been returned by [`FreeList::allocate`] and not freed
    /// already; double frees are detected on a best-effort basis and ignored.
    pub unsafe fn deallocate(&mut self, ptr: *mut u8) {
        if !self.contains(ptr) {
            return;
        }
        let address = ptr as usize;
        if address < self.base + HEADER {
            return;
        }
        // SAFETY: the header sits directly in front of a payload we allocated.
        let (start, total) = unsafe { read_header(address - HEADER) };
        let (Some(start_end), Some(block_end), Some(region_end)) = (
            start.checked_add(HEADER),
            start.checked_add(total),
            self.base.checked_add(self.size),
        ) else {
            return;
        };
        // A double free overwrote the header with a free node; the checked
        // arithmetic above and these bounds turn that into a no-op.
        if start < self.base
            || start_end > address
            || block_end > region_end
            || total < MIN_BLOCK
            || block_end & 15 != 0
            || start & 15 != 0
        {
            return;
        }
        // SAFETY: inserting a validated block into the free list.
        unsafe { self.insert_free(start, total) };
        self.used = self.used.saturating_sub(total);
    }

    /// Insert a free block into the sorted list, merging adjacent neighbours.
    ///
    /// # Safety
    ///
    /// `start..start+size` must be a valid, currently allocated block.
    unsafe fn insert_free(&mut self, start: usize, mut size: usize) {
        let mut previous = NONE;
        let mut current = self.head;
        while current != NONE && current < start {
            // SAFETY: free nodes live inside the region.
            let (next, _) = unsafe { read_node(current) };
            previous = current;
            current = next;
        }
        // Reject overlaps (double free or corrupt list) instead of corrupting.
        if let Some(end) = start.checked_add(size) {
            if current != NONE && end > current {
                return;
            }
        } else {
            return;
        }
        if previous != NONE {
            // SAFETY: `previous` is a free node.
            let (_, previous_size) = unsafe { read_node(previous) };
            if previous + previous_size > start {
                return;
            }
            if previous + previous_size == start {
                // Merge into the previous node, possibly swallowing `current`.
                if current != NONE && start + size == current {
                    // SAFETY: `current` is a free node; extend `previous` over
                    // both blocks.
                    let (current_next, current_size) = unsafe { read_node(current) };
                    unsafe {
                        write_node(previous, current_next, previous_size + size + current_size)
                    };
                } else {
                    // SAFETY: extend the previous node by this block.
                    unsafe { write_node(previous, current, previous_size + size) };
                }
                return;
            }
        }
        let next = if current != NONE && start + size == current {
            // Merge with the following block.
            // SAFETY: `current` is a free node.
            let (next, current_size) = unsafe { read_node(current) };
            size += current_size;
            next
        } else {
            current
        };
        // SAFETY: `start` is a valid block that is being freed.
        unsafe { write_node(start, next, size) };
        if previous == NONE {
            self.head = start;
        } else {
            // SAFETY: `previous` is a free node.
            let (_, previous_size) = unsafe { read_node(previous) };
            unsafe { write_node(previous, start, previous_size) };
        }
    }
}

impl Default for FreeList {
    fn default() -> Self {
        Self::new()
    }
}

fn align_up(value: usize, align: usize) -> Option<usize> {
    debug_assert!(align.is_power_of_two());
    value
        .checked_add(align - 1)
        .map(|value| value & !(align - 1))
}

/// # Safety
///
/// `address` must point to a free node inside the region.
unsafe fn read_node(address: usize) -> (usize, usize) {
    let ptr = address as *const usize;
    // SAFETY: caller guarantees a valid free node.
    unsafe { (ptr.read(), ptr.add(1).read()) }
}

/// # Safety
///
/// `address` must point to a free node with room for two `usize`s.
unsafe fn write_node(address: usize, next: usize, size: usize) {
    let ptr = address as *mut usize;
    // SAFETY: caller guarantees writable space.
    unsafe {
        ptr.write(next);
        ptr.add(1).write(size);
    }
}

/// # Safety
///
/// `address` must point to an allocation header inside the region.
unsafe fn read_header(address: usize) -> (usize, usize) {
    // SAFETY: same as `read_node`.
    unsafe { read_node(address) }
}

/// # Safety
///
/// `address` must point to writable space for an allocation header.
unsafe fn write_header(address: usize, start: usize, size: usize) {
    // SAFETY: same as `write_node`.
    unsafe { write_node(address, start, size) }
}
