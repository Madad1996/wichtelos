//! Surface-client text IO for the process terminal.
//!
//! The desktop process owns a shared-memory surface (`rkos_surface_client`)
//! and forwards `KEY` events. [`SurfaceIo`] turns that into the shell's
//! [`TextIo`] contract:
//!
//! * `write` interprets the ASCII/ANSI subset the shell emits (CR/LF/BS/TAB,
//!   `ESC[2J`, `ESC[H`, `ESC[K`, cursor moves) into a cell grid with
//!   scrollback,
//! * [`SurfaceIo::render`] paints the visible rows with the 8x16 font into a
//!   [`SurfaceBuffer`] (the compositor presents it),
//! * [`SurfaceIo::push_event`] converts compositor `KEY` events into
//!   [`Key`] values for `poll_key` / the app's input line.
//!
//! This module is only compiled with the `surface` feature, so the kernel and
//! bootloader builds of `rkos-terminal` stay dependency-free.
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use rkos_gfx::Color;
use rkos_surface_client::{Event, SurfaceBuffer};

use crate::io::{Key, TextIo};

/// Width of one character cell in pixels.
pub const CELL_W: i32 = 8;
/// Height of one character cell in pixels.
pub const CELL_H: i32 = 16;

/// Modifier bits of `KEY` events. `de.elf` currently sends printable keys as
/// `0x8000 | char` (no modifiers) and uses bit 2 for Ctrl; the other bits are
/// reserved and mapped like a normal keyboard when set.
pub const MOD_SHIFT: u8 = 1;
pub const MOD_ALT: u8 = 2;
pub const MOD_CTRL: u8 = 4;

/// Direct-character extension used by `de.elf`: `0x8000 | ASCII char`.
pub const DIRECT_CHAR: u16 = 0x8000;

/// Colours used by [`SurfaceIo::render`].
#[derive(Clone, Copy, Debug)]
pub struct SurfaceStyle {
    pub background: Color,
    pub text: Color,
    pub cursor: Color,
}

