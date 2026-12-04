//! UEFI text console backend for the rkos terminal.
//!
//! The UEFI Simple Text Output protocol is line oriented: it understands
//! CR, LF, BS and a few control characters, but no ANSI escape sequences. The
//! terminal crate however emits a handful of ANSI sequences (clear screen,
//! cursor movement, ...). This module translates them into the equivalent
//! UEFI primitives and filters everything else, so the console never shows
//! raw escape bytes.
//!
//! Everything is ASCII on this platform, but the writer is UTF-8 tolerant:
//! valid UTF-8 is decoded and emitted as UTF-16 (UCS-2); invalid bytes are
//! replaced with `?`, and never panic.

use core::cell::Cell;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;

use rkos_terminal::io::{Key, TextIo};
use uefi::boot::{self, OpenProtocolAttributes, OpenProtocolParams, ScopedProtocol, SearchType};
use uefi::proto::console::serial::Serial;
use uefi::proto::console::text::{Key as UefiKey, Output, ScanCode};
use uefi::{runtime, CStr16, Status};

/// Number of UTF-16 code units buffered before one `output_string` call.
const OUT_CAP: usize = 512;

/// Longest CSI parameter string we keep (enough for anything we use).
const CSI_CAP: usize = 24;

/// Milliseconds per day, for wrapping the wall-clock based uptime.
const DAY_MS: u64 = 24 * 60 * 60 * 1000;

/// Set right before `ExitBootServices`: the UEFI console is dead afterwards.
static BOOT_SERVICES_EXITED: AtomicBool = AtomicBool::new(false);

/// Mark the UEFI boot services as exited (called by the kernel handover).
pub fn mark_boot_services_exited() {
    BOOT_SERVICES_EXITED.store(true, Ordering::SeqCst);
}

/// Whether `ExitBootServices` has already been called.
pub fn boot_services_exited() -> bool {
    BOOT_SERVICES_EXITED.load(Ordering::SeqCst)
}

/// Minimal raw PL011 writer for last-resort messages after boot services.
fn pl011_write(msg: &[u8]) {
    const UART0: usize = 0x0900_0000;
    const DR: usize = 0x00;
    const FR: usize = 0x18;
    const TXFF: u32 = 1 << 5;
    // SAFETY: QEMU virt maps the PL011 at this address; only used for panics.
    unsafe {
        for &byte in msg {
            while core::ptr::read_volatile((UART0 + FR) as *const u32) & TXFF != 0 {
                core::hint::spin_loop();
            }
            core::ptr::write_volatile((UART0 + DR) as *mut u32, byte as u32);
        }
    }
}

/// State of the ANSI escape sequence parser (persists across `write` calls).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Escape {
    None,
    /// Saw ESC, waiting for the sequence kind.
    Esc,
    /// Inside `ESC [ ...`, collecting parameter/intermediate bytes.
    Csi,
    /// Inside an OSC/DCS/PM/APC string, waiting for BEL or ST.
    Osc,
    /// Saw ESC inside an OSC string; `\` would finish it.
    OscEsc,
}

/// Tolerant UTF-8 decoder (1-4 byte sequences).
#[derive(Default)]
struct Utf8 {
    cp: u32,
    need: u8,
    seen: u8,
}

impl Utf8 {
    fn reset(&mut self) {
        self.cp = 0;
        self.need = 0;
        self.seen = 0;
    }

    /// Feed one byte. Returns a char once a sequence is complete.
    fn push(&mut self, b: u8) -> Option<char> {
        if self.need == 0 {
            let (cp, need) = if b < 0x80 {
                return Some(b as char);
            } else if b & 0xE0 == 0xC0 {
                ((b & 0x1F) as u32, 1)
            } else if b & 0xF0 == 0xE0 {
                ((b & 0x0F) as u32, 2)
            } else if b & 0xF8 == 0xF0 {
                ((b & 0x07) as u32, 3)
            } else {
                return Some('?');
            };
            self.cp = cp;
            self.need = need;
            self.seen = 0;
            None
        } else {
            if b & 0xC0 != 0x80 {
                // Truncated/invalid sequence: drop it, keep the new byte for
                // the caller by reporting a replacement char. The caller
                // re-feeds ASCII bytes after `need` is reset.
                self.reset();
                return Some('?');
            }
            self.cp = (self.cp << 6) | (b & 0x3F) as u32;
            self.seen += 1;
            if self.seen == self.need {
                let c = char::from_u32(self.cp).unwrap_or('?');
                self.reset();
                Some(c)
            } else {
                None
            }
        }
    }
}

