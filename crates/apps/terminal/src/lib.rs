//! Terminal application: a real `rkos_terminal` shell rendered into a text
//! grid.
//!
//! The app is deliberately non-blocking: it never calls `Session::run`, it
//! echoes keystrokes itself and calls [`Shell::execute_line`] once per Enter.
//! Shell output goes through a [`TextIo`] adapter that writes into a
//! character grid instead of a UART, so the window manager keeps running.
#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use rkos_gfx::Framebuffer;
use rkos_terminal::{Key, Shell, ShellContext, TextIo};

use rkos_de::app::{App, Canvas, KeyOutcome, Rect};
use rkos_de::theme::Palette;
use rkos_initramfs::InitRamFs;
use rkos_terminal::{Mount, ReadOnlyFs};

/// Number of character columns in the grid.
pub const GRID_COLS: usize = 100;
/// Number of character rows shown at once.
pub const GRID_ROWS: usize = 30;
/// Extra rows kept above the visible screen.
pub const SCROLLBACK: usize = 200;

/// Hard limit for stored rows (visible screen plus scrollback).
const MAX_LINES: usize = GRID_ROWS + SCROLLBACK;

/// Prompt drawn before every input line.
const PROMPT: &str = "rkos> ";

/// Inner padding of the client area in pixels.
const PAD: i32 = 6;

/// ANSI escape parser state.
#[derive(Clone, Copy, PartialEq, Eq)]
enum EscState {
    Normal,
    Escape,
    Csi,
}

/// Character grid with a cursor and a small ANSI interpreter.
///
/// The grid is plain ASCII (`char` per cell). It handles CR/LF/BS/TAB and the
/// control sequences emitted by the shell (`clear` sends `ESC[2J ESC[H`).
struct Grid {
    lines: Vec<Vec<char>>,
    row: usize,
    col: usize,
    esc: EscState,
    csi: String,
}

impl Grid {
    fn new() -> Self {
        Self {
            lines: vec![Vec::new()],
            row: 0,
            col: 0,
            esc: EscState::Normal,
            csi: String::new(),
        }
    }

    fn reset(&mut self) {
        self.lines = vec![Vec::new()];
        self.row = 0;
        self.col = 0;
        self.esc = EscState::Normal;
        self.csi.clear();
    }

    fn ensure_row(&mut self) {
        while self.row >= self.lines.len() {
            self.lines.push(Vec::new());
        }
    }

    fn trim(&mut self) {
        if self.lines.len() > MAX_LINES {
            let excess = self.lines.len() - MAX_LINES;
            self.lines.drain(0..excess);
            self.row = self.row.saturating_sub(excess);
        }
    }

    fn newline(&mut self) {
        self.row = self.row.saturating_add(1);
        self.col = 0;
        self.ensure_row();
        self.trim();
    }

    fn put_char(&mut self, ch: char) {
        self.ensure_row();
        let col = self.col;
        let row = self.row;
        if let Some(line) = self.lines.get_mut(row) {
            if col < line.len() {
                line[col] = ch;
            } else {
                while line.len() < col {
                    line.push(' ');
                }
                line.push(ch);
            }
        }
        self.col = col.saturating_add(1);
        if self.col >= GRID_COLS {
            self.newline();
        }
    }

    fn tab(&mut self) {
        let next = ((self.col / 8) + 1) * 8;
        while self.col < next {
            self.put_char(' ');
        }
    }

    fn erase_cell(&mut self, row: usize, col: usize) {
        if let Some(line) = self.lines.get_mut(row) {
            if let Some(cell) = line.get_mut(col) {
                *cell = ' ';
            }
        }
    }

    fn backspace(&mut self) {
        if self.col > 0 {
            self.col -= 1;
            let (row, col) = (self.row, self.col);
            self.erase_cell(row, col);
        } else if self.row > 0 {
            self.row -= 1;
            self.ensure_row();
            let len = self.lines.get(self.row).map_or(0, Vec::len);
            let col = len.min(GRID_COLS - 1);
            self.col = col;
            if col > 0 {
                self.col = col - 1;
                let (row, col) = (self.row, self.col);
                self.erase_cell(row, col);
            }
        }
    }

    fn move_left(&mut self, n: usize) {
        self.col = self.col.saturating_sub(n);
    }

