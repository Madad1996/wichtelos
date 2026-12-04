//! Character-cell screen for the editor.
//!
//! NanoRust renders straight to the terminal with `termion`/`crossterm`. The
//! port replaces that layer with a small grid of [`Cell`]s (character + style)
//! that the app paints through `rkos-gfx`'s 8x16 font. Layout is nano-like:
//! text rows, one status line and one shortcut line at the bottom, optional
//! line numbers, soft wrapping (`Alt+W`) and horizontal scrolling when
//! wrapping is off.
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::doc::Document;

/// Visual class of one cell; the app maps it to a palette colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Text,
    Dim,
    Accent,
    Warn,
}

/// One character cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    pub ch: char,
    pub style: Style,
}

impl Default for Cell {
    fn default() -> Self {
        Self {
            ch: ' ',
            style: Style::Text,
        }
    }
}

/// Display options of the editor view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct View {
    /// Soft-wrap long lines (nano default); `false` scrolls horizontally.
    pub wrap: bool,
    /// Show line numbers in a gutter.
    pub numbers: bool,
    /// Expansion width of a tab character.
    pub tab_size: usize,
    /// Continue the previous line's indentation on Enter.
    pub auto_indent: bool,
    /// View mode: editing keys are refused.
    pub read_only: bool,
}

impl Default for View {
    fn default() -> Self {
        Self {
            wrap: true,
            numbers: false,
            tab_size: 8,
            auto_indent: true,
            read_only: false,
        }
    }
}

/// One rendered display row (a doc line can occupy several when wrapping).
#[derive(Clone, Debug)]
struct DisplayRow {
    doc_row: usize,
    cells: Vec<Cell>,
}

/// Cell grid plus layout state (scroll offsets, cursor position).
pub struct Screen {
    pub width: usize,
    pub height: usize,
    cells: Vec<Cell>,
    /// Cursor position in cells.
    pub cursor: (usize, usize),
    /// Whether the cursor should be drawn (false in the help overlay).
    pub cursor_visible: bool,
    /// First visible display row.
    pub scroll: usize,
    /// First visible character column (only used without wrapping).
    pub hscroll: usize,
    /// Number of display rows needed for the current document.
    pub total_rows: usize,
    /// Gutter width (line numbers) of the last render.
    pub gutter: usize,
}

impl Default for Screen {
    fn default() -> Self {
        Self::new()
    }
}

impl Screen {
    pub fn new() -> Self {
        Self {
            width: 0,
            height: 0,
            cells: Vec::new(),
            cursor: (0, 0),
            cursor_visible: true,
            scroll: 0,
            hscroll: 0,
            total_rows: 0,
            gutter: 0,
        }
    }

    /// Set the grid size; clears the grid.
    pub fn resize(&mut self, width: usize, height: usize) {
        self.width = width;
        self.height = height;
        self.cells = vec![Cell::default(); width.saturating_mul(height)];
    }

    /// Number of text rows (everything above status + shortcut line).
    pub fn text_height(&self) -> usize {
        self.height.saturating_sub(2)
    }

    pub fn cell(&self, x: usize, y: usize) -> Cell {
        if x >= self.width || y >= self.height {
            return Cell::default();
        }
        self.cells[y * self.width + x]
    }

    fn set(&mut self, x: usize, y: usize, ch: char, style: Style) {
        if x < self.width && y < self.height {
            self.cells[y * self.width + x] = Cell { ch, style };
        }
    }

    pub fn text_at(&self, y: usize) -> String {
        let mut out = String::new();
        for x in 0..self.width {
            out.push(self.cell(x, y).ch);
        }
        out
    }

    /// Gutter width for a document with `lines` lines and `numbers` enabled.
    fn gutter_width(lines: usize, numbers: bool) -> usize {
        if !numbers {
            return 0;
        }
        let digits = {
            let mut value = lines.max(1);
            let mut digits = 1;
            while value >= 10 {
                value /= 10;
                digits += 1;
            }
            digits
        };
        digits + 1
    }

    /// Expand a line into display characters, turning tabs into spaces.
    fn expand(line: &[char], tab_size: usize) -> Vec<char> {
        let tab_size = tab_size.max(1);
        let mut out = Vec::with_capacity(line.len());
        for ch in line {
            if *ch == '\t' {
                let pad = tab_size - (out.len() % tab_size);
                for _ in 0..pad {
                    out.push(' ');
                }
            } else {
                out.push(*ch);
            }
        }
        out
    }

