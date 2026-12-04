//! Global kernel heap: an 8 MiB static arena managed by a coalescing
//! first-fit free list.
//!
//! Every block starts with a [`BlockHeader`]; the allocation returned to the
//! caller starts directly after it. Alignment requests larger than 16 bytes
//! are honoured by moving the block header down to the next aligned position
//! (the small front gap is not reclaimed, which is fine for kernel objects).
//!
//! `heap::init()` must run before the first allocation. Allocation failures
//! are reported through the stable `__rust_alloc_error_handler` hook and halt
//! the CPU instead of unwinding/panicking.
use core::alloc::{GlobalAlloc, Layout};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Size of the static arena (32 MiB; BSS must stay below the package base).
pub const HEAP_SIZE: usize = 20 * 1024 * 1024;

const ALIGN: usize = 16;
const HEADER: usize = core::mem::size_of::<BlockHeader>();
const MIN_BLOCK: usize = 32;

#[repr(C)]
struct BlockHeader {
    /// Total block size in bytes, including this header.
    size: usize,
    /// Next free block (only meaningful while the block is free).
    next: *mut BlockHeader,
}

#[repr(C, align(16))]
struct Arena([u8; HEAP_SIZE]);

static mut ARENA: Arena = Arena([0; HEAP_SIZE]);
static mut FREE_HEAD: *mut BlockHeader = core::ptr::null_mut();
static INITIALIZED: AtomicBool = AtomicBool::new(false);
static LOCK: AtomicBool = AtomicBool::new(false);
/// Optional last-resort OOM reporter (installed by the kernel). Stored as a
/// `fn` pointer address so the heap crate stays dependency-free.
static OOM_HOOK: AtomicUsize = AtomicUsize::new(0);

/// The kernel's global allocator.
pub struct KernelHeap;

#[global_allocator]
static ALLOCATOR: KernelHeap = KernelHeap;

struct LockGuard;

impl LockGuard {
    fn acquire() -> Self {
        while LOCK
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        Self
    }
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        LOCK.store(false, Ordering::Release);
    }
}

#[inline]
fn align_up(value: usize, align: usize) -> usize {
    (value + align - 1) & !(align - 1)
}

/// Initialise the heap. Safe to call more than once; only the first call has
/// an effect.
pub fn init() {
    if INITIALIZED.swap(true, Ordering::SeqCst) {
        return;
    }
    unsafe {
        let base = core::ptr::addr_of_mut!(ARENA) as *mut u8;
        let head = base as *mut BlockHeader;
        (*head).size = HEAP_SIZE;
        (*head).next = core::ptr::null_mut();
        FREE_HEAD = head;
    }
}

/// Heap statistics snapshot.
#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    pub total: usize,
    pub free: usize,
    pub used: usize,
    pub free_blocks: usize,
}

/// Current heap statistics.
pub fn stats() -> Stats {
    let _guard = LockGuard::acquire();
    let mut stats = Stats {
        total: HEAP_SIZE,
        ..Stats::default()
    };
    unsafe {
        let mut cur = FREE_HEAD;
        while !cur.is_null() {
            stats.free = stats.free.saturating_add((*cur).size);
            stats.free_blocks += 1;
            cur = (*cur).next;
        }
    }
    stats.used = stats.total.saturating_sub(stats.free);
    stats
}

unsafe fn alloc_impl(size: usize, align: usize) -> *mut u8 {
    let size = size.max(1);
    let align = align.max(ALIGN);
    let mut prev: *mut BlockHeader = core::ptr::null_mut();
    let mut cur = FREE_HEAD;
    while !cur.is_null() {
        let block_start = cur as usize;
        let block_size = (*cur).size;
        let block_end = block_start + block_size;
        // Place the header directly before the aligned payload pointer.
        let payload = align_up(block_start.saturating_add(HEADER), align);
        let header = payload - HEADER;
        let end = payload.saturating_add(size);
        if header >= block_start && end <= block_end {
            let next = (*cur).next;
            let remainder_start = align_up(end, ALIGN);
            let (new_next, allocated_size) = if remainder_start + HEADER + MIN_BLOCK <= block_end {
                let remainder = remainder_start as *mut BlockHeader;
                (*remainder).size = block_end - remainder_start;
                (*remainder).next = next;
                (remainder, remainder_start - header)
            } else {
                // Too small to split: the allocation absorbs the tail.
                (next, block_end - header)
            };
            if prev.is_null() {
                FREE_HEAD = new_next;
            } else {
                (*prev).next = new_next;
            }
            let block = header as *mut BlockHeader;
            (*block).size = allocated_size;
            (*block).next = core::ptr::null_mut();
            return payload as *mut u8;
        }
        prev = cur;
        cur = (*cur).next;
    }
    oom(size, align)
}

