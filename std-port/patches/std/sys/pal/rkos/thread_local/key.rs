//! Key-based thread-local storage for rkos.
//!
//! `target_thread_local` is disabled for `aarch64-rkos`, so `std` uses the
//! generic `sys/thread_local/os.rs` implementation: every `thread_local!` gets
//! a process-wide [`Key`] and each thread stores one pointer per key. This
//! module provides the five primitives that implementation expects
//! (`create`, `destroy`, `get`, `set`, plus the destructor runner):
//!
//! * the key space is a monotonic counter, so keys are never reused (matching
//!   `pthread_key_create`'s observable behaviour for the lifetime of a
//!   process),
//! * the per-thread store is one page (`layout::BLOCK_SIZE`) allocated with
//!   `mmap` when the thread first touches TLS, addressed through
//!   `TPIDR_EL0`,
//! * `create` records the destructor; [`run_dtors`] runs the destructors in
//!   reverse key order for up to [`layout::MAX_DTOR_ROUNDS`] rounds at thread
//!   exit (POSIX semantics: a destructor may store a new value).
//!
//! All functions are called from inside `std`'s TLS machinery and therefore
//! must not allocate through the global allocator on the fast path. `get` and
//! `set` only touch the TLS block; `create` is allocation-free as well.

use core::ptr;

use crate::sync::atomic::{AtomicUsize, Ordering};

use rkos_sys::mm;
use rkos_sys::thread as sys;

use super::layout::{self, MAX_KEYS};

/// A process-wide TLS key.
///
/// `0` is `std`'s `KEY_SENTVAL` and never handed out; valid keys are
/// `1..MAX_KEYS`.
pub type Key = usize;

/// Next key to hand out. Starts at 1 because 0 is the sentinel.
static NEXT_KEY: AtomicUsize = AtomicUsize::new(1);

/// Destructor table, indexed by key. `0` means "no destructor".
static DTORS: [AtomicUsize; MAX_KEYS] = [const { AtomicUsize::new(0) }; MAX_KEYS];

/// The thread pointer of the calling thread (`TPIDR_EL0`).
#[inline]
fn current_block() -> *mut u8 {
    sys::get_tls() as *mut u8
}

/// Validate a block pointer stored in `TPIDR_EL0`.
///
/// # Safety
/// `block` must be null or a pointer previously returned by [`alloc_block`].
unsafe fn validate(block: *mut u8) -> *mut u8 {
    if block.is_null() {
        return block;
    }
    let magic = unsafe { ptr::read_volatile(block as *const u64) };
    if magic != layout::MAGIC {
        rtabort!("rkos std: corrupt TLS block at {block:p}");
    }
    block
}

/// Allocate a zeroed TLS block and return its address.
///
/// The block is *not* installed in `TPIDR_EL0`; the caller decides whether it
/// belongs to the current thread (main thread) or to a thread it is about to
/// clone (passed through `CLONE_SETTLS`).
///
/// Returns `None` when the kernel cannot map the page.
pub fn alloc_block() -> Option<*mut u8> {
    let block = mm::mmap_anon(layout::BLOCK_SIZE).ok()?;
    // `mmap_anon` already returns zeroed memory; the explicit zeroing keeps
    // the invariant even if a future kernel hands out recycled pages.
    unsafe { ptr::write_bytes(block, 0, layout::BLOCK_SIZE) };
    unsafe { ptr::write_volatile(block as *mut u64, layout::MAGIC) };
    debug_assert_eq!(block as usize % layout::TP_ALIGN, 0);
    Some(block)
}

/// Unmap a TLS block allocated by [`alloc_block`].
///
/// # Safety
/// `block` must be null or a pointer from [`alloc_block`] that is no longer
/// the `TPIDR_EL0` of a live thread.
pub unsafe fn free_block(block: *mut u8) {
    if block.is_null() {
        return;
    }
    let _ = mm::munmap(block as usize, layout::BLOCK_SIZE);
}

/// Return the current thread's block, allocating and installing one if the
/// thread has not used TLS yet.
fn ensure_block() -> *mut u8 {
    let block = current_block();
    if !block.is_null() {
        return unsafe { validate(block) };
    }
    let Some(block) = alloc_block() else {
        rtabort!("rkos std: out of memory for a TLS block");
    };
    sys::set_tls(block as usize);
    block
}

