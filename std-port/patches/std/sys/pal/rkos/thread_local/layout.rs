//! Pure layout arithmetic for the rkos key-based TLS block.
//!
//! `target_thread_local` is **off** for `aarch64-rkos`: the kernel does not
//! allocate ELF TLS segments for EL0, so `std` selects the key-based
//! `sys/thread_local/os.rs` implementation. Every thread owns one page-sized
//! *TLS block*; `TPIDR_EL0` points at it and the generic key implementation
//! indexes it by [`slot_offset`].
//!
//! Keeping the arithmetic in a `std`-free module makes it unit-testable on the
//! host (`std-port/host-tests`); the actual register access lives in
//! `rkos_sys::thread::{get_tls, set_tls}`.
//!
//! Block layout (little endian, one 4 KiB page):
//!
//! ```text
//! offset 0x00  magic   u64  "RKOSTLS1"
//! offset 0x08  owner   u64  reserved / thread id (diagnostics)
//! offset 0x10  slot[0] *mut u8   -- key 0 is the "no key" sentinel
//! offset 0x18  slot[1] *mut u8
//! ...
//! offset 0x10 + 8*127  slot[127] *mut u8
//! ```
//!
//! The first page is deliberately not shared with anything else: `TPIDR_EL0`
//! is the only pointer the thread needs, which keeps `key::get` a single
//! register read plus one load.

/// Smallest mapping unit of the rkos kernel.
pub const PAGE_SIZE: usize = 4096;

/// Number of TLS keys a thread block can hold (key `0` is reserved).
///
/// Linux uses 1024 `PTHREAD_KEYS_MAX` keys; libstd itself creates fewer than
/// twenty (`thread::current`, the guard key and one per `thread_local!`).
/// 128 leaves plenty of room while keeping the block compact.
pub const MAX_KEYS: usize = 128;

/// Alignment of the block pointer stored in `TPIDR_EL0`.
pub const TP_ALIGN: usize = 16;

/// Size of one TLS block. One page fits [`MAX_KEYS`] pointers comfortably.
pub const BLOCK_SIZE: usize = PAGE_SIZE;

/// Magic value at the start of every block (`"RKOSTLS1"` little endian).
pub const MAGIC: u64 = u64::from_le_bytes(*b"RKOSTLS1");

/// Offset of the first key slot.
pub const SLOT_BASE: usize = 16;

/// Offset of `key`'s slot inside the block, or `None` for key `0` and keys
/// beyond [`MAX_KEYS`].
///
/// Key `0` is the sentinel used by `sys/thread_local/key/racy.rs`
/// (`KEY_SENTVAL = 0`), so it is never handed out and has no slot.
pub const fn slot_offset(key: usize) -> Option<usize> {
    if key == 0 || key >= MAX_KEYS {
        return None;
    }
    let offset = SLOT_BASE + key * core::mem::size_of::<*mut u8>();
    if offset + core::mem::size_of::<*mut u8>() > BLOCK_SIZE {
        return None;
    }
    Some(offset)
}

/// Whether `key` is a valid, in-range TLS key (`1..MAX_KEYS`).
pub const fn is_valid_key(key: usize) -> bool {
    key != 0 && key < MAX_KEYS
}

/// Round `value` up to the next multiple of `align` (`align` a power of two).
///
/// Returns `None` on overflow; used for thread-stack sizing and for the
/// guard-page layout in `thread.rs`.
pub const fn align_up(value: usize, align: usize) -> Option<usize> {
    if align == 0 || !align.is_power_of_two() {
        return None;
    }
    match value.checked_add(align - 1) {
        Some(v) => Some(v & !(align - 1)),
        None => None,
    }
}

/// Number of full destructor rounds before giving up.
///
/// POSIX requires at least `PTHREAD_DESTRUCTOR_ITERATIONS` (4) rounds; the
/// std `guard` module needs three (`DEFER` -> `RUN` -> `thread_cleanup`).
/// 32 is a hard stop so a destructor that keeps re-arming itself cannot hang
/// thread exit.
pub const MAX_DTOR_ROUNDS: usize = 32;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_zero_is_the_sentinel() {
        assert_eq!(slot_offset(0), None);
        assert!(!is_valid_key(0));
    }

    #[test]
    fn keys_are_packed_and_in_bounds() {
        let mut last_end = 0;
        for key in 1..MAX_KEYS {
            let offset = slot_offset(key).expect("in-range key has a slot");
            assert_eq!(offset % core::mem::align_of::<*mut u8>(), 0);
            assert!(offset >= SLOT_BASE);
            assert!(offset >= last_end);
            let end = offset + core::mem::size_of::<*mut u8>();
            assert!(end <= BLOCK_SIZE, "slot {key} ends at {end}");
            last_end = end;
        }
    }

    #[test]
    fn out_of_range_keys_are_rejected() {
        assert_eq!(slot_offset(MAX_KEYS), None);
        assert_eq!(slot_offset(usize::MAX), None);
    }

    #[test]
    fn block_is_page_sized_and_tp_aligned() {
        assert_eq!(BLOCK_SIZE, PAGE_SIZE);
        assert_eq!(BLOCK_SIZE % TP_ALIGN, 0);
        assert!(SLOT_BASE + MAX_KEYS * 8 <= BLOCK_SIZE);
    }

    #[test]
    fn align_up_handles_edges() {
        assert_eq!(align_up(0, 4096), Some(0));
        assert_eq!(align_up(1, 4096), Some(4096));
        assert_eq!(align_up(4096, 4096), Some(4096));
        assert_eq!(align_up(4097, 4096), Some(8192));
        assert_eq!(align_up(123, 16), Some(128));
        assert_eq!(align_up(usize::MAX, 16), None);
        assert_eq!(align_up(1, 3), None);
        assert_eq!(align_up(1, 0), None);
    }

    #[test]
    fn magic_is_ascii_identifiable() {
        assert_eq!(&MAGIC.to_le_bytes(), b"RKOSTLS1");
    }
}
