//! `de.elf` - the rkos desktop as a userland process (STRUCTURE.md phase C).
//!
//! The binary is deliberately thin: it builds the OS resources and runs
//! [`DeProcess::run`]. Everything visible lives in `rkos-de`.
#![no_std]
#![no_main]

extern crate alloc;

mod heap;
mod socket;
mod sys;

use rkos_de_bin::process::DeProcess;

/// ELF entry point (see `de.ld`): the loader starts with an EL0 stack.
#[no_mangle]
pub extern "C" fn _start() -> ! {
    rkos_log::install(sys::log_writer);
    match sys::SysIo::open() {
        Ok((io, settings)) => {
            let mut process = DeProcess::new(io, settings);
            let code = process.run();
            sys::exit(code)
        }
        Err(error) => {
            rkos_log::logln!("de: {error}");
            sys::exit(1)
        }
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    match info.location() {
        Some(location) => {
            rkos_log::logln!(
                "error de panic at {}:{} {}",
                location.file(),
                location.line(),
                info.message()
            );
            sys::panic_screen(location.file(), location.line());
        }
        None => rkos_log::logln!("error de panic {}", info.message()),
    }
    sys::halt()
}