/// `TextIo` implementation backed by the UEFI console.
pub struct UefiTextIo {
    /// UTF-16 output buffer (NUL terminated before flushing).
    buf: [u16; OUT_CAP],
    len: usize,
    /// ANSI parser state.
    escape: Escape,
    csi: [u8; CSI_CAP],
    csi_len: usize,
    /// A CR was seen and we do not know yet whether it is part of CRLF.
    pending_cr: bool,
    /// UTF-8 decoder state.
    utf8: Utf8,
    /// Saved cursor position (ANSI `ESC s` / `ESC u`).
    saved_cursor: Option<(usize, usize)>,
    /// Wall-clock time at construction (ms since midnight), if the RTC works.
    boot_wall_ms: Cell<Option<u64>>,
    /// Last reported uptime, keeps the value monotonic.
    last_uptime_ms: Cell<u64>,
    /// Time spent polling with `stall`, used when the RTC is unusable.
    idle_ms: u64,
    /// Serial I/O protocol, when firmware exposes one. In QEMU with
    /// `-serial stdio` keyboard input arrives here, not via Simple Text Input.
    serial: Option<ScopedProtocol<Serial>>,
}

impl UefiTextIo {
    pub fn new() -> Self {
        Self {
            buf: [0; OUT_CAP],
            len: 0,
            escape: Escape::None,
            csi: [0; CSI_CAP],
            csi_len: 0,
            pending_cr: false,
            utf8: Utf8::default(),
            saved_cursor: None,
            boot_wall_ms: Cell::new(wall_clock_ms()),
            last_uptime_ms: Cell::new(0),
            idle_ms: 0,
            serial: open_serial(),
        }
    }

    /// Read one byte from the serial port, if any is available.
    ///
    /// The UEFI serial protocol blocks for one character timeout when the RX
    /// FIFO is empty, but returns as soon as a byte arrives. Using a one-byte
    /// buffer keeps the latency at exactly one character.
    fn serial_byte(&mut self) -> Option<u8> {
        let mut byte = [0u8; 1];
        let result = {
            let serial = self.serial.as_mut()?;
            match serial.read(&mut byte) {
                Ok(()) => Ok(byte[0]),
                Err(err) => {
                    let status = err.status();
                    if *err.data() > 0 {
                        Ok(byte[0])
                    } else {
                        Err(status)
                    }
                }
            }
        };
        match result {
            Ok(b) => Some(b),
            Err(Status::TIMEOUT) => None,
            // Device error: stop polling the serial port instead of spinning.
            Err(_) => {
                self.serial = None;
                None
            }
        }
    }

    /// Whether a serial port is polled for input.
    pub fn has_serial(&self) -> bool {
        self.serial.is_some()
    }

    /// Flush buffered output through the UEFI stdout protocol.
    ///
    /// Must not be called from inside a `with_stdout` closure.
    fn flush(&mut self) {
        if self.len == 0 {
            return;
        }
        self.buf[self.len] = 0;
        let string = match CStr16::from_u16_with_nul(&self.buf[..=self.len]) {
            Ok(s) => s,
            Err(_) => {
                // Cannot happen: we always NUL-terminate and never push NUL.
                self.len = 0;
                return;
            }
        };
        uefi::system::with_stdout(|out| {
            // Unknown glyphs are a warning, not an error on real consoles.
            let _ = out.output_string_lossy(string);
        });
        self.len = 0;
    }

