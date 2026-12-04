//! Minimal `std` probe for `aarch64-rkos`.
//!
//! It exercises the linker, the PAL init path (`argc`/`argv` capture), the
//! global allocator and `println!`, then exits through the rkos `exit`
//! syscall. A successful link and run of this binary is the gate for
//! "std builds and runs on rkos".
#![feature(restricted_std, rt)]

use core::arch::asm;

fn main() {
    let mut values: Vec<u32> = Vec::new();
    values.push(1);
    values.push(2);
    let text = format!("std-probe: {} values, args={}", values.len(), std::env::args().count());
    println!("{text}");
}

/// EL0 entry point. Reads the Linux-style initial stack (`SP -> argc`, then
/// `argv[]`) and hands it to std's runtime, which calls the PAL `init` hook.
#[no_mangle]
pub unsafe extern "C" fn _start() -> ! {
    let sp: usize;
    unsafe {
        asm!("mov {}, sp", out(reg) sp, options(nomem, nostack));
    }
    let argc = unsafe { *(sp as *const isize) };
    let argv = (sp + core::mem::size_of::<usize>()) as *const *const u8;
    let code = std::rt::lang_start::<()>(main, argc, argv, 0);
    std::process::exit(code as i32)
}
