//! `std-hello` — the first non-trivial Rust `std` program on rkos.
//!
//! Built with `--features std` against the PAL in `std-port/` (`aarch64-rkos`
//! target, `-Z build-std`). It deliberately uses the parts of `std` the port
//! owns end-to-end:
//!
//! * `println!` → fd 1 → `write` syscall (`pal::rkos::stdio`),
//! * `Vec`/`String`/`format!` → the `mmap`-backed `System` allocator,
//! * `std::env::args` → the initial EL0 stack (`pal::rkos::args`),
//! * `std::process::exit` → the rkos `exit` syscall (`sys/exit` + `pal::rkos::os`).
//!
//! The binary is a normal `fn main()` program: `_start` reads `argc`/`argv`
//! from the Linux-style initial stack and calls `std::rt::lang_start`.

#![feature(restricted_std, rt)]

use core::arch::asm;

fn main() {
    println!("std-hello: hello from std");

    // Heap: Vec growth goes through mmap/munmap.
    let mut values: Vec<u32> = Vec::new();
    for n in 1..=5 {
        values.push(n * n);
    }
    println!("std-hello: Vec len = {}", values.len());

    // String + format! (allocating).
    let name = String::from("rkos");
    let message = format!("{name} std port M1");
    println!("std-hello: String = {message}");

    // Arguments from the initial stack (empty until the launcher forwards them).
    let args: Vec<String> = std::env::args().collect();
    println!("std-hello: args = {} {:?}", args.len(), args);

    // A tiny self-check so a broken allocator cannot pass silently.
    assert_eq!(values, [1, 4, 9, 16, 25]);
    println!("std-hello: allocator ok");
}

/// EL0 entry point: `SP -> argc`, then `argv[]`, then `envp[]`.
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
