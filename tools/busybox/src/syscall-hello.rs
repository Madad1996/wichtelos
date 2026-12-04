//! Smallest possible Linux/AArch64 ABI test: no libc, no std, raw `svc #0`.
//!
//! It issues exactly two syscalls:
//!
//! 1. `write(1, "hello from syscall abi\n", 22)`  (NR 64)
//! 2. `exit(0)`                                   (NR 93)
//!
//! No startup code, no TLS, no `main`. A kernel that can run this binary has
//! a working EL0 entry, `svc` trap, syscall dispatch, user pointer validation
//! and console write path. If it hangs or faults, the bug is in the kernel's
//! ABI layer, not in libc.
//!
//! Build (see `scripts/fetch-busybox.sh`):
//!
//! ```text
//! rustc --target aarch64-unknown-linux-musl -O -C panic=abort \
//!       -C relocation-model=static -C link-arg=-nostartfiles \
//!       -C link-arg=-no-pie tools/busybox/src/syscall-hello.rs \
//!       -o tools/busybox/aarch64/syscall-hello
//! ```
#![no_std]
#![no_main]

use core::arch::asm;

/// `write` on the asm-generic (arm64) syscall table.
const SYS_WRITE: u64 = 64;
/// `exit` on the asm-generic (arm64) syscall table.
const SYS_EXIT: u64 = 93;

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    // SAFETY: raw exit syscall, never returns.
    unsafe {
        syscall(SYS_EXIT, 1, 0, 0);
    }
    loop {
        core::hint::spin_loop();
    }
}

/// Issue one Linux syscall. `x8` = number, `x0..x2` = arguments, `x0` = result.
///
/// # Safety
/// `nr` must be a valid Linux AArch64 syscall number and the arguments must
/// match its signature; this is exactly what a user program does.
#[inline(always)]
unsafe fn syscall(nr: u64, a0: u64, a1: u64, a2: u64) -> i64 {
    let mut ret: i64;
    // SAFETY: caller guarantees a valid syscall; `svc #0` traps to EL1.
    unsafe {
        asm!(
            "svc #0",
            in("x8") nr,
            inout("x0") a0 => ret,
            in("x1") a1,
            in("x2") a2,
            options(nostack),
        );
    }
    ret
}

/// Linux/AArch64 process entry point (the kernel jumps here at EL0).
#[no_mangle]
pub extern "C" fn _start() -> ! {
    let msg = b"hello from syscall abi\n";
    // SAFETY: this is a normal process entry; both syscalls are valid and the
    // message is a static, readable byte slice.
    unsafe {
        syscall(SYS_WRITE, 1, msg.as_ptr() as u64, msg.len() as u64);
        syscall(SYS_EXIT, 0, 0, 0);
    }
    loop {
        core::hint::spin_loop();
    }
}
