//! PL011-backed [`TextIo`] implementation for the kernel terminal session.
//!
//! Bytes are written directly to the UART (the terminal itself emits `\r\n`
//! line endings). Input is polled from the RX FIFO and translated into
//! [`Key`] events, including the common ANSI cursor escape sequences that the
//! line editor understands.
use rkos_terminal::io::{Key, TextIo};

use crate::drivers::uart::Uart;
use crate::timer;

/// Timeout for the continuation bytes of an escape sequence.
const ESC_TIMEOUT_MS: u64 = 30;

/// Terminal I/O backend that owns the PL011 UART.
pub struct KernelUartIo {
    uart: Uart,
}

impl KernelUartIo {
    pub const fn new() -> Self {
        Self { uart: Uart::new() }
    }

    fn read_byte(&mut self) -> Option<u8> {
        // SAFETY: the kernel is the only user of the UART.
        unsafe { self.uart.try_read() }
    }

    /// Poll for a byte until `timeout_ms` elapsed (busy-wait).
    fn read_byte_timeout(&mut self, timeout_ms: u64) -> Option<u8> {
        if timer::freq_hz() == 0 {
            // No counter: bounded polling instead of an endless spin.
            for _ in 0..10_000 {
                if let Some(byte) = self.read_byte() {
                    return Some(byte);
                }
                core::hint::spin_loop();
            }
            return None;
        }
        let deadline = timer::now_ms().saturating_add(timeout_ms);
        loop {
            if let Some(byte) = self.read_byte() {
                return Some(byte);
            }
            if timer::now_ms() >= deadline {
                return None;
            }
            core::hint::spin_loop();
        }
    }

    /// Parse an escape sequence after a lone ESC was received.
    fn read_escape(&mut self) -> Key {
        let Some(prefix) = self.read_byte_timeout(ESC_TIMEOUT_MS) else {
            return Key::Escape;
        };
        match prefix {
            // CSI: ESC [ ...
            b'[' => {
                let Some(code) = self.read_byte_timeout(ESC_TIMEOUT_MS) else {
                    return Key::Escape;
                };
                match code {
                    b'A' => Key::Up,
                    b'B' => Key::Down,
                    b'C' => Key::Right,
                    b'D' => Key::Left,
                    b'H' => Key::Home,
                    b'F' => Key::End,
                    b'1' | b'7' => {
                        // ESC [ 1 ~ (Home), ESC [ 7 ~ (Home)
                        if self.read_byte_timeout(ESC_TIMEOUT_MS) == Some(b'~') {
                            Key::Home
                        } else {
                            Key::Unknown
                        }
                    }
                    b'4' | b'8' => {
                        // ESC [ 4 ~ (End), ESC [ 8 ~ (End)
                        if self.read_byte_timeout(ESC_TIMEOUT_MS) == Some(b'~') {
                            Key::End
                        } else {
                            Key::Unknown
                        }
                    }
                    b'3' => {
                        // ESC [ 3 ~ (Delete)
                        if self.read_byte_timeout(ESC_TIMEOUT_MS) == Some(b'~') {
                            Key::Delete
                        } else {
                            Key::Unknown
                        }
                    }
                    _ => Key::Unknown,
                }
            }
            // SS3: ESC O ...
            b'O' => match self.read_byte_timeout(ESC_TIMEOUT_MS) {
                Some(b'A') => Key::Up,
                Some(b'B') => Key::Down,
                Some(b'C') => Key::Right,
                Some(b'D') => Key::Left,
                Some(b'H') => Key::Home,
                Some(b'F') => Key::End,
                _ => Key::Unknown,
            },
            _ => Key::Escape,
        }
    }
}

impl Default for KernelUartIo {
    fn default() -> Self {
        Self::new()
    }
}

impl TextIo for KernelUartIo {
    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.uart.putc(byte);
        }
    }

    fn poll_key(&mut self) -> Option<Key> {
        // Waiting for input is the shell's idle loop; keep the watchdog fed.
        crate::watchdog::heartbeat();
        let byte = self.read_byte()?;
        Some(match byte {
            b'\r' | b'\n' => Key::Enter,
            0x7f | 0x08 => Key::Backspace,
            b'\t' => Key::Tab,
            0x03 => Key::Interrupt,
            0x04 => Key::CtrlD,
            0x0c => Key::CtrlL,
            0x1b => self.read_escape(),
            0x20..=0x7e => Key::Char(byte as char),
            _ => Key::Unknown,
        })
    }

    fn uptime_ms(&self) -> u64 {
        timer::now_ms()
    }
}
