//! Files app: browse the in-memory RAMFS, show sizes and read text files.
//!
//! The list always starts with `..`; directories are sorted first and shown
//! with a trailing `/`. Enter descends into a directory or opens a file
//! preview (at most 20 rows on screen, scrollable with the arrow keys). Esc
//! leaves the preview.
#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use rkos_gfx::Framebuffer;
use rkos_terminal::{Key, RamFs};

use rkos_de::app::{App, Canvas, KeyOutcome, Rect};
use rkos_de::theme::Palette;

/// One row in the file list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Base name (no slashes). `..` is the synthetic parent entry.
    pub name: String,
    /// Whether the entry is a directory.
    pub is_dir: bool,
    /// File size in bytes (zero for directories).
    pub size: u64,
}

/// Maximum number of rows of a file shown at once.
pub const MAX_VIEW_ROWS: usize = 20;
/// Safety cap for stored lines of a huge file.
const MAX_STORED_LINES: usize = 512;
/// Inner padding of the client area.
const PAD: i32 = 8;
/// Height of one list row in pixels.
const ROW_H: i32 = 16;

struct Viewer {
    path: String,
    lines: Vec<String>,
    scroll: usize,
}

/// RAMFS browser app.
pub struct FilesApp {
    fs: RamFs,
    cwd: String,
    entries: Vec<Entry>,
    selected: usize,
    offset: usize,
    viewer: Option<Viewer>,
}

impl FilesApp {
    /// Browse a freshly created RAMFS.
    pub fn new() -> Self {
        Self::with_fs(RamFs::new())
    }

    /// Browse an existing RAMFS (e.g. one shared with the shell).
    pub fn with_fs(fs: RamFs) -> Self {
        let mut app = Self {
            fs,
            cwd: String::from("/"),
            entries: Vec::new(),
            selected: 0,
            offset: 0,
            viewer: None,
        };
        app.refresh();
        app
    }