/// Install a last-resort OOM handler (for example the kernel's on-screen
/// emergency report). The handler must not allocate and must not return.
pub fn set_oom_hook(hook: fn(size: usize, align: usize) -> !) {
    OOM_HOOK.store(hook as usize, Ordering::Release);
}

/// Last-resort allocation failure path. Prints over the UART, asks the
/// installed hook to visualise the failure, and halts; never allocates and
/// never unwinds.
unsafe fn oom(size: usize, align: usize) -> ! {
    let hook = OOM_HOOK.load(Ordering::Acquire);
    if hook != 0 {
        // SAFETY: only `set_oom_hook` stores this address, and it always
        // stores a valid `fn(usize, usize) -> !` pointer.
        let hook: fn(usize, usize) -> ! = unsafe { core::mem::transmute(hook) };
        hook(size, align);
    }
    rkos_log::logln!(
        "\r\nheap: OUT OF MEMORY (size={} align={}) - halting",
        size,
        align
    );
    rkos_arch::halt()
}

unsafe fn dealloc_impl(ptr: *mut u8) {
    if ptr.is_null() {
        return;
    }
    let block = ptr.sub(HEADER) as *mut BlockHeader;

    // Insert sorted by address, then merge with both neighbours.
    let mut prev: *mut BlockHeader = core::ptr::null_mut();
    let mut cur = FREE_HEAD;
    while !cur.is_null() && (cur as usize) < (block as usize) {
        prev = cur;
        cur = (*cur).next;
    }
    (*block).next = cur;
    if prev.is_null() {
        FREE_HEAD = block;
    } else {
        (*prev).next = block;
    }

    if !cur.is_null() && (block as usize) + (*block).size == cur as usize {
        (*block).size += (*cur).size;
        (*block).next = (*cur).next;
    }
    if !prev.is_null() && (prev as usize) + (*prev).size == block as usize {
        (*prev).size += (*block).size;
        (*prev).next = (*block).next;
    }
}

unsafe impl GlobalAlloc for KernelHeap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if !INITIALIZED.load(Ordering::Acquire) {
            return core::ptr::null_mut();
        }
        let _guard = LockGuard::acquire();
        alloc_impl(layout.size(), layout.align())
    }

    unsafe fn dealloc(&self, ptr: *mut u8, _layout: Layout) {
        if !INITIALIZED.load(Ordering::Acquire) {
            return;
        }
        let _guard = LockGuard::acquire();
        dealloc_impl(ptr);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if ptr.is_null() {
            return self.alloc(Layout::from_size_align_unchecked(new_size, layout.align()));
        }
        let _guard = LockGuard::acquire();
        let new_ptr = alloc_impl(new_size, layout.align());
        if !new_ptr.is_null() {
            let copy = core::cmp::min(layout.size(), new_size);
            core::ptr::copy_nonoverlapping(ptr, new_ptr, copy);
            dealloc_impl(ptr);
        }
        new_ptr
    }
}

/// Stable stand-in for the nightly `#[alloc_error_handler]`. On stable Rust the
/// compiler-generated handler panics; our allocator therefore reports OOM
/// itself in [`oom`] before it could ever return null. This function remains as
/// the explicit hook for direct `handle_alloc_error` calls.
#[no_mangle]
pub extern "C" fn __rust_alloc_error_handler(size: usize, align: usize) -> ! {
    unsafe { oom(size, align) }
}

/// Exercise `Box`, `Vec`, `format!` and freeing; returns `true` on success.
pub fn selftest() -> bool {
    use alloc::boxed::Box;
    use alloc::format;
    use alloc::vec::Vec;

    let before = stats();
    let boxed = Box::new(0x1234_5678_9abc_def0u64);
    let mut vec: Vec<u64> = Vec::with_capacity(1000);
    for i in 0..1000u64 {
        vec.push(i);
    }
    let text = format!("heap-selftest {} {}", *boxed, vec[999]);
    let ok = *boxed == 0x1234_5678_9abc_def0
        && vec.len() == 1000
        && vec[999] == 999
        && text.contains("999");
    let reused = Box::new(42u32);
    let ok = ok && *reused == 42;
    drop(reused);
    drop(text);
    drop(vec);
    drop(boxed);

    let after = stats();
    rkos_log::logln!(
        "heap: Box/Vec(1000)/format {} - free {} KiB -> {} KiB ({} Bloecke), used {} KiB",
        if ok { "OK" } else { "FAIL" },
        before.free / 1024,
        after.free / 1024,
        after.free_blocks,
        after.used / 1024
    );
    ok
}
