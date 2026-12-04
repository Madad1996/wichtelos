//! Random bytes for the rkos PAL (`RandomState`, hash seeds).
//!
//! Primary source: `getrandom(2)` (Linux syscall 278), implemented by the rkos
//! kernel as a small xorshift64* PRNG seeded from the timer, PID and a stack
//! address. It is **not** a cryptographic generator; it is good enough for
//! hash-map seeds and `std`'s per-process randomness. The wrapper retries on
//! `EINTR` and treats a short read as progress.
//!
//! ### Fallback policy
//!
//! If the kernel reports an error (in particular `ENOSYS` on a kernel without
//! the syscall, or if rkos is ever booted with a stub), the remaining bytes
//! are derived from `CLOCK_MONOTONIC`, the PID and a stack address. This is
//! explicitly **not secret** and is only acceptable because rkos is a
//! single-user hobby OS: it keeps `HashMap` iteration order from being
//! constant, it does not protect against an attacker who can observe the
//! clock. The fallback is therefore documented as a degraded mode and not as
//! a CSPRNG replacement.

use rkos_sys::errno::Errno;
use rkos_sys::{abi, nr, syscall};

/// Fill `bytes` with random data (`std::sys::random::fill_bytes`).
pub fn fill_bytes(bytes: &mut [u8]) {
    let mut offset = 0;
    while offset < bytes.len() {
        match getrandom(&mut bytes[offset..]) {
            Ok(0) => {
                // A zero-length result for a non-empty request cannot make
                // progress; use the documented fallback for the rest.
                fallback(&mut bytes[offset..]);
                return;
            }
            Ok(n) => offset += n.min(bytes.len() - offset),
            Err(Errno::EINTR) => continue,
            Err(_) => {
                fallback(&mut bytes[offset..]);
                return;
            }
        }
    }
}

/// One `getrandom(2)` call.
fn getrandom(buf: &mut [u8]) -> Result<usize, Errno> {
    // SAFETY: `buf` is a valid writable slice for the duration of the call.
    let ret = unsafe {
        syscall::syscall3(nr::GETRANDOM, buf.as_mut_ptr() as usize, buf.len(), 0)
    };
    syscall::cvt(ret)
}

/// Non-cryptographic fallback: xorshift64* seeded from time, PID and stack.
///
/// The seed changes between calls because the monotonic clock advances and the
/// stack address of `fill_bytes` varies with the call depth. Documented as
/// degraded entropy, never as a CSPRNG.
fn fallback(bytes: &mut [u8]) {
    let mut ts = rkos_sys::time::Timespec::ZERO;
    let _ = rkos_sys::time::clock_gettime(abi::CLOCK_MONOTONIC, &mut ts);
    let stack = 0u8;
    let mut state = (ts.tv_nsec as u64)
        .wrapping_mul(0x9e37_79b9_7f4a_7c15)
        .wrapping_add(ts.tv_sec as u64)
        .wrapping_add(rkos_sys::process::getpid() as u64)
        .wrapping_add((&stack as *const u8) as usize as u64)
        | 1;

    for chunk in bytes.chunks_mut(8) {
        // xorshift64*
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        let value = state.wrapping_mul(0x2545_f491_4f6c_dd1d);
        let word = value.to_ne_bytes();
        chunk.copy_from_slice(&word[..chunk.len()]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
    use rkos_sys::syscall::mock;

    /// 0 = fill with 0xa5, 1 = ENOSYS, 2 = first call one byte then fill.
    static MODE: AtomicU8 = AtomicU8::new(0);
    static CALLS: AtomicUsize = AtomicUsize::new(0);

    fn handler(nr: usize, args: [usize; 6]) -> i64 {
        if nr != nr::GETRANDOM {
            // The fallback reads the monotonic clock through the same mock.
            return -(Errno::ENOSYS.raw() as i64);
        }
        assert_eq!(args[2], 0, "flags must be 0");
        let ptr = args[0] as *mut u8;
        let len = args[1];
        match MODE.load(Ordering::SeqCst) {
            0 => {
                for index in 0..len {
                    // SAFETY: the mock owns the buffer handed in by `fill_bytes`.
                    unsafe { ptr.add(index).write(0xa5) };
                }
                len as i64
            }
            1 => -(Errno::ENOSYS.raw() as i64),
            _ => {
                if CALLS.fetch_add(1, Ordering::SeqCst) == 0 {
                    // SAFETY: see above.
                    unsafe { ptr.write(1) };
                    1
                } else {
                    // SAFETY: see above.
                    unsafe { ptr.write_bytes(1, len) };
                    len as i64
                }
            }
        }
    }

    /// The mock dispatcher is global; keep all cases in one test function.
    #[test]
    fn getrandom_path_and_fallback() {
        let _guard = crate::MOCK_LOCK.lock().unwrap();
        MODE.store(0, Ordering::SeqCst);
        mock::set(handler);
        let mut buf = [0u8; 16];
        fill_bytes(&mut buf);
        assert_eq!(buf, [0xa5; 16]);

        // ENOSYS: the fallback fills the bytes. Non-zero is the only portable
        // assertion (the seed depends on time and PID).
        MODE.store(1, Ordering::SeqCst);
        let mut fallback = [0u8; 32];
        fill_bytes(&mut fallback);
        assert_ne!(fallback, [0u8; 32], "fallback must produce non-zero bytes");

        // Short reads are retried until the buffer is full.
        MODE.store(2, Ordering::SeqCst);
        CALLS.store(0, Ordering::SeqCst);
        let mut short = [0u8; 4];
        fill_bytes(&mut short);
        assert_eq!(short, [1, 1, 1, 1]);

        mock::clear();
    }
}