    /// Render document, status line and shortcut line into the grid.
    ///
    /// `status` is the content of the second-to-last row, `hint` the last row
    /// (nano's two bottom lines). The cursor is placed for the document text;
    /// callers switch to prompt mode with [`Screen::place_cursor`].
    pub fn render(&mut self, doc: &Document, view: View, status: &str, hint: &str) {
        if self.width == 0 || self.height == 0 {
            return;
        }
        for cell in &mut self.cells {
            *cell = Cell::default();
        }
        self.gutter = Self::gutter_width(doc.line_count(), view.numbers);
        let text_width = self.width.saturating_sub(self.gutter).max(1);
        let text_height = self.text_height();

        // 1. Build display rows for every document line.
        let mut rows: Vec<DisplayRow> = Vec::new();
        let mut cursor_row = 0usize;
        let mut cursor_col_in_row = 0usize;
        let cursor = doc.cursor();
        for (row_index, line) in doc.lines().iter().enumerate() {
            let expanded = Self::expand(line, view.tab_size);
            // Render column of the cursor inside this (expanded) line.
            let cursor_render = if row_index == cursor.row {
                let raw = Self::expand(&line[..cursor.col.min(line.len())], view.tab_size);
                raw.len()
            } else {
                0
            };
            if view.wrap {
                let segments = (expanded.len() / text_width) + 1;
                for segment in 0..segments {
                    let start = segment * text_width;
                    let end = (start + text_width).min(expanded.len());
                    let cells = expanded[start..end]
                        .iter()
                        .map(|ch| Cell {
                            ch: *ch,
                            style: Style::Text,
                        })
                        .collect();
                    if row_index == cursor.row {
                        let seg = (cursor_render / text_width).min(segments - 1);
                        if segment == seg {
                            cursor_row = rows.len();
                            cursor_col_in_row = cursor_render - start;
                        }
                    }
                    let _ = start;
                    rows.push(DisplayRow {
                        doc_row: row_index,
                        cells,
                    });
                }
            } else {
                let cells = expanded
                    .iter()
                    .map(|ch| Cell {
                        ch: *ch,
                        style: Style::Text,
                    })
                    .collect();
                if row_index == cursor.row {
                    cursor_row = rows.len();
                    cursor_col_in_row = cursor_render;
                }
                rows.push(DisplayRow {
                    doc_row: row_index,
                    cells,
                });
            }
        }
        self.total_rows = rows.len();

        // 2. Keep the cursor visible.
        if view.wrap {
            self.hscroll = 0;
            if cursor_row < self.scroll {
                self.scroll = cursor_row;
            } else if text_height > 0 && cursor_row >= self.scroll + text_height {
                self.scroll = cursor_row + 1 - text_height;
            }
            let max_scroll = rows.len().saturating_sub(text_height.max(1));
            self.scroll = self.scroll.min(max_scroll);
        } else {
            self.scroll = self.scroll.min(rows.len().saturating_sub(1));
            if cursor_row < self.scroll {
                self.scroll = cursor_row;
            } else if text_height > 0 && cursor_row >= self.scroll + text_height {
                self.scroll = cursor_row + 1 - text_height;
            }
            if cursor_col_in_row < self.hscroll {
                self.hscroll = cursor_col_in_row;
            } else if cursor_col_in_row >= self.hscroll + text_width {
                self.hscroll = cursor_col_in_row + 1 - text_width;
            }
        }

        // 3. Paint the visible text rows with the line-number gutter.
        for screen_row in 0..text_height {
            let index = self.scroll + screen_row;
            let Some(display) = rows.get(index) else {
                break;
            };
            if view.numbers {
                let first = index == 0 || rows[index - 1].doc_row != display.doc_row;
                let number = if first {
                    format!("{:>width$}", display.doc_row + 1, width = self.gutter - 1)
                } else {
                    " ".repeat(self.gutter.saturating_sub(1))
                };
                for (offset, ch) in number.chars().enumerate() {
                    self.set(offset, screen_row, ch, Style::Dim);
                }
                self.set(self.gutter.saturating_sub(1), screen_row, ' ', Style::Dim);
            }
            let offset = if view.wrap { 0 } else { self.hscroll };
            for (column, cell) in display.cells.iter().skip(offset).enumerate() {
                let x = self.gutter + column;
                if x >= self.width {
                    break;
                }
                self.set(x, screen_row, cell.ch, cell.style);
            }
        }

        // 4. Cursor position in cell coordinates.
        if view.wrap {
            let x = self.gutter + cursor_col_in_row;
            self.cursor = (
                x.min(self.width.saturating_sub(1)),
                cursor_row - self.scroll,
            );
        } else {
            let x = self.gutter + cursor_col_in_row.saturating_sub(self.hscroll);
            self.cursor = (
                x.min(self.width.saturating_sub(1)),
                cursor_row - self.scroll,
            );
        }
        self.cursor_visible = true;

        // 5. Status and shortcut lines.
        let status_row = self.height.saturating_sub(2);
        let hint_row = self.height.saturating_sub(1);
        for (x, ch) in status.chars().take(self.width).enumerate() {
            self.set(x, status_row, ch, Style::Accent);
        }
        for (x, ch) in hint.chars().take(self.width).enumerate() {
            self.set(x, hint_row, ch, Style::Dim);
        }
    }

    /// Overlay a full-screen help page (no cursor).
    pub fn render_help(&mut self, title: &str, lines: &[&str]) {
        for cell in &mut self.cells {
            *cell = Cell::default();
        }
        self.cursor_visible = false;
        let mut y = 0;
        for (x, ch) in title.chars().take(self.width).enumerate() {
            self.set(x, y, ch, Style::Accent);
        }
        y += 1;
        for line in lines {
            if y >= self.height {
                break;
            }
            for (x, ch) in line.chars().take(self.width).enumerate() {
                self.set(x, y, ch, Style::Text);
            }
            y += 1;
        }
        if y < self.height {
            for (x, ch) in "Esc schliesst die Hilfe"
                .chars()
                .take(self.width)
                .enumerate()
            {
                self.set(x, y, ch, Style::Dim);
            }
        }
    }

