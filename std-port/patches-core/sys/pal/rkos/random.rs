//! Randomness for `std` (core snapshot): `getrandom(2)` with a fallback.
//!
//! The rkos kernel currently answers `-ENOSYS`; in that case we mix the
//! monotonic clock, stack/heap addresses and a counter so `HashMap` seeding is
//! at least not constant. This is **not** a CSPRNG; `std-time` replaces this
//! module with the real implementation once `getrandom` exists.

use core::sync::atomic::{AtomicU64, Ordering};

use crate::ptr;

static COUNTER: AtomicU64 = AtomicU64::new(0x9e37_79b9_7f4a_7c15);

/// Fill `bytes` with random data.
pub fn fill_bytes(bytes: &mut [u8]) {
    let mut offset = 0;
    while offset < bytes.len() {
        let want = (bytes.len() - offset).min(256);
        let ret = unsafe {
            crate::sys::pal::rkos::cvt(rkos_sys::syscall::syscall3(
                rkos_sys::nr::GETRANDOM,
                bytes[offset..].as_mut_ptr() as usize,
                want,
                0,
            ) as isize)
        };
        match ret {
            Ok(n) if n > 0 => offset += n.min(want),
            _ => {
                // Fallback: deterministic-but-diverse mix.
                for chunk in bytes[offset..].chunks_mut(8) {
                    let mut value = COUNTER.fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::Relaxed);
                    value ^= monotonic_nanos();
                    value ^= (ptr::from_ref(&value).addr() as u64).rotate_left(17);
                    let encoded = value.to_ne_bytes();
                    chunk.copy_from_slice(&encoded[..chunk.len()]);
                }
                return;
            }
        }
    }
}

fn monotonic_nanos() -> u64 {
    let mut ts = rkos_sys::time::Timespec::ZERO;
    match rkos_sys::time::clock_gettime(rkos_sys::abi::CLOCK_MONOTONIC, &mut ts) {
        Ok(()) => (ts.tv_sec as u64).wrapping_mul(1_000_000_000).wrapping_add(ts.tv_nsec as u64),
        Err(_) => 0,
    }
}

/// Seed for `HashMap`'s `RandomState`.
pub fn hashmap_random_keys() -> (u64, u64) {
    let mut buf = [0u8; 16];
    fill_bytes(&mut buf);
    let k1 = u64::from_ne_bytes(buf[..8].try_into().unwrap());
    let k2 = u64::from_ne_bytes(buf[8..].try_into().unwrap());
    (k1, k2)
}