    fn push(&mut self, unit: u16) {
        // Keep one slot for the terminating NUL.
        if self.len >= OUT_CAP - 1 {
            self.flush();
        }
        self.buf[self.len] = unit;
        self.len += 1;
    }

    fn push_ascii(&mut self, b: u8) {
        self.push(b as u16);
    }

    fn push_crlf(&mut self) {
        self.push(b'\r' as u16);
        self.push(b'\n' as u16);
    }

    fn push_char(&mut self, c: char) {
        if c == '\n' {
            self.push_crlf();
        } else if c == '\r' {
            // A decoded multi-byte CR cannot occur; treat it as line end.
            self.push_crlf();
        } else if (c as u32) <= 0xFFFF {
            self.push(c as u32 as u16);
        } else {
            // UEFI is UCS-2, not UTF-16: replacement for astral chars.
            self.push(b'?' as u16);
        }
    }

    /// Main byte sink, including the ANSI parser.
    fn write_byte(&mut self, b: u8) {
        match self.escape {
            Escape::None => self.write_plain(b),
            Escape::Esc => self.write_escape(b),
            Escape::Csi => self.write_csi(b),
            Escape::Osc => {
                if b == 0x07 {
                    self.escape = Escape::None;
                } else if b == 0x1B {
                    self.escape = Escape::OscEsc;
                }
            }
            Escape::OscEsc => {
                if b == b'\\' {
                    self.escape = Escape::None;
                } else if b != 0x1B {
                    self.escape = Escape::Osc;
                }
            }
        }
    }

    fn write_plain(&mut self, b: u8) {
        // A CR may be part of CRLF (line end) or, when followed by an escape
        // sequence, a bare carriage return used for in-place redraw. We keep
        // it pending until the next byte arrives.
        if self.pending_cr {
            if b == b'\n' {
                self.pending_cr = false;
                self.push_crlf();
                return;
            }
            self.pending_cr = false;
            if b == 0x1B {
                // Redraw idiom "\r\x1b[K": bare CR, no line break.
                self.push_ascii(b'\r');
                self.escape = Escape::Esc;
                return;
            }
            self.push_crlf();
        }

        match b {
            b'\r' => self.pending_cr = true,
            b'\n' => self.push_crlf(),
            0x1B => self.escape = Escape::Esc,
            // Backspace is handled natively by the UEFI console (cursor left);
            // the terminal uses "\x08 \x08" for erasing.
            0x08 => self.push_ascii(0x08),
            // Bell: no speaker on the UEFI console.
            0x07 => {}
            // Tab: pass through, firmware expands it.
            b'\t' => self.push_ascii(b'\t'),
            // Other C0 controls are meaningless to the text console.
            0x00..=0x1F => {}
            0x20..=0x7E => self.push_ascii(b),
            _ => {
                if self.utf8.need > 0 && b < 0x80 {
                    // Invalid continuation; drop pending bytes, handle b anew.
                    self.utf8.reset();
                    self.write_plain(b);
                    return;
                }
                if let Some(c) = self.utf8.push(b) {
                    self.push_char(c);
                }
            }
        }
    }

    fn write_escape(&mut self, b: u8) {
        match b {
            b'[' => {
                self.escape = Escape::Csi;
                self.csi_len = 0;
            }
            // OSC, DCS, PM, APC: consume until terminator, do not print.
            b']' | b'P' | b'^' | b'_' => self.escape = Escape::Osc,
            // Any other final byte: a two-character escape, ignore.
            _ => self.escape = Escape::None,
        }
    }

    fn write_csi(&mut self, b: u8) {
        // A control character aborts the sequence; never swallow a newline.
        if b < 0x20 || b == 0x7F {
            self.escape = Escape::None;
            self.write_plain(b);
            return;
        }
        if b == 0x1B {
            self.escape = Escape::Esc;
            return;
        }
        if self.csi_len < CSI_CAP {
            self.csi[self.csi_len] = b;
            self.csi_len += 1;
        } else {
            // Overlong sequence: drop it.
            self.escape = Escape::None;
            self.csi_len = 0;
            return;
        }
        // Final byte of a CSI sequence.
        if (0x40..=0x7E).contains(&b) {
            self.escape = Escape::None;
            self.dispatch_csi();
        }
    }