    /// Reload the directory listing from the filesystem.
    pub fn refresh(&mut self) {
        if !self.fs.is_dir(&self.cwd) {
            self.cwd = String::from("/");
        }
        self.entries.clear();
        self.entries.push(Entry {
            name: String::from(".."),
            is_dir: true,
            size: 0,
        });
        let mut listing = self.fs.list(&self.cwd);
        listing.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.cmp(&b.name)));
        for entry in listing {
            self.entries.push(Entry {
                name: entry.name,
                is_dir: entry.is_dir,
                size: entry.size,
            });
        }
        if self.entries.is_empty() {
            self.selected = 0;
        } else {
            self.selected = self.selected.min(self.entries.len() - 1);
        }
        self.offset = self.offset.min(self.selected);
    }

    /// Current directory.
    pub fn cwd(&self) -> &str {
        &self.cwd
    }

    /// Current (synthetic `..` included) directory listing.
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Index of the highlighted row.
    pub fn selected(&self) -> usize {
        self.selected
    }

    /// Currently highlighted row.
    pub fn selected_entry(&self) -> Option<&Entry> {
        self.entries.get(self.selected)
    }

    /// Name of the highlighted row.
    pub fn selected_name(&self) -> Option<&str> {
        self.selected_entry().map(|entry| entry.name.as_str())
    }

    /// Path of the file currently shown in the preview.
    pub fn viewing(&self) -> Option<&str> {
        self.viewer.as_ref().map(|viewer| viewer.path.as_str())
    }

    /// Lines of the file currently shown in the preview.
    pub fn view_lines(&self) -> Option<&[String]> {
        self.viewer.as_ref().map(|viewer| viewer.lines.as_slice())
    }

    /// Scroll offset of the preview.
    pub fn view_scroll(&self) -> usize {
        self.viewer.as_ref().map_or(0, |viewer| viewer.scroll)
    }

    /// Borrow the filesystem (e.g. to seed files in tests).
    pub fn fs(&self) -> &RamFs {
        &self.fs
    }

    /// Mutate the filesystem; call [`Self::refresh`] afterwards.
    pub fn fs_mut(&mut self) -> &mut RamFs {
        &mut self.fs
    }

    fn child_path(&self, name: &str) -> String {
        if self.cwd == "/" {
            format!("/{name}")
        } else {
            format!("{}/{name}", self.cwd)
        }
    }

    fn parent_path(&self) -> String {
        if self.cwd == "/" {
            return String::from("/");
        }
        match self.cwd.rfind('/') {
            Some(0) | None => String::from("/"),
            Some(index) => String::from(&self.cwd[..index]),
        }
    }

    fn go_up(&mut self) {
        let parent = self.parent_path();
        if parent != self.cwd {
            self.cwd = parent;
            self.selected = 0;
            self.offset = 0;
            self.refresh();
        }
    }

    fn activate(&mut self) {
        if self.viewer.is_some() {
            return;
        }
        let entry = match self.entries.get(self.selected).cloned() {
            Some(entry) => entry,
            None => return,
        };
        if entry.name == ".." {
            self.go_up();
        } else if entry.is_dir {
            self.cwd = self.child_path(&entry.name);
            self.selected = 0;
            self.offset = 0;
            self.refresh();
        } else {
            let path = self.child_path(&entry.name);
            if let Some(content) = self.fs.read(&path) {
                self.viewer = Some(Viewer {
                    path,
                    lines: decode_lines(content),
                    scroll: 0,
                });
            }
        }
    }

    fn scroll(&mut self, delta: isize) {
        if let Some(viewer) = self.viewer.as_mut() {
            let max = viewer.lines.len().saturating_sub(1);
            viewer.scroll = if delta < 0 {
                viewer.scroll.saturating_sub(delta.unsigned_abs())
            } else {
                viewer.scroll.saturating_add(delta as usize).min(max)
            };
            return;
        }
        if delta < 0 {
            self.selected = self.selected.saturating_sub(delta.unsigned_abs());
        } else if self.selected + 1 < self.entries.len() {
            self.selected += 1;
        }
    }

    fn draw_list(&mut self, canvas: &mut Canvas<'_>, palette: &Palette) {
        let width = canvas.width();
        let height = canvas.height();
        canvas.text(PAD, PAD, "Dateien", palette.accent);
        canvas.text(PAD + 9 * 8, PAD, &self.cwd, palette.text);
        canvas.fill(PAD, PAD + 20, (width - 2 * PAD).max(0), 1, palette.border);

        let footer_h = 18;
        let row_y = PAD + 28;
        let available = height - row_y - footer_h - PAD;
        let visible = (available / ROW_H).max(0) as usize;

        if visible > 0 {
            if self.selected < self.offset {
                self.offset = self.selected;
            } else if self.selected >= self.offset + visible {
                self.offset = self.selected + 1 - visible;
            }
            let max_offset = self.entries.len().saturating_sub(visible);
            self.offset = self.offset.min(max_offset);
        }

        for row in 0..visible {
            let index = self.offset + row;
            let entry = match self.entries.get(index) {
                Some(entry) => entry,
                None => break,
            };
            let y = row_y + row as i32 * ROW_H;
            if index == self.selected {
                canvas.fill(
                    PAD - 2,
                    y - 1,
                    (width - 2 * PAD + 4).max(0),
                    ROW_H,
                    palette.titlebar_focused,
                );
            }
            let name = if entry.is_dir && entry.name != ".." {
                format!("{}/", entry.name)
            } else {
                entry.name.clone()
            };
            let color = if entry.is_dir {
                palette.accent
            } else {
                palette.text
            };
            canvas.text(PAD, y, &name, color);

            if width > 300 {
                let size = if entry.is_dir {
                    String::from("<DIR>")
                } else {
                    format!("{} B", entry.size)
                };
                let size_x = width - PAD - (size.chars().count() as i32) * 8;
                if size_x > PAD + 160 {
                    canvas.text(size_x, y, &size, palette.text_dim);
                }
            }
        }

        if height > row_y + footer_h {
            let footer = if width >= 500 {
                "Pfeile: waehlen  Enter: oeffnen  Esc: zurueck"
            } else {
                "Pfeile  Enter  Esc"
            };
            canvas.text(PAD, height - PAD - 16, footer, palette.text_dim);
        }
    }

    fn draw_viewer(&mut self, canvas: &mut Canvas<'_>, palette: &Palette) {
        let width = canvas.width();
        let height = canvas.height();
        let path = self
            .viewer
            .as_ref()
            .map(|viewer| viewer.path.clone())
            .unwrap_or_default();
        canvas.text(PAD, PAD, "Datei", palette.accent);
        canvas.text(PAD + 6 * 8, PAD, &path, palette.text_dim);
        canvas.fill(PAD, PAD + 20, (width - 2 * PAD).max(0), 1, palette.border);

        let footer_h = 18;
        let row_y = PAD + 28;
        let available = height - row_y - footer_h - PAD;
        let visible = ((available / ROW_H).max(0) as usize).min(MAX_VIEW_ROWS);

        let mut shown = 0;
        if let Some(viewer) = self.viewer.as_mut() {
            let max_scroll = viewer.lines.len().saturating_sub(visible.max(1));
            viewer.scroll = viewer.scroll.min(max_scroll);
            let scroll = viewer.scroll;
            for row in 0..visible {
                let line = match viewer.lines.get(scroll + row) {
                    Some(line) => line,
                    None => break,
                };
                let y = row_y + row as i32 * ROW_H;
                canvas.text(PAD, y, line, palette.text);
                shown += 1;
            }
        }

        if shown == 0 {
            canvas.text(PAD, row_y, "(leer)", palette.text_dim);
        }
        if height > row_y + footer_h {
            let footer = if width >= 500 {
                "Esc: zurueck  Pfeile: scrollen  (max. 20 Zeilen)"
            } else {
                "Esc zurueck  Pfeile scrollen"
            };
            canvas.text(PAD, height - PAD - 16, footer, palette.text_dim);
        }
    }
}

