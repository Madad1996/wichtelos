//! Direct PL011 UART logging for the boot handover.
//!
//! The firmware console (UEFI Simple Text Output) is mirrored to the serial
//! port, but some firmware builds (notably macOS/HVF with a file-backed serial
//! device) drop characters while the console is being torn down. During
//! handover we therefore write straight to the QEMU `virt` PL011 at
//! `0x0900_0000`, polling the TX-FIFO-full bit. These writes work while boot
//! services are active and also after `ExitBootServices`.
//!
//! Each line is tagged `[boot] bootloader:` so simple `grep -E "bootloader|boot"`
//! filters on the host still show the complete handover trace.

const UART0: usize = 0x0900_0000;
const UART_DR: usize = 0x00;
const UART_FR: usize = 0x18;
const FR_TXFF: u32 = 1 << 5;

fn putc(byte: u8) {
    // SAFETY: QEMU `virt` maps the PL011 at this fixed physical address. The
    // UART is already initialized by the firmware (115200 8N1); we only wait
    // for TX-FIFO space and write the data register.
    unsafe {
        while core::ptr::read_volatile((UART0 + UART_FR) as *const u32) & FR_TXFF != 0 {
            core::hint::spin_loop();
        }
        core::ptr::write_volatile((UART0 + UART_DR) as *mut u32, byte as u32);
    }
}

/// Write raw bytes to the PL011 (no allocation, no formatting).
pub fn write(bytes: &[u8]) {
    for &byte in bytes {
        putc(byte);
    }
}

/// Write a formatted line (`\r\n` terminated) to the PL011.
pub fn line(args: core::fmt::Arguments<'_>) {
    struct Writer;
    impl core::fmt::Write for Writer {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            write(s.as_bytes());
            Ok(())
        }
    }
    use core::fmt::Write as _;
    let _ = Writer.write_fmt(args);
    write(b"\r\n");
}

/// Boot handover trace line. All lines are visible to a `grep bootloader`.
macro_rules! boot {
    ($($arg:tt)*) => {
        $crate::bootlog::line(format_args!($($arg)*))
    };
}
pub(crate) use boot;
