//! Raw COM1 serial output for the loader.
//!
//! Using port I/O directly (instead of the UEFI serial protocol) means the
//! same code keeps working across `ExitBootServices` and matches the kernel's
//! log format on `-serial file:...` in QEMU.

use core::arch::asm;
use core::fmt::{self, Write};

/// COM1 base I/O port.
pub const COM1: u16 = 0x3F8;

#[inline]
unsafe fn outb(port: u16, value: u8) {
    // SAFETY: caller guarantees a valid port.
    unsafe {
        asm!("out dx, al", in("dx") port, in("al") value, options(nomem, nostack, preserves_flags));
    }
}

#[inline]
unsafe fn inb(port: u16) -> u8 {
    let value: u8;
    // SAFETY: caller guarantees a valid port.
    unsafe {
        asm!("in al, dx", in("dx") port, out("al") value, options(nomem, nostack, preserves_flags));
    }
    value
}

/// Program COM1 for 115200 8N1.
pub fn init() {
    // SAFETY: fixed legacy COM1 port range.
    unsafe {
        outb(COM1 + 1, 0x00);
        outb(COM1 + 3, 0x80);
        outb(COM1 + 0, 0x01);
        outb(COM1 + 1, 0x00);
        outb(COM1 + 3, 0x03);
        outb(COM1 + 2, 0xC7);
        outb(COM1 + 4, 0x0B);
    }
}

fn write_byte(byte: u8) {
    let mut spins = 0u32;
    // SAFETY: COM1 is programmed above.
    while unsafe { inb(COM1 + 5) } & 0x20 == 0 {
        spins += 1;
        if spins > 200_000 {
            return;
        }
        core::hint::spin_loop();
    }
    // SAFETY: COM1 is programmed above.
    unsafe { outb(COM1, byte) };
}

struct Serial;

impl fmt::Write for Serial {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for byte in s.bytes() {
            if byte == b'\n' {
                write_byte(b'\r');
            }
            write_byte(byte);
        }
        Ok(())
    }
}

/// Print one `format_args!` value on COM1.
pub fn _print(args: fmt::Arguments<'_>) {
    let mut serial = Serial;
    let _ = serial.write_fmt(args);
}

/// Log one loader line on COM1.
///
/// Deliberately **serial-only**: after `GetMemoryMap`, any UEFI console output
/// could allocate or change the memory map and invalidate the map key that
/// `ExitBootServices` needs. Port I/O never touches boot services, so this
/// macro is safe across that window.
#[macro_export]
macro_rules! bootlog {
    ($($arg:tt)*) => {{
        $crate::serial::_print(format_args!("[boot] {}\n", format_args!($($arg)*)));
    }};
}