    /// Parse up to four numeric parameters of the current CSI sequence.
    fn csi_params(&self) -> ([u32; 4], bool) {
        let mut values = [0u32; 4];
        let mut idx = 0usize;
        let mut current = 0u32;
        let mut private = false;
        // Last byte is the final byte; skip it.
        for &b in &self.csi[..self.csi_len.saturating_sub(1)] {
            match b {
                b'?' | b'>' | b'<' | b'=' => private = true,
                b';' => {
                    values[idx] = current;
                    if idx + 1 < values.len() {
                        idx += 1;
                    }
                    current = 0;
                }
                b'0'..=b'9' => {
                    current = current.saturating_mul(10).saturating_add((b - b'0') as u32);
                }
                _ => {}
            }
        }
        values[idx] = current;
        (values, private)
    }

    fn dispatch_csi(&mut self) {
        let Some(&final_byte) = self.csi[..self.csi_len].last() else {
            return;
        };
        let (p, _private) = self.csi_params();
        match final_byte {
            // SGR (colors etc.): ignore.
            b'm' => {}
            // Clear screen.
            b'J' => match p[0] {
                2 | 3 => {
                    self.flush();
                    uefi::system::with_stdout(|out| {
                        let _ = out.clear();
                    });
                }
                _ => {}
            },
            // Erase in line: 0 = to end, 1 = to start, 2 = whole line.
            b'K' => self.erase_line(p[0]),
            // Cursor positioning (1-based row;column).
            b'H' | b'f' => {
                let row = p[0].max(1) as usize - 1;
                let col = p[1].max(1) as usize - 1;
                self.set_cursor(col, row);
            }
            // Cursor relative moves.
            b'A' => self.cursor_by(0, -(p[0].max(1) as i32)),
            b'B' => self.cursor_by(0, p[0].max(1) as i32),
            b'C' => self.cursor_by(p[0].max(1) as i32, 0),
            b'D' => self.cursor_by(-(p[0].max(1) as i32), 0),
            // Absolute column / row (1-based).
            b'G' => {
                let (_, row) = self.cursor();
                self.set_cursor(p[0].max(1) as usize - 1, row);
            }
            b'd' => {
                let (col, _) = self.cursor();
                self.set_cursor(col, p[0].max(1) as usize - 1);
            }
            // Save / restore cursor.
            b's' => self.saved_cursor = Some(self.cursor()),
            b'u' => {
                if let Some((col, row)) = self.saved_cursor {
                    self.set_cursor(col, row);
                }
            }
            // Device status report etc.: nothing useful to answer.
            _ => {}
        }
    }

    fn cursor(&mut self) -> (usize, usize) {
        // Flush first so the firmware cursor matches our logical position.
        self.flush();
        uefi::system::with_stdout(|out| out.cursor_position())
    }

    fn set_cursor(&mut self, col: usize, row: usize) {
        self.flush();
        uefi::system::with_stdout(|out| {
            let (max_col, max_row) = dimensions(out);
            let c = col.min(max_col.saturating_sub(1));
            let r = row.min(max_row.saturating_sub(1));
            let _ = out.set_cursor_position(c, r);
        });
    }

    fn cursor_by(&mut self, dx: i32, dy: i32) {
        self.flush();
        uefi::system::with_stdout(|out| {
            let (col, row) = out.cursor_position();
            let (max_col, max_row) = dimensions(out);
            let c = (col as i32 + dx).clamp(0, max_col.saturating_sub(1) as i32) as usize;
            let r = (row as i32 + dy).clamp(0, max_row.saturating_sub(1) as i32) as usize;
            let _ = out.set_cursor_position(c, r);
        });
    }

