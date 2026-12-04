//! Host tests for the DE heap allocator: alignment, reuse, coalescing and the
//! foreign-pointer guard for mapped surface buffers.

#[path = "../src/heap.rs"]
mod heap;

use core::alloc::Layout;
use heap::FreeList;

#[repr(align(4096))]
struct Region([u8; 256 * 1024]);

static mut REGION: Region = Region([0; 256 * 1024]);

/// Serialises tests: they all manage the same static region.
static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn allocator() -> (std::sync::MutexGuard<'static, ()>, FreeList) {
    let guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut list = FreeList::new();
    // SAFETY: the lock guarantees one test at a time owns REGION.
    unsafe { list.init(core::ptr::addr_of_mut!(REGION) as *mut u8, 256 * 1024) };
    (guard, list)
}

#[test]
fn allocations_are_aligned_and_writable() {
    let (_guard, mut list) = allocator();
    for (size, align) in [(1usize, 1usize), (7, 8), (64, 16), (100, 32), (4096, 64)] {
        let layout = Layout::from_size_align(size, align).unwrap();
        // SAFETY: fresh allocator, single-threaded test.
        let pointer = unsafe { list.allocate(layout) };
        assert!(!pointer.is_null(), "allocation {size} align {align}");
        assert_eq!(pointer as usize % align, 0, "align {align}");
        // SAFETY: the allocation is `size` bytes large.
        unsafe {
            core::ptr::write_bytes(pointer, 0xa5, size);
            assert_eq!(pointer.read(), 0xa5);
        }
        // SAFETY: pointer came from this allocator.
        unsafe { list.deallocate(pointer) };
    }
    assert_eq!(list.used(), 0, "all memory returned");
}

#[test]
fn freed_blocks_are_reused_and_coalesced() {
    let (_guard, mut list) = allocator();
    let layout = Layout::from_size_align(64 * 1024, 16).unwrap();
    // SAFETY: single-threaded use of the test region.
    unsafe {
        let first = list.allocate(layout);
        let second = list.allocate(layout);
        assert!(!first.is_null() && !second.is_null());
        let used = list.used();
        assert!(
            used >= 2 * 64 * 1024 && used <= 2 * (64 * 1024 + 64),
            "used = {used}"
        );

        list.deallocate(first);
        list.deallocate(second);
        assert_eq!(list.used(), 0);

        // After coalescing the whole region is available again.
        let whole = list.allocate(Layout::from_size_align(200 * 1024, 16).unwrap());
        assert!(!whole.is_null(), "coalesced region is reusable");
        list.deallocate(whole);
    }
}

#[test]
fn interleaved_free_does_not_overlap() {
    let (_guard, mut list) = allocator();
    let layout = Layout::from_size_align(4096, 16).unwrap();
    // SAFETY: single-threaded use of the test region.
    unsafe {
        let mut blocks = Vec::new();
        for _ in 0..8 {
            let block = list.allocate(layout);
            assert!(!block.is_null());
            blocks.push(block);
        }
        // Fill each block with its index, free the even ones, reallocate and
        // verify the odd blocks were not touched.
        for (index, block) in blocks.iter().enumerate() {
            core::ptr::write_bytes(*block, index as u8, 4096);
        }
        for index in (0..blocks.len()).step_by(2) {
            list.deallocate(blocks[index]);
        }
        for index in (0..blocks.len()).step_by(2) {
            let block = list.allocate(layout);
            assert!(!block.is_null());
            blocks[index] = block;
        }
        // Reallocation may reuse any free block, so only the untouched odd
        // blocks carry their original tag.
        for index in (1..blocks.len()).step_by(2) {
            assert_eq!(blocks[index].read(), index as u8, "block {index} intact");
        }
        for block in blocks {
            list.deallocate(block);
        }
    }
    assert_eq!(list.used(), 0);
}

#[test]
fn foreign_and_double_frees_are_ignored() {
    let (_guard, mut list) = allocator();
    let layout = Layout::from_size_align(128, 8).unwrap();
    // SAFETY: single-threaded use of the test region.
    unsafe {
        let pointer = list.allocate(layout);
        assert!(!pointer.is_null());
        let used = list.used();
        // A stack pointer is outside the heap: ignored.
        let mut stack = [0u8; 64];
        list.deallocate(stack.as_mut_ptr());
        assert_eq!(list.used(), used);
        // Double free is detected and ignored.
        list.deallocate(pointer);
        assert_eq!(list.used(), 0);
        list.deallocate(pointer);
        assert_eq!(list.used(), 0);
        // The heap still works afterwards.
        let again = list.allocate(layout);
        assert!(!again.is_null());
        list.deallocate(again);
    }
}

#[test]
fn exhaustion_returns_null() {
    let (_guard, mut list) = allocator();
    // Larger than the region.
    // SAFETY: the allocator rejects the request without touching memory.
    let pointer = unsafe { list.allocate(Layout::from_size_align(1024 * 1024, 16).unwrap()) };
    assert!(pointer.is_null());
}
