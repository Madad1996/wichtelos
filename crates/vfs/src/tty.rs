//! Console/TTY on top of a [`rkos_terminal::io::TextIo`] backend, with a
//! minimal canonical line discipline.
//!
//! The backend is the platform's text I/O (PL011 UART, UART + fbcon, or a
//! `MockIo` in tests). [`Tty`] implements [`Console`] and adds:
//!
//! * canonical input: bytes become readable only after Enter; the line is
//!   echoed as it is typed,
//! * cursor editing on the line: Left/Right/Home/End/Delete and Backspace at
//!   the cursor; PageUp/PageDown move the cursor by one screen page
//!   (`TIOCGWINSZ` cols x rows characters — the TTY itself has no scrollback),
//! * Enter (CR or LF) terminates the line with a single `\n`,
//! * Ctrl-C discards the current line, Ctrl-D on an empty line reports EOF,
//! * output translation: `\n` becomes CRLF (`ONLCR`),
//! * `ioctl(TCGETS)`/`ioctl(TCSETS)` over a stored [`Termios`] copy and
//!   `TIOCGWINSZ`/`TIOCSWINSZ` over a [`WinSize`].
//!
//! `Termios` flags are stored and returned verbatim, but they do not change
//! the line discipline: rkos always runs in canonical mode with echo. That is
//! enough for BusyBox `sh`, `ls`, `cat` and friends and keeps the kernel side
//! small.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::RefCell;

use rkos_linux_abi::abi::Errno;
use rkos_linux_abi::traits::Console;
use rkos_terminal::io::{Key, TextIo};

/// A console that can also answer terminal `ioctl`s.
///
/// The Linux ABI's [`Console`] trait only covers read/write. [`Tty`]
/// implements this extension so the file descriptor table can dispatch
/// `TCGETS`/`TCSETS`/`TIOCGWINSZ` without knowing the concrete type. The
/// default implementation answers `ENOTTY`, so a plain console is still
/// usable.
pub trait ConsoleDevice: Console {
    fn ioctl(&mut self, _request: u64, _arg: &mut [u8]) -> Result<(), Errno> {
        Err(Errno::NotTy)
    }

    fn is_tty(&self) -> bool {
        true
    }
}

/// Shared console handle: stdin/stdout/stderr, `/dev/console` and `/dev/tty`
/// all point at the same console. `Rc<RefCell<_>>` is fine because the kernel
/// is single-threaded.
pub type SharedConsole = Rc<RefCell<Box<dyn ConsoleDevice>>>;

/// Wrap an owned [`ConsoleDevice`] in a [`SharedConsole`].
pub fn shared_console<C: ConsoleDevice + 'static>(console: C) -> SharedConsole {
    Rc::new(RefCell::new(Box::new(console)))
}

// ---------------------------------------------------------------------------
// termios / winsize
// ---------------------------------------------------------------------------

/// `TCGETS` (Linux/arm64, asm-generic).
pub const TCGETS: u64 = 0x5401;
/// `TCSETS`.
pub const TCSETS: u64 = 0x5402;
/// `TCSETSW` (drain output first; treated like `TCSETS`).
pub const TCSETSW: u64 = 0x5403;
/// `TCSETSF` (flush input; treated like `TCSETS`).
pub const TCSETSF: u64 = 0x5404;
/// `TIOCGWINSZ`.
pub const TIOCGWINSZ: u64 = 0x5413;
/// `TIOCSWINSZ`.
pub const TIOCSWINSZ: u64 = 0x5414;

pub const ICRNL: u32 = 0o400;
pub const IXON: u32 = 0o2000;
pub const OPOST: u32 = 0o1;
pub const ONLCR: u32 = 0o4;
pub const ISIG: u32 = 0o1;
pub const ICANON: u32 = 0o2;
pub const ECHO: u32 = 0o10;
pub const ECHOE: u32 = 0o20;
pub const ECHOK: u32 = 0o40;
pub const IEXTEN: u32 = 0o100000;
pub const CS8: u32 = 0o60;
pub const CREAD: u32 = 0o200;
pub const B38400: u32 = 0o17;

