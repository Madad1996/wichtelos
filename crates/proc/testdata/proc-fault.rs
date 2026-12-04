//! Fault acceptance program for the kernel process layer: dereferences NULL
//! after one line of output, so the kernel must report
//! `proc: pid N crashed: data abort far=0x0 …`, record a `SIGSEGV` status for
//! the parent and keep running (the UART shell takes over when PID 1 is the
//! faulting process).
//!
//! Built like `proc-fork.rs`:
//! `rustc --target aarch64-unknown-linux-musl -O -C panic=abort \
//!        -C strip=symbols -C linker=aarch64-linux-gnu-gcc`.

use std::io::{self, Write};

fn main() {
    println!("PROC-FAULT: about to dereference NULL");
    let _ = io::stdout().flush();
    // SAFETY: deliberately invalid: the kernel must catch the data abort.
    unsafe {
        let pointer = 0 as *const u64;
        core::ptr::read_volatile(pointer);
    }
    println!("PROC-FAULT: survived (BUG)");
}
