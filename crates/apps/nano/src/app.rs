//! The nano-like editor application.
//!
//! This is the UI/integration half of the port: NanoRust's editing model
//! (`doc`) and its nano key bindings (`keymap`) are reused, while everything
//! terminal-specific is replaced:
//!
//! * rendering goes into a [`Screen`] cell grid painted through `rkos-gfx`,
//! * input arrives as [`rkos_terminal::Key`],
//! * files are read/written through [`FileIo`] (kernel mount table /
//!   initramfs), never `std::fs`.
//!
//! Because the current keyboard backend only forwards a few control chords,
//! every command is also reachable through an Esc menu (see `docs/APPS.md`).
use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};

use rkos_de::app::{App, Canvas, KeyOutcome, Rect};
use rkos_de::theme::Palette;
use rkos_gfx::Framebuffer;
use rkos_terminal::Key;

use crate::doc::Document;
use crate::fileio::{FileIo, NanoIo};
use crate::keymap::{action_for, nano_key_from, Action, NanoKey};
use crate::screen::{Screen, Style, View};

/// Largest file the editor accepts (fits comfortably in the 768 KiB arena).
pub const MAX_FILE_SIZE: usize = 256 * 1024;

/// Magic of the kernel's ABI-v2 mount payload (`RKOSMNT1`).
const MOUNT_PAYLOAD_MAGIC: u64 = 0x524B_4F53_4D4E_5431;

/// Inner padding in pixels.
const PAD: i32 = 8;
/// Character cell size of the 8x16 font.
const CELL_W: i32 = 8;
const CELL_H: i32 = 16;

const MENU_ENTRIES: [&str; 11] = [
    "Speichern",
    "Speichern unter",
    "Oeffnen",
    "Suchen",
    "Ersetzen",
    "Hilfe",
    "Zeilenumbruch umschalten",
    "Zeilennummern umschalten",
    "Auto-Einrueckung umschalten",
    "Ansicht (read-only) umschalten",
    "Beenden",
];