/// Index of the interrupt character in [`Termios::c_cc`].
pub const VINTR: usize = 0;
pub const VQUIT: usize = 1;
pub const VERASE: usize = 2;
pub const VKILL: usize = 3;
pub const VEOF: usize = 4;
pub const VTIME: usize = 5;
pub const VMIN: usize = 6;

/// Linux `struct termios` for aarch64: four 32-bit flags, then `c_line` and
/// 19 control characters (36 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Termios {
    pub c_iflag: u32,
    pub c_oflag: u32,
    pub c_cflag: u32,
    pub c_lflag: u32,
    pub c_line: u8,
    pub c_cc: [u8; 19],
}

impl Termios {
    /// Size of the structure as passed to `ioctl(TCGETS/TCSETS)`.
    pub const SIZE: usize = 36;

    /// A sane default for an interactive console: canonical, echo, CR->NL on
    /// input, NL->CRNL on output, 38400 8N1.
    pub const fn default_tty() -> Self {
        let mut c_cc = [0u8; 19];
        c_cc[VINTR] = 3; // ^C
        c_cc[VQUIT] = 28; // ^\
        c_cc[VERASE] = 127; // DEL
        c_cc[VKILL] = 21; // ^U
        c_cc[VEOF] = 4; // ^D
        c_cc[VTIME] = 0;
        c_cc[VMIN] = 1;
        Self {
            c_iflag: ICRNL | IXON,
            c_oflag: OPOST | ONLCR,
            c_cflag: CREAD | CS8 | B38400,
            c_lflag: ISIG | ICANON | ECHO | ECHOE | ECHOK | IEXTEN,
            c_line: 0,
            c_cc,
        }
    }

    /// Serialise into the 36 bytes expected by `ioctl`.
    pub fn to_bytes(self) -> [u8; Self::SIZE] {
        let mut out = [0u8; Self::SIZE];
        out[0..4].copy_from_slice(&self.c_iflag.to_le_bytes());
        out[4..8].copy_from_slice(&self.c_oflag.to_le_bytes());
        out[8..12].copy_from_slice(&self.c_cflag.to_le_bytes());
        out[12..16].copy_from_slice(&self.c_lflag.to_le_bytes());
        out[16] = self.c_line;
        out[17..36].copy_from_slice(&self.c_cc);
        out
    }

    /// Parse the 36 bytes from a `ioctl` argument.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < Self::SIZE {
            return None;
        }
        let mut c_cc = [0u8; 19];
        c_cc.copy_from_slice(&bytes[17..36]);
        Some(Self {
            c_iflag: u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            c_oflag: u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
            c_cflag: u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
            c_lflag: u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]),
            c_line: bytes[16],
            c_cc,
        })
    }

    fn nl_to_crlf(self) -> bool {
        self.c_oflag & OPOST != 0 && self.c_oflag & ONLCR != 0
    }
}

/// `struct winsize` (8 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WinSize {
    pub ws_row: u16,
    pub ws_col: u16,
    pub ws_xpixel: u16,
    pub ws_ypixel: u16,
}

impl WinSize {
    pub const SIZE: usize = 8;

    pub const fn new(rows: u16, cols: u16) -> Self {
        Self {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        }
    }

    pub fn to_bytes(self) -> [u8; Self::SIZE] {
        let mut out = [0u8; Self::SIZE];
        out[0..2].copy_from_slice(&self.ws_row.to_le_bytes());
        out[2..4].copy_from_slice(&self.ws_col.to_le_bytes());
        out[4..6].copy_from_slice(&self.ws_xpixel.to_le_bytes());
        out[6..8].copy_from_slice(&self.ws_ypixel.to_le_bytes());
        out
    }

    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < Self::SIZE {
            return None;
        }
        Some(Self {
            ws_row: u16::from_le_bytes([bytes[0], bytes[1]]),
            ws_col: u16::from_le_bytes([bytes[2], bytes[3]]),
            ws_xpixel: u16::from_le_bytes([bytes[4], bytes[5]]),
            ws_ypixel: u16::from_le_bytes([bytes[6], bytes[7]]),
        })
    }
}