    fn move_right(&mut self, n: usize) {
        self.col = self.col.saturating_add(n).min(GRID_COLS - 1);
    }

    fn move_up(&mut self, n: usize) {
        self.row = self.row.saturating_sub(n);
        let len = self.lines.get(self.row).map_or(0, Vec::len);
        self.col = self.col.min(len.min(GRID_COLS - 1));
    }

    fn move_down(&mut self, n: usize) {
        self.row = self
            .row
            .saturating_add(n)
            .min(self.lines.len().saturating_sub(1));
        let len = self.lines.get(self.row).map_or(0, Vec::len);
        self.col = self.col.min(len.min(GRID_COLS - 1));
    }

    /// ANSI home: top-left of the visible screen.
    fn home(&mut self) {
        self.row = self.lines.len().saturating_sub(GRID_ROWS);
        self.col = 0;
    }

    fn erase_line(&mut self, mode: usize) {
        self.ensure_row();
        let col = self.col;
        if let Some(line) = self.lines.get_mut(self.row) {
            match mode {
                2 => line.clear(),
                1 => {
                    let end = col.min(line.len().saturating_sub(1));
                    for cell in line.iter_mut().take(end + 1) {
                        *cell = ' ';
                    }
                }
                _ => line.truncate(col),
            }
        }
    }

    fn write_bytes(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            match self.esc {
                EscState::Normal => match byte {
                    0x1b => self.esc = EscState::Escape,
                    b'\r' => self.col = 0,
                    b'\n' => self.newline(),
                    0x08 => self.backspace(),
                    b'\t' => self.tab(),
                    0x20..=0x7e => self.put_char(byte as char),
                    0x7f => {}
                    _ => self.put_char('?'),
                },
                EscState::Escape => {
                    if byte == b'[' {
                        self.esc = EscState::Csi;
                        self.csi.clear();
                    } else {
                        self.esc = EscState::Normal;
                    }
                }
                EscState::Csi => {
                    // Parameter (0x30..=0x3f) and intermediate bytes
                    // (0x20..=0x2f) are buffered; the final byte applies.
                    if (0x20..=0x3f).contains(&byte) {
                        if self.csi.len() < 16 {
                            self.csi.push(byte as char);
                        }
                    } else if (0x40..=0x7e).contains(&byte) {
                        self.csi_final(byte);
                    } else {
                        self.esc = EscState::Normal;
                        self.csi.clear();
                    }
                }
            }
        }
    }

    fn write_text(&mut self, text: &str) {
        self.write_bytes(text.as_bytes());
    }

    /// Apply one completed CSI sequence. Unknown sequences are ignored.
    fn csi_final(&mut self, final_byte: u8) {
        let params = core::mem::take(&mut self.csi);
        self.esc = EscState::Normal;
        match final_byte {
            b'J' => {
                if first_param(&params, 0) >= 2 {
                    self.reset();
                }
            }
            b'H' | b'f' => self.home(),
            b'K' => self.erase_line(first_param(&params, 0)),
            b'D' => self.move_left(first_param(&params, 1).max(1)),
            b'C' => self.move_right(first_param(&params, 1).max(1)),
            b'A' => self.move_up(first_param(&params, 1).max(1)),
            b'B' => self.move_down(first_param(&params, 1).max(1)),
            // Colours and everything else are not rendered.
            _ => {}
        }
    }

    fn line_string(&self, index: usize) -> String {
        self.lines
            .get(index)
            .map(|line| line.iter().collect())
            .unwrap_or_default()
    }

    fn all_lines(&self) -> Vec<String> {
        (0..self.lines.len()).map(|i| self.line_string(i)).collect()
    }

    fn visible_text(&self) -> String {
        let start = self.lines.len().saturating_sub(GRID_ROWS);
        let mut out = String::new();
        for (i, line) in self.lines.iter().enumerate().skip(start) {
            if i > start {
                out.push('\n');
            }
            out.extend(line.iter());
        }
        out
    }
}

/// First numeric CSI parameter (`""` and malformed values fall back).
fn first_param(params: &str, default: usize) -> usize {
    let first = params.split(';').next().unwrap_or("");
    if first.is_empty() {
        default
    } else {
        first.parse::<usize>().unwrap_or(default)
    }
}

