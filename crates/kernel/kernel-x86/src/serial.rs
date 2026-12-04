//! COM1 serial output (16550-compatible UART at I/O port 0x3F8).
//!
//! This is the kernel's only trustworthy output channel on real hardware:
//! after `ExitBootServices` there is no firmware console and the GOP
//! framebuffer may be the only other device we know. QEMU captures this via
//! `-serial file:...`.

use core::arch::asm;
use core::fmt::{self, Write};

/// COM1 base I/O port.
pub const COM1: u16 = 0x3F8;

#[inline]
unsafe fn outb(port: u16, value: u8) {
    // SAFETY: caller guarantees the port is valid for this access.
    unsafe {
        asm!("out dx, al", in("dx") port, in("al") value, options(nomem, nostack, preserves_flags));
    }
}

#[inline]
unsafe fn inb(port: u16) -> u8 {
    let value: u8;
    // SAFETY: caller guarantees the port is valid for this access.
    unsafe {
        asm!("in al, dx", in("dx") port, out("al") value, options(nomem, nostack, preserves_flags));
    }
    value
}

/// Program COM1 for 115200 baud, 8N1, FIFO enabled, interrupts off.
pub fn init() {
    // SAFETY: fixed legacy COM1 port range; no other owner exists after
    // ExitBootServices (the loader used the same UART only for logging).
    unsafe {
        outb(COM1 + 1, 0x00); // IER: no interrupts
        outb(COM1 + 3, 0x80); // LCR: DLAB on
        outb(COM1 + 0, 0x01); // DLL: divisor 1 = 115200
        outb(COM1 + 1, 0x00); // DLM
        outb(COM1 + 3, 0x03); // LCR: 8 bits, no parity, one stop
        outb(COM1 + 2, 0xC7); // FIFO: enable + clear, 14-byte threshold
        outb(COM1 + 4, 0x0B); // MCR: DTR + RTS + OUT2
    }
}

fn transmit_ready() -> bool {
    // SAFETY: COM1 is programmed above.
    unsafe { inb(COM1 + 5) & 0x20 != 0 }
}

fn write_byte(byte: u8) {
    // The transmitter is normally empty; bound the wait so a missing UART
    // cannot hang the boot.
    let mut spins = 0u32;
    while !transmit_ready() {
        spins += 1;
        if spins > 100_000 {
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

/// Print one `format_args!` value on COM1 (newlines become CRLF).
pub fn _print(args: fmt::Arguments<'_>) {
    // Stateless writer: the UART port is the only state, so a local value is
    // enough and no mutable static (or lock) is needed.
    let mut serial = Serial;
    let _ = serial.write_fmt(args);
}

/// Print a line on COM1.
#[macro_export]
macro_rules! kprintln {
    () => {
        $crate::serial::_print(format_args!("\n"))
    };
    ($($arg:tt)*) => {
        $crate::serial::_print(format_args!("{}\n", format_args!($($arg)*)))
    };
}