// ---------------------------------------------------------------------------
// Tty
// ---------------------------------------------------------------------------

/// Canonical console on top of a [`TextIo`].
pub struct Tty {
    io: Box<dyn TextIo>,
    termios: Termios,
    winsize: WinSize,
    /// Characters of the line currently being edited (not yet readable).
    line: Vec<u8>,
    /// Byte index of the cursor inside [`Self::line`] (char boundary).
    cursor: usize,
    /// Bytes of completed lines, ready for [`Console::read`].
    ready: VecDeque<u8>,
    /// Block on an empty queue (console) instead of returning `EAGAIN`.
    blocking: bool,
    /// A Ctrl-D on an empty line was seen; the next read returns EOF.
    eof: bool,
}

impl Tty {
    /// Create a blocking TTY (the normal kernel console).
    pub fn new(io: Box<dyn TextIo>) -> Self {
        Self::with_options(io, true)
    }

    /// Create a non-blocking TTY; reads with no complete line return
    /// [`Errno::Again`]. Used by tests and by `O_NONBLOCK` users.
    pub fn nonblocking(io: Box<dyn TextIo>) -> Self {
        Self::with_options(io, false)
    }

    fn with_options(io: Box<dyn TextIo>, blocking: bool) -> Self {
        Self {
            io,
            termios: Termios::default_tty(),
            winsize: WinSize::new(24, 80),
            line: Vec::new(),
            cursor: 0,
            ready: VecDeque::new(),
            blocking,
            eof: false,
        }
    }

    pub fn blocking(&self) -> bool {
        self.blocking
    }

    pub fn set_blocking(&mut self, blocking: bool) {
        self.blocking = blocking;
    }

    pub fn termios(&self) -> Termios {
        self.termios
    }

    pub fn set_termios(&mut self, termios: Termios) {
        self.termios = termios;
    }

    pub fn winsize(&self) -> WinSize {
        self.winsize
    }

    pub fn set_winsize(&mut self, winsize: WinSize) {
        self.winsize = winsize;
    }

    /// Bytes waiting in the completed-line queue.
    pub fn pending(&self) -> usize {
        self.ready.len()
    }

    /// The line currently being edited (before Enter).
    pub fn current_line(&self) -> &[u8] {
        &self.line
    }

    /// Handle one `ioctl` request. `arg` points at the userspace buffer.
    pub fn ioctl(&mut self, request: u64, arg: &mut [u8]) -> Result<(), Errno> {
        match request {
            TCGETS => {
                if arg.len() < Termios::SIZE {
                    return Err(Errno::Inval);
                }
                arg[..Termios::SIZE].copy_from_slice(&self.termios.to_bytes());
                Ok(())
            }
            TCSETS | TCSETSW | TCSETSF => {
                let termios = Termios::from_bytes(arg).ok_or(Errno::Inval)?;
                self.termios = termios;
                Ok(())
            }
            TIOCGWINSZ => {
                if arg.len() < WinSize::SIZE {
                    return Err(Errno::Inval);
                }
                arg[..WinSize::SIZE].copy_from_slice(&self.winsize.to_bytes());
                Ok(())
            }
            TIOCSWINSZ => {
                self.winsize = WinSize::from_bytes(arg).ok_or(Errno::Inval)?;
                Ok(())
            }
            _ => Err(Errno::NotTy),
        }
    }

    fn echo(&mut self, bytes: &[u8]) {
        self.io.write(bytes);
    }

    /// Poll and process all currently available keys.
    fn pump(&mut self) {
        while let Some(key) = self.io.poll_key() {
            if self.handle_key(key) {
                break;
            }
        }
    }