/// `TextIo` adapter: shell output goes into the grid, keys come from a queue.
struct GridIo<'a> {
    grid: &'a mut Grid,
    keys: &'a mut VecDeque<Key>,
    /// Scrolled-back view offset; new output jumps back to the bottom.
    scroll: &'a mut usize,
}

impl TextIo for GridIo<'_> {
    fn write(&mut self, bytes: &[u8]) {
        *self.scroll = 0;
        self.grid.write_bytes(bytes);
    }

    fn poll_key(&mut self) -> Option<Key> {
        self.keys.pop_front()
    }

    fn uptime_ms(&self) -> u64 {
        // The desktop has no monotonic clock source of its own; the kernel
        // supplies uptime through `SysInfoApp` instead.
        0
    }
}

/// Read-only shell view over the initramfs handed over by the kernel.
///
/// The kernel passes the persistent `apps.rkos` bytes through the ABI v2
/// `set_data` hook; the archive lives in RAM for the whole boot, so the view can
/// borrow it as `'static`. Only a tiny wrapper is leaked per terminal instance.
struct InitRamFsShellView {
    fs: InitRamFs<'static>,
}

impl ReadOnlyFs for InitRamFsShellView {
    fn is_dir(&self, path: &str) -> bool {
        self.fs.is_dir(path)
    }

    fn list(&self, dir: &str) -> Vec<String> {
        self.fs
            .list_dir(dir)
            .into_iter()
            .map(|entry| String::from(entry.name))
            .collect()
    }

    fn read<'a>(&'a self, path: &str) -> Option<&'a [u8]> {
        self.fs.lookup(path)
    }

    fn size(&self, path: &str) -> Option<u64> {
        self.fs.file_size(path)
    }
}

/// A desktop terminal running the real `rkos_terminal` shell.
pub struct TerminalApp {
    grid: Grid,
    shell: Shell,
    input: String,
    pending_keys: VecDeque<Key>,
    ready: bool,
    /// Rows scrolled back from the bottom (0 = live view).
    scroll: usize,
    /// Visible text rows of the last draw (page size for PgUp/PgDn).
    view_rows: usize,
}

impl TerminalApp {
    /// Create a terminal around a ready-made [`ShellContext`].
    ///
    /// The caller (kernel or tests) fills the context (filesystem, version,
    /// system facts, reboot/now hooks). The app only reads and mutates its
    /// shell state; it never blocks.
    pub fn new(ctx: ShellContext) -> Self {
        let mut shell = Shell::new(ctx);
        shell.init();
        let mut app = Self {
            grid: Grid::new(),
            shell,
            input: String::new(),
            pending_keys: VecDeque::new(),
            ready: false,
            scroll: 0,
            view_rows: GRID_ROWS,
        };
        app.init_screen();
        app
    }

    /// Draw the boot greeting and the first prompt.
    fn init_screen(&mut self) {
        let version = self.shell.ctx.version;
        let welcome = format!(
            "rkos desktop terminal {}\r\nTipp: 'help' zeigt alle Kommandos.\r\n      'version' zeigt die Version.\r\n\r\n",
            version
        );
        self.grid.write_text(&welcome);
        self.show_prompt();
    }

    fn show_prompt(&mut self) {
        self.scroll = 0;
        self.grid.write_text(PROMPT);
        self.ready = true;
    }

    /// True once the first prompt has been painted.
    pub fn is_ready(&self) -> bool {
        self.ready
    }

    /// Feed one key event. Never blocks and never asks the shell for input.
    ///
    /// PageUp/PageDown scroll the scrollback by one visible page; any other key
    /// jumps back to the live view first (like a normal terminal).
    pub fn feed_key(&mut self, key: Key) {
        match key {
            Key::PageUp => {
                self.scroll_up();
                return;
            }
            Key::PageDown => {
                self.scroll_down();
                return;
            }
            _ => {}
        }
        self.scroll = 0;
        match key {
            Key::Char('\r') | Key::Char('\n') => self.submit(),
            Key::Char('\u{8}') => self.backspace(),
            Key::Char(ch) => self.insert_char(ch),
            Key::Enter => self.submit(),
            Key::Backspace => self.backspace(),
            Key::Tab => self.insert_tab(),
            Key::Interrupt => self.interrupt(),
            Key::CtrlL => self.clear_screen(),
            // Editing keys are consumed but do not move the echo cursor:
            // arbitrary cursor movement would desynchronise the input buffer
            // from the grid. The output-side ANSI parser still supports them.
            Key::Left
            | Key::Right
            | Key::Up
            | Key::Down
            | Key::Home
            | Key::End
            | Key::Delete
            | Key::Escape
            | Key::CtrlD
            | Key::CtrlR
            | Key::F(_)
            | Key::PageUp
            | Key::PageDown
            | Key::Unknown => {}
        }
    }