    fn erase_line(&mut self, mode: u32) {
        self.flush();
        uefi::system::with_stdout(|out| {
            let (col, row) = out.cursor_position();
            let (width, _) = dimensions(out);
            let (start, end) = match mode {
                0 => (col, width),
                1 => (0, (col + 1).min(width)),
                2 => (0, width),
                _ => return,
            };
            if end <= start {
                return;
            }
            let mut spaces = [b' ' as u16; 128];
            let n = (end - start).min(spaces.len() - 1);
            spaces[n] = 0;
            let _ = out.set_cursor_position(start, row);
            // SAFETY: the slice is NUL terminated at `n`.
            let s = unsafe { CStr16::from_u16_with_nul_unchecked(&spaces[..=n]) };
            let _ = out.output_string_lossy(s);
            let _ = out.set_cursor_position(col, row);
        });
    }
}

impl Default for UefiTextIo {
    fn default() -> Self {
        Self::new()
    }
}

/// Open the first available UEFI serial port without disturbing the console.
///
/// `GetProtocol` is used instead of an exclusive open: opening the console's
/// SERIAL_IO protocol exclusively makes the firmware disconnect its own
/// terminal driver, which would break console output.
fn open_serial() -> Option<ScopedProtocol<Serial>> {
    let handles = boot::locate_handle_buffer(SearchType::from_proto::<Serial>()).ok()?;
    for &handle in handles.iter() {
        let params = OpenProtocolParams {
            handle,
            agent: boot::image_handle(),
            controller: None,
        };
        // SAFETY: the handle stays valid while boot services are active, and
        // SERIAL_IO only exposes an immutable function table.
        if let Ok(serial) =
            unsafe { boot::open_protocol::<Serial>(params, OpenProtocolAttributes::GetProtocol) }
        {
            return Some(serial);
        }
    }
    None
}

/// Map a raw serial byte to a terminal key (ASCII only; UTF-8 input is rare
/// on the firmware console).
fn serial_key(b: u8) -> Key {
    match b {
        b'\r' | b'\n' => Key::Enter,
        0x08 | 0x7F => Key::Backspace,
        b'\t' => Key::Tab,
        0x03 => Key::Interrupt,
        0x0C => Key::CtrlL,
        0x04 => Key::CtrlD,
        0x1B => Key::Escape,
        0x20..=0x7E => Key::Char(b as char),
        _ => Key::Unknown,
    }
}

/// Write an emergency message (used by the panic handler) without allocating.
///
/// While boot services are active the message goes through the UEFI stdout
/// protocol, which the firmware mirrors to the serial console. If boot
/// services are gone (not the case for this application), fall back to the
/// raw SERIAL_IO protocol.
pub fn emergency_print(msg: &[u8]) {
    let mut buf = [0u16; 512];
    let n = msg.len().min(buf.len() - 1);
    for (unit, &byte) in buf.iter_mut().zip(msg.iter()).take(n) {
        // ASCII only; never emit a NUL from the message.
        *unit = if (0x20..=0x7E).contains(&byte) || byte == b'\r' || byte == b'\n' {
            byte as u16
        } else {
            b'?' as u16
        };
    }
    buf[n] = 0;

    if !boot_services_exited() && boot_services_active() {
        if let Ok(string) = CStr16::from_u16_with_nul(&buf[..=n]) {
            uefi::system::with_stdout(|out| {
                let _ = out.output_string_lossy(string);
            });
        }
    } else {
        // Boot services are gone: talk to the PL011 directly.
        pl011_write(msg);
    }
}

/// Whether UEFI boot services are still available.
fn boot_services_active() -> bool {
    match uefi::table::system_table_raw() {
        // SAFETY: the system table pointer is live while the application runs.
        Some(table) => unsafe { !table.as_ref().boot_services.is_null() },
        None => false,
    }
}

/// Current text mode dimensions, with an 80x25 fallback.
fn dimensions(out: &Output) -> (usize, usize) {
    match out.current_mode() {
        Ok(Some(mode)) => (mode.columns(), mode.rows()),
        _ => (80, 25),
    }
}