/// Initialise TLS for the current thread.
///
/// Called lazily by [`set`] and, for the main thread, from the PAL `init` hook
/// so that the first `thread_local!` access does not need an allocation.
pub fn init_thread() {
    let _ = ensure_block();
}

/// Create a new TLS key with an optional destructor.
///
/// Aborts (like `pthread_key_create` running out of keys) when the key space
/// is exhausted.
pub fn create(dtor: Option<unsafe extern "C" fn(*mut u8)>) -> Key {
    let key = NEXT_KEY.fetch_add(1, Ordering::Relaxed);
    if key >= MAX_KEYS {
        // Keep the counter from wrapping into the sentinel value.
        NEXT_KEY.store(MAX_KEYS, Ordering::Relaxed);
        rtabort!("rkos std: out of TLS keys");
    }
    let dtor = match dtor {
        Some(f) => f as usize,
        None => 0,
    };
    DTORS[key].store(dtor, Ordering::Relaxed);
    key
}

/// Delete a TLS key.
///
/// Valid values stored under the key stay in the owning threads' blocks (they
/// are unreachable without the key). Keys are never reused, so a late `get`
/// can never observe another variable's value.
pub unsafe fn destroy(key: Key) {
    if layout::is_valid_key(key) {
        DTORS[key].store(0, Ordering::Relaxed);
    }
}

/// Read the value stored under `key` for the current thread.
///
/// Returns null for the sentinel key, an out-of-range key, and for a thread
/// that has not used TLS yet.
///
/// # Safety
/// `key` must have been returned by [`create`] ([`destroy`] invalidates it).
pub unsafe fn get(key: Key) -> *mut u8 {
    let Some(offset) = layout::slot_offset(key) else {
        return ptr::null_mut();
    };
    let block = current_block();
    if block.is_null() {
        return ptr::null_mut();
    }
    let block = unsafe { validate(block) };
    unsafe { ptr::read_volatile(block.add(offset) as *const *mut u8) }
}

/// Store `value` under `key` for the current thread.
///
/// # Safety
/// `key` must have been returned by [`create`]; `value` must be null or a
/// pointer the key's destructor can handle.
pub unsafe fn set(key: Key, value: *mut u8) {
    let Some(offset) = layout::slot_offset(key) else {
        rtabort!("rkos std: set on invalid TLS key {key}");
    };
    let block = ensure_block();
    unsafe { ptr::write_volatile(block.add(offset) as *mut *mut u8, value) };
}

/// Run all TLS destructors of the current thread.
///
/// Runs in rounds: a destructor may store a new value under a key (the std
/// `guard` key uses this to defer `rt::thread_cleanup` by one round), so the
/// table is swept repeatedly until a round finds nothing to do. The number of
/// rounds is capped at [`layout::MAX_DTOR_ROUNDS`].
///
/// Must only be called on the thread that owns the block, after the thread's
/// Rust entry point has returned.
pub unsafe fn run_dtors() {
    let block = current_block();
    if block.is_null() {
        return;
    }
    let block = unsafe { validate(block) };
    let limit = NEXT_KEY.load(Ordering::Relaxed).min(MAX_KEYS);

    for _round in 0..layout::MAX_DTOR_ROUNDS {
        let mut ran = false;
        // Reverse order: mimic the LIFO order of a native TLS destructor list
        // and of the std `destructors::list` implementation.
        for key in (1..limit).rev() {
            let Some(offset) = layout::slot_offset(key) else {
                continue;
            };
            let slot = unsafe { block.add(offset) as *mut *mut u8 };
            let value = unsafe { ptr::read_volatile(slot) };
            if value.is_null() {
                continue;
            }
            // Clear before running: the destructor re-reads the key and must
            // see a null value (std's destroy_value sets a sentinel itself).
            unsafe { ptr::write_volatile(slot, ptr::null_mut()) };
            ran = true;
            let dtor = DTORS[key].load(Ordering::Relaxed);
            if dtor != 0 {
                // SAFETY: `dtor` was stored by `create` as this function type
                // and the key is still alive (keys are never reused).
                let dtor: unsafe extern "C" fn(*mut u8) =
                    unsafe { core::mem::transmute::<usize, unsafe extern "C" fn(*mut u8)>(dtor) };
                unsafe { dtor(value) };
            }
        }
        if !ran {
            return;
        }
    }
    // A destructor kept resurrecting values; stop instead of hanging exit.
}