impl Default for SurfaceStyle {
    fn default() -> Self {
        Self {
            background: Color::rgb(18, 18, 24),
            text: Color::rgb(224, 224, 224),
            cursor: Color::rgb(122, 162, 247),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Esc {
    Normal,
    Escape,
    Csi,
}

/// A cell grid with scrollback plus a surface renderer.
pub struct SurfaceIo {
    cols: usize,
    rows: usize,
    lines: Vec<Vec<char>>,
    /// Current line index inside `lines`.
    row: usize,
    col: usize,
    /// Rows scrolled back from the bottom (0 = live).
    scroll: usize,
    esc: Esc,
    csi: String,
    keys: VecDeque<Key>,
}

impl SurfaceIo {
    /// Create a `cols` x `rows` text surface.
    pub fn new(cols: usize, rows: usize) -> Self {
        let cols = cols.max(2);
        let rows = rows.max(2);
        Self {
            cols,
            rows,
            lines: vec![Vec::new()],
            row: 0,
            col: 0,
            scroll: 0,
            esc: Esc::Normal,
            csi: String::new(),
            keys: VecDeque::new(),
        }
    }

    pub fn cols(&self) -> usize {
        self.cols
    }

    pub fn rows(&self) -> usize {
        self.rows
    }

    /// Number of stored rows (scrollback included).
    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    /// All stored rows as text (scrollback included).
    pub fn grid_text(&self) -> Vec<String> {
        self.lines
            .iter()
            .map(|line| line.iter().collect())
            .collect()
    }

    /// Currently visible rows joined with `\n`.
    pub fn visible_text(&self) -> String {
        let (start, end) = self.window();
        let mut out = String::new();
        for (offset, line) in self.lines[start..end].iter().enumerate() {
            if offset > 0 {
                out.push('\n');
            }
            out.extend(line.iter());
        }
        out
    }

    /// `(row, column)` of the input cursor in grid coordinates.
    pub fn cursor(&self) -> (usize, usize) {
        (self.row, self.col)
    }

    pub fn scroll(&self) -> usize {
        self.scroll
    }

    fn window(&self) -> (usize, usize) {
        let end = self.lines.len().saturating_sub(self.scroll);
        let start = end.saturating_sub(self.rows);
        (start, end)
    }

    /// Scroll back one page (older output).
    pub fn page_up(&mut self) {
        let max = self.lines.len().saturating_sub(self.rows);
        self.scroll = (self.scroll + self.rows).min(max);
    }

    /// Scroll forward one page (newer output).
    pub fn page_down(&mut self) {
        self.scroll = self.scroll.saturating_sub(self.rows);
    }

    /// Queue a key (already converted) for [`TextIo::poll_key`].
    pub fn push_key(&mut self, key: Key) {
        self.keys.push_back(key);
    }

    /// Queue keys from a compositor event; presses only, releases ignored.
    pub fn push_event(&mut self, event: &Event) {
        if let Event::Key {
            code,
            pressed,
            mods,
            ..
        } = *event
        {
            if pressed {
                if let Some(key) = key_from_linux(code, mods) {
                    self.keys.push_back(key);
                }
            }
        }
    }

    /// Paint the visible rows and the block cursor into a surface buffer.
    pub fn render(&mut self, buffer: &mut SurfaceBuffer, style: &SurfaceStyle) {
        let Some(mut fb) = buffer.framebuffer() else {
            return;
        };
        fb.clear(style.background);
        if self.scroll > 0 {
            self.scroll = self.scroll.min(self.lines.len().saturating_sub(self.rows));
        }
        let (start, end) = self.window();
        for (offset, line) in self.lines[start..end].iter().enumerate() {
            for (column, ch) in line.iter().take(self.cols).enumerate() {
                if *ch == ' ' || *ch == '\t' {
                    continue;
                }
                let x = column as i32 * CELL_W;
                let y = offset as i32 * CELL_H;
                fb.draw_char(x, y, *ch as u8, style.text);
            }
        }
        let cursor_row = self.row.saturating_sub(start);
        if self.scroll == 0 && cursor_row < self.rows && self.col < self.cols {
            let x = self.col as i32 * CELL_W;
            let y = cursor_row as i32 * CELL_H;
            fb.fill_rect(x, y + CELL_H - 3, CELL_W, 3, style.cursor);
        }
    }

    // ------------------------------------------------------------------
    // Grid editing (output side)
    // ------------------------------------------------------------------

    fn ensure_line(&mut self, index: usize) {
        while self.lines.len() <= index {
            self.lines.push(Vec::new());
        }
    }

    fn newline(&mut self) {
        self.row += 1;
        self.ensure_line(self.row);
        self.col = 0;
        self.scroll = 0;
    }

    fn put_char(&mut self, ch: char) {
        if self.col >= self.cols {
            self.newline();
        }
        self.ensure_line(self.row);
        let row = &mut self.lines[self.row];
        while row.len() < self.col {
            row.push(' ');
        }
        if row.len() == self.col {
            row.push(ch);
        } else {
            row[self.col] = ch;
        }
        self.col += 1;
        self.scroll = 0;
    }

    fn reset(&mut self) {
        self.lines = vec![Vec::new()];
        self.row = 0;
        self.col = 0;
        self.scroll = 0;
        self.esc = Esc::Normal;
        self.csi.clear();
    }

    fn write_byte(&mut self, byte: u8) {
        match self.esc {
            Esc::Normal => self.write_normal(byte),
            Esc::Escape => {
                if byte == b'[' {
                    self.esc = Esc::Csi;
                    self.csi.clear();
                } else {
                    self.esc = Esc::Normal;
                }
            }
            Esc::Csi => {
                if (0x40..=0x7e).contains(&byte) {
                    self.csi_dispatch(byte);
                    self.esc = Esc::Normal;
                } else {
                    self.csi.push(byte as char);
                }
            }
        }
    }

    fn write_normal(&mut self, byte: u8) {
        match byte {
            0x1b => self.esc = Esc::Escape,
            b'\n' => self.newline(),
            b'\r' => self.col = 0,
            0x08 => {
                self.col = self.col.saturating_sub(1);
            }
            b'\t' => {
                let next = (self.col / 8 + 1) * 8;
                while self.col < next && self.col < self.cols {
                    self.put_char(' ');
                }
            }
            0x07 => {}
            byte if byte.is_ascii_graphic() || byte == b' ' => self.put_char(byte as char),
            _ => {}
        }
    }

    fn csi_dispatch(&mut self, command: u8) {
        let param = self
            .csi
            .split(';')
            .next()
            .and_then(|value| {
                if value.is_empty() {
                    None
                } else {
                    value.parse::<usize>().ok()
                }
            })
            .unwrap_or(1);
        match command {
            b'J' => {
                if param >= 2 {
                    self.reset();
                }
            }
            b'H' | b'f' => {
                self.row = 0;
                self.col = 0;
                self.scroll = 0;
            }
            b'K' => {
                if let Some(row) = self.lines.get_mut(self.row) {
                    row.truncate(self.col);
                }
            }
            b'D' => self.col = self.col.saturating_sub(param.max(1)),
            b'C' => self.col = (self.col + param.max(1)).min(self.cols - 1),
            b'A' => {
                self.row = self.row.saturating_sub(param.max(1));
                self.col = self.col.min(self.lines[self.row].len());
            }
            b'B' => {
                self.row = self.row.saturating_add(param.max(1));
                self.ensure_line(self.row);
            }
            _ => {}
        }
    }
}

impl TextIo for SurfaceIo {
    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.write_byte(*byte);
        }
    }

    fn poll_key(&mut self) -> Option<Key> {
        self.keys.pop_front()
    }
}

/// Map a surface `KEY` code (+ modifiers) to a terminal [`Key`].
///
/// Accepts both the raw Linux key codes and the `0x8000 | char` direct
/// extension that `de.elf` uses for printable characters.
pub fn key_from_linux(code: u16, mods: u8) -> Option<Key> {
    if code & DIRECT_CHAR != 0 {
        return match code {
            0x8003 => Some(Key::Interrupt),
            0x800c => Some(Key::CtrlL),
            0x800d => Some(Key::CtrlD),
            _ => char::from_u32(u32::from(code & !DIRECT_CHAR)).map(Key::Char),
        };
    }
    let shift = mods & MOD_SHIFT != 0;
    let ctrl = mods & MOD_CTRL != 0;
    if ctrl {
        return match code {
            46 => Some(Key::Interrupt), // C
            32 => Some(Key::CtrlD),     // D
            38 => Some(Key::CtrlL),     // L
            _ => None,
        };
    }
    let key = match code {
        1 => Key::Escape,
        14 => Key::Backspace,
        15 => Key::Tab,
        28 => Key::Enter,
        57 => Key::Char(' '),
        102 => Key::Home,
        103 => Key::Up,
        104 => Key::PageUp,
        105 => Key::Left,
        106 => Key::Right,
        107 => Key::End,
        108 => Key::Down,
        109 => Key::PageDown,
        111 => Key::Delete,
        59..=68 => Key::F((code - 59 + 1) as u8),
        87 => Key::F(11),
        88 => Key::F(12),
        _ => Key::Char(character(code, shift)?),
    };
    Some(key)
}

/// US-layout character for a Linux key code (letters, digits, punctuation).
fn character(code: u16, shift: bool) -> Option<char> {
    let ch = match code {
        16 => 'q',
        17 => 'w',
        18 => 'e',
        19 => 'r',
        20 => 't',
        21 => 'y',
        22 => 'u',
        23 => 'i',
        24 => 'o',
        25 => 'p',
        30 => 'a',
        31 => 's',
        32 => 'd',
        33 => 'f',
        34 => 'g',
        35 => 'h',
        36 => 'j',
        37 => 'k',
        38 => 'l',
        44 => 'z',
        45 => 'x',
        46 => 'c',
        47 => 'v',
        48 => 'b',
        49 => 'n',
        50 => 'm',
        2 => '1',
        3 => '2',
        4 => '3',
        5 => '4',
        6 => '5',
        7 => '6',
        8 => '7',
        9 => '8',
        10 => '9',
        11 => '0',
        12 => '-',
        13 => '=',
        26 => '[',
        27 => ']',
        39 => ';',
        40 => '\'',
        41 => '`',
        43 => '\\',
        51 => ',',
        52 => '.',
        53 => '/',
        _ => return None,
    };
    if shift {
        Some(match ch {
            'a'..='z' => ch.to_ascii_uppercase(),
            '1' => '!',
            '2' => '@',
            '3' => '#',
            '4' => '$',
            '5' => '%',
            '6' => '^',
            '7' => '&',
            '8' => '*',
            '9' => '(',
            '0' => ')',
            '-' => '_',
            '=' => '+',
            '[' => '{',
            ']' => '}',
            ';' => ':',
            '\'' => '"',
            '`' => '~',
            '\\' => '|',
            ',' => '<',
            '.' => '>',
            '/' => '?',
            other => other,
        })
    } else {
        Some(ch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn io(rows: usize) -> SurfaceIo {
        SurfaceIo::new(20, rows)
    }

    #[test]
    fn writes_text_and_wraps() {
        let mut io = io(5);
        io.write(b"hello\r\nworld");
        assert_eq!(io.visible_text(), "hello\nworld");
        io.write(b"!");
        assert_eq!(
            io.grid_text(),
            vec![String::from("hello"), String::from("world!")]
        );
    }

    #[test]
    fn carriage_return_overwrites_the_line() {
        let mut io = io(5);
        io.write(b"abc\rXY");
        assert_eq!(io.visible_text(), "XYc");
    }

    #[test]
    fn backspace_and_tab_move_the_cursor() {
        let mut io = io(5);
        io.write(b"ab\x08c");
        assert_eq!(io.visible_text(), "ac");
        io.write(b"\tZ");
        assert_eq!(io.visible_text(), "ac      Z");
    }

    #[test]
    fn ansi_clear_and_erase_line_are_understood() {
        let mut io = io(5);
        io.write(b"abc\x1b[2Jdef");
        assert_eq!(io.visible_text(), "def");
        io.write(b"\r\x1b[Kxy");
        assert_eq!(io.visible_text(), "xy");
    }

    #[test]
    fn scrollback_pages() {
        let mut io = io(2);
        for i in 0..10 {
            io.write(alloc::format!("line{i}\r\n").as_bytes());
        }
        assert!(io.line_count() >= 10);
        assert!(io.visible_text().contains("line9"));
        io.page_up();
        assert!(io.scroll() > 0);
        assert!(!io.visible_text().contains("line9"));
        io.page_down();
        assert_eq!(io.scroll(), 0);
    }

    #[test]
    fn key_events_are_converted() {
        let mut io = io(4);
        io.push_event(&Event::Key {
            id: 1,
            code: 28,
            pressed: true,
            mods: 0,
        });
        io.push_event(&Event::Key {
            id: 1,
            code: 30,
            pressed: true,
            mods: 0,
        });
        io.push_event(&Event::Key {
            id: 1,
            code: 30,
            pressed: false,
            mods: 0,
        });
        io.push_event(&Event::Key {
            id: 1,
            code: 30,
            pressed: true,
            mods: MOD_SHIFT,
        });
        assert_eq!(io.poll_key(), Some(Key::Enter));
        assert_eq!(io.poll_key(), Some(Key::Char('a')));
        assert_eq!(io.poll_key(), Some(Key::Char('A')));
        assert_eq!(io.poll_key(), None);
    }

    #[test]
    fn key_codes_cover_editing_and_function_keys() {
        assert_eq!(key_from_linux(1, 0), Some(Key::Escape));
        assert_eq!(key_from_linux(15, 0), Some(Key::Tab));
        assert_eq!(key_from_linux(104, 0), Some(Key::PageUp));
        assert_eq!(key_from_linux(109, 0), Some(Key::PageDown));
        assert_eq!(key_from_linux(59, 0), Some(Key::F(1)));
        assert_eq!(key_from_linux(88, 0), Some(Key::F(12)));
        assert_eq!(key_from_linux(46, MOD_CTRL), Some(Key::Interrupt));
        assert_eq!(key_from_linux(32, MOD_CTRL), Some(Key::CtrlD));
        assert_eq!(key_from_linux(38, MOD_CTRL), Some(Key::CtrlL));
        assert_eq!(key_from_linux(999, 0), None);
    }

    #[test]
    fn direct_character_extension_matches_de_elf() {
        assert_eq!(
            key_from_linux(0x8000 | b'a' as u16, 0),
            Some(Key::Char('a'))
        );
        assert_eq!(
            key_from_linux(0x8000 | b'/' as u16, 0),
            Some(Key::Char('/'))
        );
        assert_eq!(key_from_linux(0x8003, 0), Some(Key::Interrupt));
        assert_eq!(key_from_linux(0x800c, 0), Some(Key::CtrlL));
        assert_eq!(key_from_linux(0x800d, 0), Some(Key::CtrlD));
    }

    #[test]
    fn render_paints_text_and_cursor() {
        let width = 160;
        let height = 80;
        let mut pixels = vec![0u8; (width * height * 4) as usize];
        let mut surface = SurfaceBuffer::new(&mut pixels, width, height, width * 4).unwrap();
        let mut io = io(4);
        io.write(b"hi");
        let style = SurfaceStyle::default();
        io.render(&mut surface, &style);
        // Some pixels must differ from the background colour.
        let background = style.background.to_rgb32();
        let painted = pixels
            .chunks_exact(4)
            .filter(|px| u32::from_le_bytes([px[0], px[1], px[2], px[3]]) != background)
            .count();
        assert!(painted > 0, "render produced only background pixels");
    }
}