/// Milliseconds since midnight from the UEFI RTC, if it looks valid.
pub(crate) fn wall_clock_ms() -> Option<u64> {
    let t = runtime::get_time().ok()?;
    if t.year() < 1900 || t.month() == 0 || t.day() == 0 {
        return None;
    }
    let ms = (t.hour() as u64) * 3_600_000
        + (t.minute() as u64) * 60_000
        + (t.second() as u64) * 1_000
        + (t.nanosecond() as u64) / 1_000_000;
    Some(ms)
}

impl TextIo for UefiTextIo {
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_byte(b);
        }
        // Flush after every call: the terminal writes prompts without a
        // trailing newline and then blocks for input, so buffering across
        // calls would hide the prompt.
        self.flush();
    }

    fn poll_key(&mut self) -> Option<Key> {
        // QEMU `-serial stdio` delivers keystrokes on the serial port, not on
        // the UEFI Simple Text Input protocol. Poll both sources.
        let serial_present = self.serial.is_some();
        if let Some(byte) = self.serial_byte() {
            return Some(serial_key(byte));
        }

        let key = uefi::system::with_stdin(|input| input.read_key());
        match key {
            Ok(Some(UefiKey::Printable(c))) => {
                let ch = char::from(c);
                Some(match ch {
                    '\r' | '\n' => Key::Enter,
                    '\u{8}' | '\u{7f}' => Key::Backspace,
                    '\t' => Key::Tab,
                    '\u{3}' => Key::Interrupt,
                    '\u{c}' => Key::CtrlL,
                    '\u{4}' => Key::CtrlD,
                    '\u{1b}' => Key::Escape,
                    other => Key::Char(other),
                })
            }
            Ok(Some(UefiKey::Special(scan))) => Some(match scan {
                ScanCode::UP => Key::Up,
                ScanCode::DOWN => Key::Down,
                ScanCode::LEFT => Key::Left,
                ScanCode::RIGHT => Key::Right,
                ScanCode::HOME => Key::Home,
                ScanCode::END => Key::End,
                ScanCode::DELETE => Key::Delete,
                ScanCode::PAGE_UP => Key::PageUp,
                ScanCode::PAGE_DOWN => Key::PageDown,
                ScanCode::FUNCTION_1 => Key::F(1),
                ScanCode::FUNCTION_2 => Key::F(2),
                ScanCode::FUNCTION_3 => Key::F(3),
                ScanCode::FUNCTION_4 => Key::F(4),
                ScanCode::FUNCTION_5 => Key::F(5),
                ScanCode::FUNCTION_6 => Key::F(6),
                ScanCode::FUNCTION_7 => Key::F(7),
                ScanCode::FUNCTION_8 => Key::F(8),
                ScanCode::FUNCTION_9 => Key::F(9),
                ScanCode::FUNCTION_10 => Key::F(10),
                ScanCode::FUNCTION_11 => Key::F(11),
                ScanCode::FUNCTION_12 => Key::F(12),
                _ => Key::Unknown,
            }),
            // No key available: yield the CPU instead of busy-spinning. The
            // `read_key` default implementation loops over `poll_key`. If the
            // serial read already waited for its timeout, skip the extra stall.
            Ok(None) | Err(_) => {
                if !serial_present {
                    boot::stall(Duration::from_millis(2));
                    self.idle_ms = self.idle_ms.saturating_add(2);
                }
                None
            }
        }
    }

    fn uptime_ms(&self) -> u64 {
        // Real time via the UEFI runtime service when the RTC advances;
        // otherwise fall back to the time we spent waiting for input.
        let mut best = self.idle_ms;
        if let Some(now) = wall_clock_ms() {
            let boot = match self.boot_wall_ms.get() {
                Some(boot) => boot,
                None => {
                    self.boot_wall_ms.set(Some(now));
                    now
                }
            };
            let elapsed = if now >= boot {
                now - boot
            } else {
                now + DAY_MS - boot
            };
            best = best.max(elapsed);
        }
        // Never report a value smaller than a previously reported one.
        let last = self.last_uptime_ms.get();
        if best < last {
            best = last;
        }
        self.last_uptime_ms.set(best);
        best
    }
}