impl Default for FilesApp {
    fn default() -> Self {
        Self::new()
    }
}

/// Turn file bytes into printable ASCII lines (non-ASCII becomes `.`).
fn decode_lines(bytes: &[u8]) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for &byte in bytes {
        match byte {
            b'\n' => {
                if current.ends_with('\r') {
                    current.pop();
                }
                lines.push(core::mem::take(&mut current));
                if lines.len() >= MAX_STORED_LINES {
                    return lines;
                }
            }
            b'\r' => {}
            b'\t' => current.push_str("    "),
            0x20..=0x7e => current.push(byte as char),
            _ => current.push('.'),
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

impl App for FilesApp {
    fn title(&self) -> &str {
        "files"
    }

    fn preferred_size(&self) -> (i32, i32) {
        (560, 400)
    }

    fn draw(&mut self, fb: &mut Framebuffer, rect: Rect, palette: &Palette) {
        let mut canvas = Canvas::new(fb, rect);
        canvas.clear(palette.window);
        if canvas.width() <= 0 || canvas.height() <= 0 {
            return;
        }
        if self.viewer.is_some() {
            self.draw_viewer(&mut canvas, palette);
        } else {
            self.draw_list(&mut canvas, palette);
        }
    }

    fn key(&mut self, key: Key) -> KeyOutcome {
        match key {
            Key::Up => {
                self.scroll(-1);
                KeyOutcome::Handled
            }
            Key::Down => {
                self.scroll(1);
                KeyOutcome::Handled
            }
            Key::Enter => {
                self.activate();
                KeyOutcome::Handled
            }
            Key::Escape => {
                if self.viewer.take().is_some() {
                    KeyOutcome::Handled
                } else {
                    KeyOutcome::Ignored
                }
            }
            _ => KeyOutcome::Ignored,
        }
    }

    fn resize(&mut self, _width: i32, _height: i32) {}
}