const HELP_LINES: [&str; 18] = [
    "Strg+O   Speichern (nano: Write Out)",
    "Strg+X   Beenden",
    "Strg+W   Suchen (naechster Treffer)",
    "Strg+\\   Ersetzen (alle Treffer)",
    "Strg+K   Zeile ausschneiden",
    "Strg+U   Einfuegen",
    "Alt+U    Rueckgaengig",
    "Alt+E    Wiederholen",
    "Strg+G   Hilfe",
    "Alt+W    Zeilenumbruch an/aus",
    "Alt+N    Zeilennummern an/aus",
    "Alt+I    Auto-Einrueckung an/aus",
    "Strg+A/E Zeilenanfang/-ende",
    "Strg+Y/V Bild hoch/runter",
    "Esc      Menue / abbrechen",
    "",
    "Hinweis: Das Tastatur-Backend liefert derzeit nur wenige Strg-Kombis;",
    "alle Befehle sind deshalb auch ueber das Esc-Menue erreichbar.",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PromptKind {
    SaveAs,
    Open,
    Search,
    ReplaceFind,
    ReplaceWith,
    ConfirmQuit,
}

impl PromptKind {
    fn label(self) -> &'static str {
        match self {
            PromptKind::SaveAs => "Datei: ",
            PromptKind::Open => "Oeffnen: ",
            PromptKind::Search => "Suchen: ",
            PromptKind::ReplaceFind => "Ersetzen (suchen): ",
            PromptKind::ReplaceWith => "Ersetzen durch: ",
            PromptKind::ConfirmQuit => "Nicht gespeichert. Beenden? (j/n): ",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Normal,
    Menu,
    Help,
    Prompt(PromptKind),
}

/// The editor app.
pub struct NanoApp {
    doc: Document,
    io: Option<Box<dyn FileIo>>,
    view: View,
    screen: Screen,
    mode: Mode,
    input: String,
    menu: usize,
    status: String,
    warn: bool,
    search: String,
    title: String,
}

impl Default for NanoApp {
    fn default() -> Self {
        Self::new()
    }
}

impl NanoApp {
    /// Editor without a filesystem; it becomes usable once the kernel calls
    /// [`App::set_data`] with the mount payload.
    pub fn new() -> Self {
        Self {
            doc: Document::new(),
            io: None,
            view: View::default(),
            screen: Screen::new(),
            mode: Mode::Normal,
            input: String::new(),
            menu: 0,
            status: String::from("Kein Dateisystem - Esc-Menue, dann Oeffnen/Speichern"),
            warn: true,
            search: String::new(),
            title: String::from("Editor"),
        }
    }

    /// Editor over a custom file backend (host tests, kernel fallback).
    pub fn with_io(io: Box<dyn FileIo>) -> Self {
        let mut app = Self::new();
        app.io = Some(io);
        app.status = String::from("Bereit - Esc fuer das Menue");
        app.warn = false;
        app
    }

    /// Editor over the kernel mount table.
    pub fn with_mounts(mounts: &'static [rkos_terminal::mount::Mount]) -> Self {
        Self::with_io(Box::new(NanoIo::with_mounts(mounts)))
    }

    pub fn document(&self) -> &Document {
        &self.doc
    }

    pub fn view(&self) -> View {
        self.view
    }

    /// Set the cell grid size without a framebuffer (host tests).
    pub fn set_viewport(&mut self, cols: usize, rows: usize) {
        self.screen.resize(cols, rows);
    }

    pub fn status(&self) -> (&str, bool) {
        (&self.status, self.warn)
    }

    pub fn is_help_open(&self) -> bool {
        self.mode == Mode::Help
    }

    fn set_status(&mut self, text: impl Into<String>, warn: bool) {
        self.status = text.into();
        self.warn = warn;
    }

    fn update_title(&mut self) {
        let name = self.doc.path().unwrap_or("Neue Datei");
        let marker = if self.doc.modified() { "*" } else { "" };
        self.title = format!("Editor - {name}{marker}");
    }

    // ------------------------------------------------------------------
    // Actions
    // ------------------------------------------------------------------

    pub fn apply_action(&mut self, action: Action) -> KeyOutcome {
        if self.view.read_only && is_edit_action(action) {
            self.set_status("Ansicht (read-only) - Bearbeiten gesperrt", true);
            return KeyOutcome::Handled;
        }
        match action {
            Action::Insert(ch) => self.doc.insert_char(ch),
            Action::Enter => self.doc.enter(),
            Action::Backspace => self.doc.backspace(),
            Action::Delete => self.doc.delete(),
            Action::Left => self.doc.move_left(),
            Action::Right => self.doc.move_right(),
            Action::Up => self.doc.move_up(),
            Action::Down => self.doc.move_down(),
            Action::Home => self.doc.move_home(),
            Action::End => self.doc.move_end(),
            Action::PageUp => {
                let rows = self.screen.text_height().max(1);
                self.doc.page_up(rows);
            }
            Action::PageDown => {
                let rows = self.screen.text_height().max(1);
                self.doc.page_down(rows);
            }
            Action::Save => {
                self.save();
            }
            Action::SaveAs => self.open_prompt(PromptKind::SaveAs),
            Action::Open => self.open_prompt(PromptKind::Open),
            Action::Search => self.open_prompt(PromptKind::Search),
            Action::SearchNext => self.search_next(),
            Action::Replace => self.open_prompt(PromptKind::ReplaceFind),
            Action::Cut => self.doc.cut_line(),
            Action::Paste => self.doc.paste(),
            Action::Undo => {
                if !self.doc.undo() {
                    self.set_status("Nichts rueckgaengig zu machen", true);
                }
            }
            Action::Redo => {
                if !self.doc.redo() {
                    self.set_status("Nichts zu wiederholen", true);
                }
            }
            Action::Help => self.mode = Mode::Help,
            Action::ToggleWrap => {
                self.view.wrap = !self.view.wrap;
                let status = if self.view.wrap {
                    "Zeilenumbruch an"
                } else {
                    "Zeilenumbruch aus"
                };
                self.set_status(status, false);
            }
            Action::ToggleNumbers => {
                self.view.numbers = !self.view.numbers;
                let status = if self.view.numbers {
                    "Zeilennummern an"
                } else {
                    "Zeilennummern aus"
                };
                self.set_status(status, false);
            }
            Action::ToggleAutoIndent => {
                self.view.auto_indent = !self.view.auto_indent;
                self.doc.set_auto_indent(self.view.auto_indent);
                let status = if self.view.auto_indent {
                    "Auto-Einrueckung an"
                } else {
                    "Auto-Einrueckung aus"
                };
                self.set_status(status, false);
            }
            Action::ToggleView => {
                self.view.read_only = !self.view.read_only;
                let status = if self.view.read_only {
                    "Ansicht: read-only"
                } else {
                    "Ansicht: bearbeitbar"
                };
                self.set_status(status, false);
            }
            Action::Quit => return self.request_quit(),
            Action::Cancel => self.mode = Mode::Menu,
            Action::New => {
                if self.doc.modified() {
                    self.set_status("Erst speichern oder verwerfen (Esc-Menue)", true);
                } else {
                    self.doc.reset("", None);
                    self.update_title();
                    self.set_status("Neue Datei", false);
                }
            }
        }
        self.update_title();
        KeyOutcome::Handled
    }

    fn request_quit(&mut self) -> KeyOutcome {
        if self.doc.modified() {
            self.input.clear();
            self.mode = Mode::Prompt(PromptKind::ConfirmQuit);
            self.set_status("Nicht gespeichert. Beenden? (j/n)", true);
            KeyOutcome::Handled
        } else {
            KeyOutcome::Close
        }
    }

    // ------------------------------------------------------------------
    // Prompts
    // ------------------------------------------------------------------

    fn open_prompt(&mut self, kind: PromptKind) {
        self.input.clear();
        match kind {
            PromptKind::SaveAs | PromptKind::Open => {
                if let Some(path) = self.doc.path() {
                    self.input.push_str(path);
                }
            }
            _ => {}
        }
        self.status = String::from(kind.label());
        self.warn = false;
        self.mode = Mode::Prompt(kind);
    }

    fn submit_prompt(&mut self) -> KeyOutcome {
        let Mode::Prompt(kind) = self.mode else {
            return KeyOutcome::Handled;
        };
        let input = self.input.trim().to_string();
        self.mode = Mode::Normal;
        match kind {
            PromptKind::SaveAs => {
                if input.is_empty() {
                    self.set_status("Dateiname fehlt", true);
                } else {
                    self.save_to(&input);
                }
            }
            PromptKind::Open => {
                if input.is_empty() {
                    self.set_status("Dateiname fehlt", true);
                } else {
                    self.open_path(&input);
                }
            }
            PromptKind::Search => {
                self.search = input;
                self.search_next();
            }
            PromptKind::ReplaceFind => {
                if input.is_empty() {
                    self.set_status("Suchbegriff fehlt", true);
                } else {
                    self.search = input;
                    self.input.clear();
                    self.mode = Mode::Prompt(PromptKind::ReplaceWith);
                }
            }
            PromptKind::ReplaceWith => {
                let count = self.doc.replace_all(&self.search.clone(), &input);
                if count == 0 {
                    self.set_status("Nichts ersetzt", true);
                } else {
                    self.set_status(format!("{count} Ersetzungen"), false);
                }
            }
            PromptKind::ConfirmQuit => {
                let yes = input.eq_ignore_ascii_case("j") || input.eq_ignore_ascii_case("ja");
                if yes {
                    return KeyOutcome::Close;
                }
                self.set_status("Weiter bearbeiten", false);
            }
        }
        KeyOutcome::Handled
    }

    fn cancel_prompt(&mut self) {
        self.mode = Mode::Normal;
        self.input.clear();
        self.set_status("Abgebrochen", false);
    }

    // ------------------------------------------------------------------
    // File operations
    // ------------------------------------------------------------------

    fn save(&mut self) {
        let Some(path) = self.doc.path().map(String::from) else {
            self.open_prompt(PromptKind::SaveAs);
            return;
        };
        self.save_to(&path);
    }

    fn save_to(&mut self, path: &str) {
        let Some(io) = self.io.as_ref() else {
            self.set_status("Kein Dateisystem verfuegbar", true);
            return;
        };
        if self.doc.byte_len() > MAX_FILE_SIZE {
            self.set_status(
                format!(
                    "Datei zu gross ({} KiB, max {} KiB)",
                    self.doc.byte_len() / 1024,
                    MAX_FILE_SIZE / 1024
                ),
                true,
            );
            return;
        }
        match io.write(path, &self.doc.to_bytes()) {
            Ok(()) => {
                self.doc.set_path(Some(String::from(path)));
                self.doc.mark_clean();
                self.set_status(format!("Gespeichert: {path}"), false);
            }
            Err(message) => self.set_status(format!("Speichern fehlgeschlagen: {message}"), true),
        }
    }

    fn open_path(&mut self, path: &str) {
        let Some(io) = self.io.as_ref() else {
            self.set_status("Kein Dateisystem verfuegbar", true);
            return;
        };
        match io.read(path) {
            Ok(bytes) => {
                if bytes.len() > MAX_FILE_SIZE {
                    self.set_status(
                        format!(
                            "Datei zu gross ({} KiB, max {} KiB)",
                            bytes.len() / 1024,
                            MAX_FILE_SIZE / 1024
                        ),
                        true,
                    );
                    return;
                }
                match core::str::from_utf8(&bytes) {
                    Ok(text) => {
                        self.doc.reset(text, Some(String::from(path)));
                        self.update_title();
                        self.set_status(format!("Geoeffnet: {path}"), false);
                    }
                    Err(_) => self.set_status("Keine UTF-8-Textdatei", true),
                }
            }
            Err(message) => self.set_status(format!("Oeffnen fehlgeschlagen: {message}"), true),
        }
    }

    fn search_next(&mut self) {
        if self.search.is_empty() {
            self.open_prompt(PromptKind::Search);
            return;
        }
        match self.doc.find_next(&self.search.clone(), false) {
            Some((row, col)) => {
                self.doc.set_cursor(row, col);
                self.set_status(format!("Gefunden: {}", self.search.clone()), false);
            }
            None => self.set_status("Nicht gefunden", true),
        }
    }

    // ------------------------------------------------------------------
    // Input
    // ------------------------------------------------------------------

    /// Handle one converted key (public for host tests and keymap changes).
    pub fn handle_nano(&mut self, key: NanoKey) -> KeyOutcome {
        if self.mode == Mode::Help {
            self.mode = Mode::Normal;
            return KeyOutcome::Handled;
        }
        if self.mode == Mode::Menu {
            return self.handle_menu_key(key);
        }
        if matches!(self.mode, Mode::Prompt(_)) {
            return self.handle_prompt_key(key);
        }
        // A status message is transient: the next normal key clears it.
        self.status.clear();
        self.warn = false;
        match action_for(key) {
            Some(action) => self.apply_action(action),
            None => KeyOutcome::Handled,
        }
    }

    fn handle_prompt_key(&mut self, key: NanoKey) -> KeyOutcome {
        match key {
            NanoKey::Escape => {
                self.cancel_prompt();
                KeyOutcome::Handled
            }
            NanoKey::Enter => self.submit_prompt(),
            NanoKey::Backspace => {
                self.input.pop();
                KeyOutcome::Handled
            }
            NanoKey::Char(ch) => {
                if !ch.is_control() && self.input.chars().count() < 200 {
                    self.input.push(ch);
                }
                KeyOutcome::Handled
            }
            _ => KeyOutcome::Handled,
        }
    }

    fn handle_menu_key(&mut self, key: NanoKey) -> KeyOutcome {
        match key {
            NanoKey::Escape | NanoKey::Ctrl('g') => {
                self.mode = Mode::Normal;
                KeyOutcome::Handled
            }
            NanoKey::Up => {
                self.menu = self.menu.saturating_sub(1);
                KeyOutcome::Handled
            }
            NanoKey::Down => {
                self.menu = (self.menu + 1).min(MENU_ENTRIES.len() - 1);
                KeyOutcome::Handled
            }
            NanoKey::Enter => {
                self.mode = Mode::Normal;
                self.menu_action(self.menu)
            }
            NanoKey::Char(ch) => {
                if let Some(index) = ch.to_digit(10) {
                    let index = index as usize;
                    if index < MENU_ENTRIES.len() {
                        self.menu = index;
                    }
                }
                KeyOutcome::Handled
            }
            _ => KeyOutcome::Handled,
        }
    }

    fn menu_action(&mut self, index: usize) -> KeyOutcome {
        match index {
            0 => {
                self.save();
                KeyOutcome::Handled
            }
            1 => {
                self.open_prompt(PromptKind::SaveAs);
                KeyOutcome::Handled
            }
            2 => {
                self.open_prompt(PromptKind::Open);
                KeyOutcome::Handled
            }
            3 => {
                self.open_prompt(PromptKind::Search);
                KeyOutcome::Handled
            }
            4 => {
                self.open_prompt(PromptKind::ReplaceFind);
                KeyOutcome::Handled
            }
            5 => {
                self.mode = Mode::Help;
                KeyOutcome::Handled
            }
            6 => self.apply_action(Action::ToggleWrap),
            7 => self.apply_action(Action::ToggleNumbers),
            8 => self.apply_action(Action::ToggleAutoIndent),
            9 => self.apply_action(Action::ToggleView),
            _ => self.request_quit(),
        }
    }

    // ------------------------------------------------------------------
    // Rendering
    // ------------------------------------------------------------------

    fn render(&mut self, rect: Rect) {
        let width = rect.w - 2 * PAD;
        let height = rect.h - 2 * PAD;
        if width <= 0 || height <= 0 {
            return;
        }
        let cols = (width / CELL_W).max(4) as usize;
        let rows = (height / CELL_H).max(3) as usize;
        if self.screen.width != cols || self.screen.height != rows {
            self.screen.resize(cols, rows);
        }
        match self.mode {
            Mode::Help => self.screen.render_help("rkos Editor - Hilfe", &HELP_LINES),
            mode => {
                let status = self.status_line();
                let hint = self.hint_line();
                self.screen.render(&self.doc, self.view, &status, &hint);
                if let Mode::Prompt(kind) = mode {
                    let label = kind.label();
                    let x = label.chars().count() + self.input.chars().count();
                    let y = self.screen.height.saturating_sub(2);
                    self.screen.place_cursor(x, y);
                }
            }
        }
    }

    fn status_line(&self) -> String {
        let left = if let Mode::Prompt(kind) = self.mode {
            format!("{}{}", kind.label(), self.input)
        } else if self.mode == Mode::Menu {
            String::from("Menue: Pfeile/Enter, Esc bricht ab")
        } else if !self.status.is_empty() {
            format!(" {}", self.status)
        } else {
            let name = self.doc.path().unwrap_or("Neue Datei");
            let marker = if self.doc.modified() { "*" } else { "" };
            format!(" {name}{marker}")
        };
        let cursor = self.doc.cursor();
        let position = format!(
            "Zeile {}/{} Spalte {} ",
            cursor.row + 1,
            self.doc.line_count(),
            cursor.col + 1
        );
        let width = self.screen.width;
        let used = left.chars().count();
        if used + position.chars().count() >= width {
            return left;
        }
        let padding = width - used - position.chars().count();
        format!("{left}{}{position}", " ".repeat(padding))
    }

    fn hint_line(&self) -> String {
        if self.mode == Mode::Prompt(PromptKind::ConfirmQuit) {
            return String::from(
                " j/ja = verwerfen und beenden, n = weiter bearbeiten, Esc = abbrechen",
            );
        }
        let text = if self.mode == Mode::Menu {
            " Esc = zurueck   Pfeile = auswaehlen   Enter = ausfuehren   Ziffer = direkt springen"
        } else if self.view.read_only {
            " READ-ONLY - Esc Menue | Pfeile bewegen | Alt+V wieder bearbeitbar"
        } else {
            " Esc Menue | Speichern/Oeffnen/Suchen | Pfeile, Home/End, PgUp/PgDn | Tippen = einfuegen"
        };
        String::from(text)
    }

    fn paint(&self, canvas: &mut Canvas<'_>, palette: &Palette) {
        canvas.clear(palette.window);
        for y in 0..self.screen.height {
            for x in 0..self.screen.width {
                let cell = self.screen.cell(x, y);
                let color = match cell.style {
                    Style::Text => palette.text,
                    Style::Dim => palette.text_dim,
                    Style::Accent => palette.accent,
                    Style::Warn => palette.warn,
                };
                let px = PAD + x as i32 * CELL_W;
                let py = PAD + y as i32 * CELL_H;
                let mut buf = [0u8; 4];
                let text = cell.ch.encode_utf8(&mut buf);
                canvas.text(px, py, text, color);
            }
        }
        if self.mode == Mode::Menu {
            self.paint_menu(canvas, palette);
        }
        if self.screen.cursor_visible {
            let (x, y) = self.screen.cursor;
            let px = PAD + x as i32 * CELL_W;
            let py = PAD + y as i32 * CELL_H;
            canvas.fill(px, py, CELL_W, CELL_H, palette.accent);
            let cell = self.screen.cell(x, y);
            let mut buf = [0u8; 4];
            let text = cell.ch.encode_utf8(&mut buf);
            canvas.text(px, py, text, palette.window);
        }
    }

    fn paint_menu(&self, canvas: &mut Canvas<'_>, palette: &Palette) {
        let width = 48 * CELL_W + 16;
        let height = (MENU_ENTRIES.len() as i32 + 2) * CELL_H + 12;
        let x = ((canvas.width() - width) / 2).max(0);
        let y = ((canvas.height() - height) / 2).max(0);
        canvas.fill(x, y, width, height, palette.window_focused);
        canvas.border(x, y, width, height, palette.accent);
        canvas.text(x + 8, y + 6, "Editor-Menue", palette.accent);
        for (index, entry) in MENU_ENTRIES.iter().enumerate() {
            let row_y = y + 6 + (index as i32 + 1) * CELL_H;
            if index == self.menu {
                canvas.fill(x + 4, row_y - 2, width - 8, CELL_H, palette.accent);
                canvas.text(x + 12, row_y, entry, palette.window);
            } else {
                canvas.text(x + 12, row_y, entry, palette.text);
            }
        }
    }
}

/// Actions that modify the document (blocked in read-only view mode).
fn is_edit_action(action: Action) -> bool {
    matches!(
        action,
        Action::Insert(_)
            | Action::Enter
            | Action::Backspace
            | Action::Delete
            | Action::Cut
            | Action::Paste
            | Action::Undo
            | Action::Redo
            | Action::Replace
    )
}

impl App for NanoApp {
    fn title(&self) -> &str {
        &self.title
    }

    fn preferred_size(&self) -> (i32, i32) {
        (820, 520)
    }

    fn draw(&mut self, fb: &mut Framebuffer, rect: Rect, palette: &Palette) {
        self.render(rect);
        let mut canvas = Canvas::new(fb, rect);
        self.paint(&mut canvas, palette);
    }

    fn key(&mut self, key: Key) -> KeyOutcome {
        let outcome = self.handle_nano(nano_key_from(key));
        if outcome != KeyOutcome::Close {
            self.update_title();
        }
        outcome
    }

    fn resize(&mut self, _width: i32, _height: i32) {}

    fn set_data(&mut self, data: &[u8]) {
        // ABI v2 mount payload: magic, initramfs ptr/len, mount table ptr/len.
        if data.len() == 40
            && u64::from_le_bytes(data[0..8].try_into().unwrap()) == MOUNT_PAYLOAD_MAGIC
        {
            let init_base = u64::from_le_bytes(data[8..16].try_into().unwrap());
            let init_size = u64::from_le_bytes(data[16..24].try_into().unwrap());
            let mounts_ptr = u64::from_le_bytes(data[24..32].try_into().unwrap());
            let mounts_len = u64::from_le_bytes(data[32..40].try_into().unwrap()) as usize;
            let mut io = NanoIo::empty();
            if mounts_ptr != 0 && mounts_len > 0 && mounts_len <= 32 {
                // SAFETY: the kernel's mount table is a `'static` array; the
                // `Mount` layout is shared through `rkos_terminal`.
                io.mounts = unsafe {
                    core::slice::from_raw_parts(
                        mounts_ptr as *const rkos_terminal::mount::Mount,
                        mounts_len,
                    )
                };
            }
            if init_base != 0 && init_size > 0 {
                // SAFETY: the kernel's initramfs allocation lives for the
                // whole boot and is immutable.
                if let Some(fs) =
                    unsafe { rkos_initramfs::InitRamFs::from_raw(init_base, init_size as usize) }
                {
                    let view: &'static crate::fileio::InitRamFsView =
                        Box::leak(Box::new(crate::fileio::InitRamFsView::new(fs)));
                    io.initramfs = Some(view);
                }
            }
            if io.available() {
                self.set_status("Dateisystem bereit - Esc fuer das Menue", false);
                self.io = Some(Box::new(io));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fileio::MemoryIo;
    use std::rc::Rc;

    struct SharedIo(Rc<MemoryIo>);

    impl FileIo for SharedIo {
        fn read(&self, path: &str) -> Result<Vec<u8>, String> {
            self.0.read(path)
        }

        fn write(&self, path: &str, data: &[u8]) -> Result<(), String> {
            self.0.write(path, data)
        }
    }

    fn app_with(content: &[u8]) -> (NanoApp, Rc<MemoryIo>) {
        let io = Rc::new(MemoryIo::with_file("/disk/note.txt", content));
        let app = NanoApp::with_io(Box::new(SharedIo(io.clone())));
        (app, io)
    }

    fn type_keys(app: &mut NanoApp, text: &str) {
        for ch in text.chars() {
            app.handle_nano(NanoKey::Char(ch));
        }
    }

    fn submit(app: &mut NanoApp) {
        app.handle_nano(NanoKey::Enter);
    }

    #[test]
    fn open_edit_save_roundtrip_via_prompts() {
        let (mut app, io) = app_with(b"hallo welt\n");

        // Open through the menu (index 2) and type the path.
        app.handle_nano(NanoKey::Escape);
        app.handle_nano(NanoKey::Down);
        app.handle_nano(NanoKey::Down);
        app.handle_nano(NanoKey::Enter);
        type_keys(&mut app, "/disk/note.txt");
        submit(&mut app);
        assert_eq!(app.document().path(), Some("/disk/note.txt"));

        // Append a line and save with Ctrl+O.
        app.handle_nano(NanoKey::Ctrl('e'));
        type_keys(&mut app, "\nzweite zeile");
        app.handle_nano(NanoKey::Ctrl('o'));
        assert_eq!(
            String::from_utf8(io.content("/disk/note.txt").unwrap()).unwrap(),
            "hallo welt\nzweite zeile\n"
        );
        assert!(!app.document().modified());
    }

    #[test]
    fn save_as_prompt_is_used_for_new_documents() {
        let (mut app, io) = app_with(b"");
        type_keys(&mut app, "neu");
        app.handle_nano(NanoKey::Ctrl('o'));
        assert!(app.status().0.contains("Datei:"));
        type_keys(&mut app, "/disk/new.txt");
        submit(&mut app);
        assert_eq!(io.content("/disk/new.txt").unwrap(), b"neu");
    }

    #[test]
    fn search_and_replace_via_prompts() {
        let (mut app, _io) = app_with(b"eins zwei eins\n");
        app.handle_nano(NanoKey::Ctrl('r'));
        type_keys(&mut app, "/disk/note.txt");
        submit(&mut app);

        app.handle_nano(NanoKey::Ctrl('w'));
        type_keys(&mut app, "eins");
        submit(&mut app);
        assert!(app.status().0.contains("Gefunden"));

        app.handle_nano(NanoKey::Ctrl('\\'));
        type_keys(&mut app, "eins");
        submit(&mut app);
        type_keys(&mut app, "drei");
        submit(&mut app);
        assert_eq!(app.document().to_text(), "drei zwei drei\n");
    }

    #[test]
    fn undo_and_redo_work_through_actions() {
        let (mut app, _io) = app_with(b"");
        type_keys(&mut app, "abc");
        app.handle_nano(NanoKey::Alt('u'));
        assert_eq!(app.document().to_text(), "ab");
        app.handle_nano(NanoKey::Alt('e'));
        assert_eq!(app.document().to_text(), "abc");
    }

    #[test]
    fn read_only_view_blocks_typing() {
        let (mut app, _io) = app_with(b"abc");
        app.apply_action(Action::ToggleView);
        type_keys(&mut app, "x");
        assert_eq!(app.document().to_text(), "");
        assert!(app.status().0.contains("read-only"));
    }

    #[test]
    fn quit_asks_before_discarding_changes() {
        let (mut app, _io) = app_with(b"");
        type_keys(&mut app, "x");
        assert_eq!(app.handle_nano(NanoKey::Ctrl('x')), KeyOutcome::Handled);
        assert!(app.status().0.contains("Beenden?"));
        type_keys(&mut app, "n");
        submit(&mut app);
        assert!(!app.is_help_open());

        let (mut app, _io) = app_with(b"");
        type_keys(&mut app, "x");
        app.handle_nano(NanoKey::Ctrl('x'));
        type_keys(&mut app, "j");
        assert_eq!(app.handle_nano(NanoKey::Enter), KeyOutcome::Close);
    }

    #[test]
    fn help_opens_and_closes_with_any_key() {
        let (mut app, _io) = app_with(b"");
        app.handle_nano(NanoKey::Ctrl('g'));
        assert!(app.is_help_open());
        app.handle_nano(NanoKey::Char('x'));
        assert!(!app.is_help_open());
    }

    #[test]
    fn menu_navigation_and_wrap_toggle() {
        let (mut app, _io) = app_with(b"");
        app.handle_nano(NanoKey::Escape);
        for _ in 0..6 {
            app.handle_nano(NanoKey::Down);
        }
        app.handle_nano(NanoKey::Enter);
        assert!(!app.view().wrap);
        assert!(app.status().0.contains("Zeilenumbruch aus"));
    }

    #[test]
    fn page_keys_move_the_cursor_by_one_screen_page() {
        let content: String = (0..60).map(|i| format!("zeile{i:02}\n")).collect();
        let (mut app, _io) = app_with(content.as_bytes());
        app.set_viewport(40, 12); // 10 text rows
        app.handle_nano(NanoKey::Ctrl('r'));
        type_keys(&mut app, "/disk/note.txt");
        submit(&mut app);
        assert_eq!(app.document().cursor().row, 0);

        app.handle_nano(NanoKey::PageDown);
        assert_eq!(app.document().cursor().row, 10);
        app.handle_nano(NanoKey::PageDown);
        assert_eq!(app.document().cursor().row, 20);
        app.handle_nano(NanoKey::PageUp);
        assert_eq!(app.document().cursor().row, 10);
    }

    #[test]
    fn no_filesystem_reports_cleanly() {
        let mut app = NanoApp::new();
        app.handle_nano(NanoKey::Ctrl('o'));
        type_keys(&mut app, "/disk/x");
        submit(&mut app);
        assert!(app.status().0.contains("Kein Dateisystem"));
    }

    #[test]
    fn oversized_file_is_rejected() {
        let io = Rc::new(MemoryIo::with_file(
            "/disk/big.txt",
            &alloc::vec![b'a'; MAX_FILE_SIZE + 1],
        ));
        let mut app = NanoApp::with_io(Box::new(SharedIo(io)));
        app.handle_nano(NanoKey::Ctrl('r'));
        type_keys(&mut app, "/disk/big.txt");
        submit(&mut app);
        assert!(app.status().0.contains("zu gross"));
    }
}