    /// Move the scrollback view up by one visible page (older output).
    pub fn scroll_up(&mut self) {
        let page = self.view_rows.max(1);
        let max = self.max_scroll();
        self.scroll = (self.scroll + page).min(max);
    }

    /// Move the scrollback view down by one visible page (newer output).
    pub fn scroll_down(&mut self) {
        let page = self.view_rows.max(1);
        self.scroll = self.scroll.saturating_sub(page);
    }

    fn max_scroll(&self) -> usize {
        self.grid.lines.len().saturating_sub(self.view_rows.max(1))
    }

    /// Current scrollback offset in rows (0 = live view).
    pub fn scroll(&self) -> usize {
        self.scroll
    }

    /// Visible text rows of the last draw (page size).
    pub fn view_rows(&self) -> usize {
        self.view_rows.max(1)
    }

    /// Rows currently visible with the active scroll offset.
    pub fn view_text(&self) -> String {
        let rows = self.view_rows.max(1);
        let end = self.grid.lines.len().saturating_sub(self.scroll);
        let start = end.saturating_sub(rows);
        let mut out = String::new();
        for (offset, line) in self.grid.lines[start..end].iter().enumerate() {
            if offset > 0 {
                out.push('\n');
            }
            out.extend(line.iter());
        }
        out
    }

    /// Convenience for tests and the kernel console: feed a string.
    ///
    /// `\r`/`\n` map to Enter, `\x08` to Backspace, `\x03` to Ctrl+C and
    /// `\x0c` to Ctrl+L. All other characters are typed.
    pub fn feed_text(&mut self, text: &str) {
        for ch in text.chars() {
            match ch {
                '\r' | '\n' => self.feed_key(Key::Enter),
                '\u{8}' => self.feed_key(Key::Backspace),
                '\u{3}' => self.feed_key(Key::Interrupt),
                '\u{c}' => self.feed_key(Key::CtrlL),
                '\t' => self.feed_key(Key::Tab),
                other => self.feed_key(Key::Char(other)),
            }
        }
    }

    fn insert_char(&mut self, ch: char) {
        if !ch.is_ascii() || ch.is_ascii_control() {
            return;
        }
        self.input.push(ch);
        self.grid.put_char(ch);
    }

    fn insert_tab(&mut self) {
        for _ in 0..4 {
            self.insert_char(' ');
        }
    }

    fn backspace(&mut self) {
        if self.input.pop().is_some() {
            self.grid.backspace();
        }
    }

    fn submit(&mut self) {
        self.grid.newline();
        let line = core::mem::take(&mut self.input);
        if !line.trim().is_empty() {
            let mut io = GridIo {
                grid: &mut self.grid,
                keys: &mut self.pending_keys,
                scroll: &mut self.scroll,
            };
            self.shell.execute_line(&mut io, &line);
        }
        self.show_prompt();
    }

    fn interrupt(&mut self) {
        self.grid.write_text("^C");
        self.grid.newline();
        self.input.clear();
        self.show_prompt();
    }

    fn clear_screen(&mut self) {
        let input = core::mem::take(&mut self.input);
        self.grid.reset();
        self.grid.write_text(PROMPT);
        self.grid.write_text(&input);
        self.input = input;
        self.ready = true;
    }

    /// Write host/kernel output into the terminal (same sink as the shell).
    pub fn feed_output(&mut self, text: &str) {
        self.scroll = 0;
        self.grid.write_text(text);
    }

    /// All stored grid rows (scrollback included), one string per row.
    pub fn grid_lines(&self) -> Vec<String> {
        self.grid.all_lines()
    }