    /// Process one key. Returns `true` when the line is complete (Enter,
    /// Ctrl-D) and pumping should stop.
    ///
    /// The line discipline is a small canonical line editor: printable text is
    /// inserted at the cursor, Backspace/Delete/Left/Right/Home/End move and
    /// edit, and PageUp/PageDown move the cursor by one screen page
    /// (`winsize.ws_col * winsize.ws_row` characters). The TTY has no output
    /// scrollback; page movement therefore applies to the input line.
    fn handle_key(&mut self, key: Key) -> bool {
        match key {
            Key::Char(c) => {
                let mut encoded = [0u8; 4];
                let text = c.encode_utf8(&mut encoded);
                self.insert(text.as_bytes());
                false
            }
            Key::Tab => {
                self.insert(b"\t");
                false
            }
            Key::Enter => {
                self.echo(b"\r\n");
                self.ready.extend(self.line.drain(..));
                self.ready.push_back(b'\n');
                self.cursor = 0;
                true
            }
            Key::Backspace => {
                self.backspace();
                false
            }
            Key::Delete => {
                self.delete_forward();
                false
            }
            Key::Left => {
                self.move_left(1);
                false
            }
            Key::Right => {
                self.move_right(1);
                false
            }
            Key::Home => {
                self.move_left(usize::MAX);
                false
            }
            Key::End => {
                self.move_right(usize::MAX);
                false
            }
            Key::PageUp => {
                self.move_left(self.page_chars());
                false
            }
            Key::PageDown => {
                self.move_right(self.page_chars());
                false
            }
            Key::Interrupt => {
                self.line.clear();
                self.cursor = 0;
                self.echo(b"^C\r\n");
                false
            }
            Key::CtrlD => {
                if self.line.is_empty() {
                    self.eof = true;
                    true
                } else {
                    // Flush the pending line without a newline.
                    self.ready.extend(self.line.drain(..));
                    self.cursor = 0;
                    true
                }
            }
            // History and clear-screen handling are not implemented yet.
            Key::Escape
            | Key::Up
            | Key::Down
            | Key::CtrlL
            | Key::CtrlR
            | Key::F(_)
            | Key::Unknown => false,
        }
    }

    /// Number of characters that fit on one screen page.
    fn page_chars(&self) -> usize {
        let cols = usize::from(self.winsize.ws_col).max(1);
        let rows = usize::from(self.winsize.ws_row).max(1);
        cols.saturating_mul(rows).max(1)
    }

    /// Insert bytes at the cursor and echo them (redraw when in the middle).
    fn insert(&mut self, bytes: &[u8]) {
        let at = self.cursor.min(self.line.len());
        self.line.splice(at..at, bytes.iter().copied());
        self.cursor = at + bytes.len();
        if self.cursor == self.line.len() {
            self.echo(bytes);
        } else {
            self.redraw();
        }
    }

    fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let previous = prev_char_boundary(&self.line, self.cursor);
        self.line.drain(previous..self.cursor);
        self.cursor = previous;
        if self.cursor == self.line.len() {
            self.echo(b"\x08 \x08");
        } else {
            self.redraw();
        }
    }

    fn delete_forward(&mut self) {
        if self.cursor >= self.line.len() {
            return;
        }
        let next = next_char_boundary(&self.line, self.cursor);
        self.line.drain(self.cursor..next);
        self.redraw();
    }

    /// Move the cursor left by at most `chars` characters.
    fn move_left(&mut self, chars: usize) {
        let mut moved = 0;
        while moved < chars && self.cursor > 0 {
            let previous = prev_char_boundary(&self.line, self.cursor);
            self.cursor = previous;
            self.echo(b"\x08");
            moved += 1;
        }
    }

    /// Move the cursor right by at most `chars` characters, re-echoing them.
    fn move_right(&mut self, chars: usize) {
        let mut moved = 0;
        while moved < chars && self.cursor < self.line.len() {
            let next = next_char_boundary(&self.line, self.cursor);
            let bytes = self.line[self.cursor..next].to_vec();
            self.echo(&bytes);
            self.cursor = next;
            moved += 1;
        }
    }

    /// Redraw the whole input line and place the cursor at its position.
    ///
    /// Erases by backspacing over the previous contents (no ANSI dependence);
    /// wrapped lines are not handled specially, matching the rest of the TTY.
    fn redraw(&mut self) {
        let total = char_count(&self.line);
        for _ in 0..total {
            self.echo(b"\x08 \x08");
        }
        let text = self.line.clone();
        self.echo(&text);
        let after = char_count(&self.line[self.cursor.min(self.line.len())..]);
        for _ in 0..after {
            self.echo(b"\x08");
        }
    }

    fn write_bytes(&mut self, bytes: &[u8]) {
        if !self.termios.nl_to_crlf() {
            self.io.write(bytes);
            return;
        }
        let mut translated = Vec::with_capacity(bytes.len() + 8);
        let mut previous = 0u8;
        for &byte in bytes {
            if byte == b'\n' && previous != b'\r' {
                translated.push(b'\r');
            }
            translated.push(byte);
            previous = byte;
        }
        self.io.write(&translated);
    }
}

