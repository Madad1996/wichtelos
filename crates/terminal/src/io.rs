//! Platform-independent I/O contract for the terminal.
//!
//! The bootloader provides a `TextIo` implementation backed by the UEFI console
//! (and later the kernel provides one backed by the PL011 UART). Everything in
//! this crate is written against this trait, so it can be built and unit-tested
//! on any host.

/// A single key event as delivered by a text terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    /// A printable character (already UTF-8 decoded by the backend).
    Char(char),
    Enter,
    Backspace,
    Tab,
    Escape,
    /// Cursor up / history older.
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    /// Page up (HID/ScanCode mapping).
    PageUp,
    /// Page down (HID/ScanCode mapping).
    PageDown,
    Delete,
    /// Ctrl+C.
    Interrupt,
    /// Ctrl+L (clear screen).
    CtrlL,
    /// Ctrl+D (end of input / logout).
    CtrlD,
    /// Ctrl+R (desktop: userland restart; terminal keeps it unbound).
    CtrlR,
    /// Function key F1..F12.
    F(u8),
    Unknown,
}

/// Backend contract for text output and key input.
pub trait TextIo {
    /// Write raw bytes. Must not fail in a way that matters to the caller.
    fn write(&mut self, bytes: &[u8]);

    /// Try to read one key without blocking.
    fn poll_key(&mut self) -> Option<Key>;

    /// Blocking key read; may return `None` if the backend gave up.
    fn read_key(&mut self) -> Option<Key> {
        loop {
            if let Some(k) = self.poll_key() {
                return Some(k);
            }
            core::hint::spin_loop();
        }
    }

    /// Monotonic uptime in milliseconds (best effort; 0 if unknown).
    fn uptime_ms(&self) -> u64 {
        0
    }
}

/// Convenience: write a string.
pub fn write_str(io: &mut dyn TextIo, s: &str) {
    io.write(s.as_bytes());
}

/// Convenience: write a `u64` in decimal.
pub fn write_u64(io: &mut dyn TextIo, mut n: u64) {
    let mut buf = [0u8; 20];
    let mut i = buf.len();
    if n == 0 {
        io.write(b"0");
        return;
    }
    while n > 0 {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
    }
    io.write(&buf[i..]);
}