    /// Put the cursor at an explicit cell (prompt / menu mode).
    pub fn place_cursor(&mut self, x: usize, y: usize) {
        self.cursor = (
            x.min(self.width.saturating_sub(1)),
            y.min(self.height.saturating_sub(1)),
        );
        self.cursor_visible = true;
    }

    /// Hide the cursor (drawing only).
    pub fn hide_cursor(&mut self) {
        self.cursor_visible = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(text: &str) -> Document {
        Document::from_text(text)
    }

    #[test]
    fn short_lines_and_status_are_rendered() {
        let mut screen = Screen::new();
        screen.resize(20, 6);
        let d = doc("hello\nworld");
        screen.render(&d, View::default(), "status", "hint");
        assert_eq!(screen.text_at(0).trim_end(), "hello");
        assert_eq!(screen.text_at(1).trim_end(), "world");
        assert_eq!(screen.text_at(4).trim_end(), "status");
        assert_eq!(screen.text_at(5).trim_end(), "hint");
        assert_eq!(screen.cursor, (0, 0));
    }

    #[test]
    fn line_numbers_use_a_gutter() {
        let mut screen = Screen::new();
        screen.resize(20, 6);
        let d = doc("a\nb\nc");
        let view = View {
            numbers: true,
            ..View::default()
        };
        screen.render(&d, view, "", "");
        assert_eq!(screen.text_at(0), "1 a                 ");
        assert_eq!(screen.text_at(1), "2 b                 ");
        assert_eq!(screen.text_at(2), "3 c                 ");
    }

    #[test]
    fn long_lines_soft_wrap() {
        let mut screen = Screen::new();
        screen.resize(10, 8);
        let mut d = doc("abcdefghijklmnopqrstuvwxyz");
        d.set_cursor(0, 26);
        screen.render(&d, View::default(), "", "");
        assert_eq!(screen.text_at(0).trim_end(), "abcdefghij");
        assert_eq!(screen.text_at(1).trim_end(), "klmnopqrst");
        assert_eq!(screen.text_at(2).trim_end(), "uvwxyz");
        assert_eq!(screen.total_rows, 3);
        assert_eq!(screen.cursor, (6, 2));
        assert!(screen.cursor_visible);
    }

    #[test]
    fn without_wrap_the_view_scrolls_horizontally() {
        let mut screen = Screen::new();
        screen.resize(10, 8);
        let mut d = doc("abcdefghijklmnopqrstuvwxyz");
        d.set_cursor(0, 26);
        let view = View {
            wrap: false,
            ..View::default()
        };
        screen.render(&d, view, "", "");
        assert!(screen.hscroll > 0);
        assert_eq!(screen.cursor.0, 9);
        assert_eq!(screen.text_at(0).trim_end(), "rstuvwxyz");
    }

    #[test]
    fn many_lines_scroll_to_keep_the_cursor_visible() {
        let mut screen = Screen::new();
        screen.resize(20, 6);
        let text: String = (0..30).map(|i| format!("line {i}\n")).collect::<String>();
        let mut d = doc(&text);
        d.set_cursor(20, 0);
        screen.render(&d, View::default(), "", "");
        assert!(screen.scroll > 0);
        let status_row = 3;
        let _ = status_row;
        assert_eq!(screen.cursor.1, 3);
    }

    #[test]
    fn tabs_expand_to_tab_stops() {
        let mut screen = Screen::new();
        screen.resize(20, 5);
        let d = doc("\tx");
        screen.render(&d, View::default(), "", "");
        assert_eq!(screen.text_at(0).trim_end(), "        x");
    }

    #[test]
    fn help_overlay_fills_the_screen() {
        let mut screen = Screen::new();
        screen.resize(30, 6);
        let d = doc("abc");
        screen.render(&d, View::default(), "", "");
        screen.render_help(
            "rkos Editor - Hilfe",
            &["Ctrl+O  Speichern", "Ctrl+X  Beenden"],
        );
        assert_eq!(screen.text_at(0).trim_end(), "rkos Editor - Hilfe");
        assert_eq!(screen.text_at(1).trim_end(), "Ctrl+O  Speichern");
        assert!(!screen.cursor_visible);
    }

    #[test]
    fn empty_document_has_one_row() {
        let mut screen = Screen::new();
        screen.resize(20, 5);
        let d = doc("");
        screen.render(&d, View::default(), "", "");
        assert_eq!(screen.total_rows, 1);
        assert_eq!(screen.cursor, (0, 0));
    }

    #[test]
    fn place_cursor_clamps_to_the_grid() {
        let mut screen = Screen::new();
        screen.resize(10, 4);
        screen.place_cursor(99, 99);
        assert_eq!(screen.cursor, (9, 3));
    }
}