    /// The visible rows joined with `\n` (at most [`GRID_ROWS`] rows).
    pub fn visible_text(&self) -> String {
        self.grid.visible_text()
    }

    /// All rows (scrollback included) joined with `\n`.
    pub fn screen_text(&self) -> String {
        let mut out = String::new();
        for (i, line) in self.grid.all_lines().iter().enumerate() {
            if i > 0 {
                out.push('\n');
            }
            out.push_str(line);
        }
        out
    }

    /// Number of stored rows.
    pub fn line_count(&self) -> usize {
        self.grid.lines.len()
    }

    /// Current cursor position as `(row, column)` in the whole grid.
    pub fn cursor(&self) -> (usize, usize) {
        (self.grid.row, self.grid.col)
    }

    /// Current input line (without the prompt).
    pub fn input(&self) -> &str {
        &self.input
    }

    /// Read access to the shell state (filesystem, cwd, version, ...).
    pub fn shell(&self) -> &Shell {
        &self.shell
    }

    /// Mutable access to the shell state, e.g. to seed files.
    pub fn shell_mut(&mut self) -> &mut Shell {
        &mut self.shell
    }

    /// Replace the shell context (e.g. after the kernel learned new facts).
    pub fn set_context(&mut self, ctx: ShellContext) {
        self.shell.ctx = ctx;
        self.show_prompt();
    }
}

impl Default for TerminalApp {
    fn default() -> Self {
        Self::new(default_context())
    }
}

/// Shell context used when the terminal runs as a loadable app binary.
///
/// The kernel only passes window geometry across the ABI, so the app fills in
/// its own filesystem, version and system facts. The version string is part of
/// the app ABI (`rkos_app_abi::APP_VERSION`) and keeps the `version` command
/// working exactly as in the in-kernel build.
/// ICMP echo for the `ping` command: the kernel's `rkos_net_ping` extension.
///
/// Only the freestanding app binary (EL0) can issue the syscall; the library
/// is also linked into the kernel fallback shell, where no hook is installed.
#[cfg(target_arch = "aarch64")]
fn ping_hook(ip: [u8; 4], timeout_ms: u64) -> Result<u64, rkos_terminal::shell::PingError> {
    use core::arch::asm;
    let packed = u32::from_be_bytes(ip) as u64;
    let ret: i64;
    // SAFETY: `svc #0` is the rkos syscall entry; the kernel validates the
    // arguments and never dereferences user memory for this call.
    unsafe {
        asm!(
            "svc #0",
            in("x8") rkos_linux_abi::abi::NR::rkos_net_ping,
            inlateout("x0") packed => ret,
            in("x1") timeout_ms,
            options(nostack)
        );
    }
    if ret < 0 {
        Err(rkos_terminal::shell::PingError::from_errno(ret as i32))
    } else {
        Ok(ret as u64)
    }
}

pub fn default_context() -> ShellContext {
    let mut ctx = ShellContext::new(0, String::new());
    ctx.version = rkos_app_abi::APP_VERSION;
    #[cfg(target_arch = "aarch64")]
    {
        ctx.ping = Some(ping_hook);
    }
    ctx.sysinfo = rkos_terminal::SysInfo {
        os: "rkos",
        kernel: "0.2.0 (bare metal, EL1)",
        arch: "aarch64 (ARMv8-A, 4 KiB pages)",
        cpu: "cortex-a57 (QEMU virt)",
        el: 1,
        heap_total_kib: 0,
        heap_free_kib: 0,
        terminal: "rkos desktop terminal (app elf)",
        features: "apps loaded from initramfs",
        ram_mib: 0,
        uptime_ms: 0,
    };
    ctx
}

impl App for TerminalApp {
    fn title(&self) -> &str {
        "terminal"
    }

    fn preferred_size(&self) -> (i32, i32) {
        (980, 700)
    }

