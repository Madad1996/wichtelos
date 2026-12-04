//! rkos x86_64 UEFI loader -- milestone M1.
//!
//! Firmware entry point (`\EFI\BOOT\BOOTX64.EFI`). It loads the x86_64 kernel
//! ELF, collects GOP + memory map + RSDP, exits boot services and jumps into
//! the kernel with `RDI = &X86BootInfo`. See `kernel.rs` for the sequence.

#![no_std]
#![no_main]

extern crate alloc;

mod kernel;
mod serial;

use core::time::Duration;

use uefi::prelude::*;

/// Last-resort panic handler: raw COM1 output, then halt.
#[panic_handler]
fn panic(info: &core::panic::PanicInfo<'_>) -> ! {
    serial::_print(format_args!("\n[PANIC] {}\n", info));
    halt()
}

fn halt() -> ! {
    loop {
        // SAFETY: halting with interrupts masked is always safe.
        unsafe {
            core::arch::asm!("cli", "hlt", options(nomem, nostack, preserves_flags));
        }
    }
}

#[entry]
fn main() -> Status {
    // Serial first: it is the only output channel that survives a panic in the
    // UEFI helper initialisation and later `ExitBootServices`.
    serial::init();
    uefi::helpers::init().unwrap();

    bootlog!("rkos x86_64 UEFI loader (M1)");
    uefi::system::with_stdout(|out| {
        let _ = out.clear();
    });

    match kernel::boot_kernel() {
        Ok(()) => unreachable!("kernel handoff must not return"),
        Err(err) => {
            bootlog!("BOOT FAILED: {}", err.reason);
            bootlog!("system halted; press reset or power off");
            // Boot services are still active on this path: keep the machine
            // alive so the error remains readable on the serial console.
            loop {
                uefi::boot::stall(Duration::from_secs(1));
            }
        }
    }
}
