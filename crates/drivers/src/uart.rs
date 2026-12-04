//! PL011 UART driver (QEMU virt: base 0x0900_0000, 24 MHz reference clock).
use core::fmt;

pub const UART0: usize = 0x0900_0000;

const DR: usize = 0x00;
const FR: usize = 0x18;
const IBRD: usize = 0x24;
const FBRD: usize = 0x28;
const LCR_H: usize = 0x2c;
const CR: usize = 0x30;
const ICR: usize = 0x44;

const FR_TXFF: u32 = 1 << 5;
const FR_RXFE: u32 = 1 << 4;

#[inline]
unsafe fn read32(base: usize, off: usize) -> u32 {
    core::ptr::read_volatile((base + off) as *const u32)
}

#[inline]
unsafe fn write32(base: usize, off: usize, val: u32) {
    core::ptr::write_volatile((base + off) as *mut u32, val)
}

/// A PL011 UART instance.
pub struct Uart {
    base: usize,
}

impl Uart {
    pub const fn new() -> Self {
        Self { base: UART0 }
    }

    /// # Safety
    /// Only one instance may drive the UART.
    pub unsafe fn init(&mut self) {
        write32(self.base, CR, 0);
        // Drain all pending interrupts.
        write32(self.base, ICR, 0x7ff);
        // 115200 8N1: IBRD = 13, FBRD = 1 for a 24 MHz clock.
        write32(self.base, IBRD, 13);
        write32(self.base, FBRD, 1);
        // 8 bits, FIFOs enabled.
        write32(self.base, LCR_H, (3 << 5) | (1 << 4));
        // TX + RX + FIFO enable.
        write32(self.base, CR, (1 << 0) | (1 << 8) | (1 << 9));
    }

    /// # Safety
    /// Reads a byte if one is available.
    pub unsafe fn try_read(&mut self) -> Option<u8> {
        if read32(self.base, FR) & FR_RXFE != 0 {
            None
        } else {
            Some(read32(self.base, DR) as u8)
        }
    }

    pub fn putc(&mut self, c: u8) {
        unsafe { self.putc_raw(c) }
    }

    unsafe fn putc_raw(&mut self, c: u8) {
        while read32(self.base, FR) & FR_TXFF != 0 {
            core::hint::spin_loop();
        }
        write32(self.base, DR, c as u32);
    }

    pub fn puts(&mut self, s: &str) {
        for b in s.bytes() {
            unsafe { self.putc_raw(b) }
        }
    }
}

impl fmt::Write for Uart {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.puts(s);
        Ok(())
    }
}

impl Default for Uart {
    fn default() -> Self {
        Self::new()
    }
}

/// Writer usable from a panic handler (single instance, no locking).
pub struct PanicWriter;

impl PanicWriter {
    /// # Safety
    /// Must only be used for last-resort output.
    pub unsafe fn write_fmt(&self, args: core::fmt::Arguments) -> core::fmt::Result {
        use core::fmt::Write;
        let mut u = Uart::new();
        u.puts("[panic] ");
        u.write_fmt(args)?;
        Ok(())
    }
}

pub static PANIC: PanicWriter = PanicWriter;