    fn draw(&mut self, fb: &mut Framebuffer, rect: Rect, palette: &Palette) {
        let mut canvas = Canvas::new(fb, rect);
        canvas.clear(palette.window);

        let width = canvas.width();
        let height = canvas.height();
        let avail_w = width - 2 * PAD;
        let avail_h = height - 2 * PAD;
        if avail_w <= 0 || avail_h <= 0 {
            return;
        }

        let visible_cols = ((avail_w / 8).clamp(1, GRID_COLS as i32)) as usize;
        let visible_rows = ((avail_h / 16).clamp(1, GRID_ROWS as i32)) as usize;

        self.view_rows = visible_rows;
        let max_scroll = self.grid.lines.len().saturating_sub(visible_rows);
        self.scroll = self.scroll.min(max_scroll);
        let end = self.grid.lines.len().saturating_sub(self.scroll);
        let start = end.saturating_sub(visible_rows);
        for (offset, line) in self.grid.lines[start..end].iter().enumerate() {
            let text: String = line.iter().take(visible_cols).collect();
            let y = PAD + offset as i32 * 16;
            canvas.text(PAD, y, &text, palette.text);
        }

        // Scrolled-back indicator (top right).
        if self.scroll > 0 {
            let label = format!("[+{} Zeilen]", self.scroll);
            let x = PAD + (visible_cols.saturating_sub(label.chars().count())) as i32 * 8;
            canvas.text(x.max(PAD), PAD, &label, palette.accent);
        }

        // Cursor as an underscore below the cell; hidden while scrolled back.
        if self.scroll == 0 && self.grid.row >= start {
            let row = self.grid.row - start;
            if row < visible_rows && self.grid.col < visible_cols {
                let x = PAD + self.grid.col as i32 * 8;
                let y = PAD + row as i32 * 16 + 14;
                canvas.fill(x, y, 8, 2, palette.accent);
            }
        }
    }

    fn key(&mut self, key: Key) -> KeyOutcome {
        // The WM gives the focused app the first claim on every key. Tab,
        // Ctrl+D and the function-key sentinel (`Unknown`, used for F1 by the
        // virtio backend) are window-manager shortcuts, not terminal input, so
        // hand them back instead of swallowing them.
        match key {
            Key::Tab | Key::CtrlD | Key::Unknown | Key::F(_) => KeyOutcome::Ignored,
            _ => {
                self.feed_key(key);
                KeyOutcome::Handled
            }
        }
    }

    fn set_data(&mut self, data: &[u8]) {
        // ABI v2: the kernel hands over a payload with the persistent initramfs
        // bytes and the shell mount table (`/disk`). Legacy callers may still
        // pass a raw ustar archive.
        const MAGIC: u64 = 0x524B_4F53_4D4E_5431; // "RKOSMNT1"
        if data.len() == 40 && u64::from_le_bytes(data[0..8].try_into().unwrap()) == MAGIC {
            let init_base = u64::from_le_bytes(data[8..16].try_into().unwrap());
            let init_size = u64::from_le_bytes(data[16..24].try_into().unwrap());
            let mounts_ptr = u64::from_le_bytes(data[24..32].try_into().unwrap());
            let mounts_len = u64::from_le_bytes(data[32..40].try_into().unwrap());
            if init_size > 0 {
                // SAFETY: the kernel's initramfs allocation lives for the
                // whole boot and is immutable.
                if let Some(fs) = unsafe { InitRamFs::from_raw(init_base, init_size as usize) } {
                    let view: &'static InitRamFsShellView =
                        alloc::boxed::Box::leak(alloc::boxed::Box::new(InitRamFsShellView { fs }));
                    self.shell.ctx.initramfs = Some(view);
                }
            }
            if mounts_ptr != 0 && mounts_len > 0 {
                // SAFETY: the kernel's mount table is a `'static` array; the
                // `Mount` layout is shared through `rkos_terminal`.
                self.shell.ctx.mounts = unsafe {
                    core::slice::from_raw_parts(mounts_ptr as *const Mount, mounts_len as usize)
                };
            }
            return;
        }
        // Legacy: raw `apps.rkos` bytes.
        // SAFETY: `data` points at the kernel's persistent initramfs.
        let Some(fs) = (unsafe { InitRamFs::from_raw(data.as_ptr() as u64, data.len()) }) else {
            return;
        };
        let view: &'static InitRamFsShellView =
            alloc::boxed::Box::leak(alloc::boxed::Box::new(InitRamFsShellView { fs }));
        self.shell.ctx.initramfs = Some(view);
    }

    fn resize(&mut self, _width: i32, _height: i32) {}
}