/// Byte index of the previous UTF-8 character boundary.
fn prev_char_boundary(bytes: &[u8], index: usize) -> usize {
    let mut i = index.min(bytes.len()).saturating_sub(1);
    while i > 0 && (bytes[i] & 0xC0) == 0x80 {
        i -= 1;
    }
    i
}

/// Byte index of the next UTF-8 character boundary.
fn next_char_boundary(bytes: &[u8], index: usize) -> usize {
    let mut i = index.saturating_add(1);
    while i < bytes.len() && (bytes[i] & 0xC0) == 0x80 {
        i += 1;
    }
    i.min(bytes.len())
}

/// Number of UTF-8 characters (one terminal cell each for ASCII).
fn char_count(bytes: &[u8]) -> usize {
    bytes.iter().filter(|byte| (**byte & 0xC0) != 0x80).count()
}

impl ConsoleDevice for Tty {
    fn ioctl(&mut self, request: u64, arg: &mut [u8]) -> Result<(), Errno> {
        Tty::ioctl(self, request, arg)
    }

    fn is_tty(&self) -> bool {
        true
    }
}

impl Console for Tty {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, Errno> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            self.pump();
            if !self.ready.is_empty() {
                let count = buf.len().min(self.ready.len());
                for slot in buf.iter_mut().take(count) {
                    *slot = self.ready.pop_front().unwrap_or(0);
                }
                return Ok(count);
            }
            if self.eof {
                self.eof = false;
                return Ok(0);
            }
            if !self.blocking {
                return Err(Errno::Again);
            }
            match self.io.read_key() {
                Some(key) => {
                    self.handle_key(key);
                }
                None => return Err(Errno::Again),
            }
        }
    }

    fn write(&mut self, buf: &[u8]) -> Result<usize, Errno> {
        self.write_bytes(buf);
        Ok(buf.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn termios_layout_is_36_bytes() {
        assert_eq!(core::mem::size_of::<Termios>(), Termios::SIZE);
        let termios = Termios::default_tty();
        let bytes = termios.to_bytes();
        assert_eq!(bytes.len(), 36);
        assert_eq!(Termios::from_bytes(&bytes), Some(termios));
        assert_eq!(Termios::from_bytes(&bytes[..35]), None);
    }

    #[test]
    fn ioctl_roundtrip_and_unknown_request() {
        let mut tty = Tty::nonblocking(Box::new(NullIo));
        let mut arg = [0u8; Termios::SIZE];
        tty.ioctl(TCGETS, &mut arg).unwrap();
        assert_eq!(arg, Termios::default_tty().to_bytes());

        let mut changed = Termios::default_tty();
        changed.c_lflag &= !ECHO;
        tty.ioctl(TCSETS, &mut changed.to_bytes()).unwrap();
        assert_eq!(tty.termios().c_lflag & ECHO, 0);

        let mut size = [0u8; WinSize::SIZE];
        tty.ioctl(TIOCGWINSZ, &mut size).unwrap();
        assert_eq!(WinSize::from_bytes(&size), Some(WinSize::new(24, 80)));
        assert_eq!(tty.ioctl(0x1234, &mut []), Err(Errno::NotTy));

        let mut small = [0u8; 4];
        assert_eq!(tty.ioctl(TCGETS, &mut small), Err(Errno::Inval));
    }

    struct NullIo;

    impl TextIo for NullIo {
        fn write(&mut self, _bytes: &[u8]) {}
        fn poll_key(&mut self) -> Option<Key> {
            None
        }
    }
}
