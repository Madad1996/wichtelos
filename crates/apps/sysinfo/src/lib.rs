//! System information app: a fastfetch-style overview of OS, kernel, CPU,
//! memory, heap and filesystem facts.
//!
//! All values live in [`SysInfo`]; the kernel fills them through
//! [`SysInfoApp::set_info`]. Until then sensible defaults are shown.
#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use rkos_gfx::Framebuffer;
use rkos_terminal::{Key, RamFs};

use rkos_de::app::{App, Canvas, KeyOutcome, Rect};
use rkos_de::theme::Palette;

/// Facts displayed by the sysinfo app.
///
/// Everything is plain data so the kernel can build one cheaply and hand it
/// over with [`SysInfoApp::set_info`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SysInfo {
    /// OS name and version, e.g. `rkos 0.2.0`.
    pub os: &'static str,
    /// Kernel description, e.g. `0.2.0 (bare metal, EL1)`.
    pub kernel: &'static str,
    /// Architecture string.
    pub arch: &'static str,
    /// CPU description.
    pub cpu: &'static str,
    /// Current exception level.
    pub el: u8,
    /// Detected RAM in MiB (`0` = unknown, row is hidden).
    pub ram_mib: u32,
    /// Kernel heap in KiB (`0` = unknown, row is hidden).
    pub heap_total_kib: u32,
    /// Free kernel heap in KiB.
    pub heap_free_kib: u32,
    /// Number of RAMFS entries.
    pub fs_entries: usize,
    /// Bytes used in the RAMFS.
    pub fs_bytes: u64,
    /// Uptime in milliseconds.
    pub uptime_ms: u64,
}

impl SysInfo {
    /// Default facts matching the rkos kernel on QEMU `virt`.
    pub fn new() -> Self {
        Self {
            os: "rkos 0.2.0",
            kernel: "0.2.0 (bare metal, EL1)",
            arch: "aarch64 (ARMv8-A)",
            cpu: "cortex-a57 (QEMU virt)",
            el: 1,
            ram_mib: 4096,
            heap_total_kib: 8192,
            heap_free_kib: 8000,
            fs_entries: 4,
            fs_bytes: 0,
            uptime_ms: 0,
        }
    }

    /// Build app facts from the fact struct used by `rkos_terminal`.
    pub fn from_terminal(info: &rkos_terminal::SysInfo) -> Self {
        Self {
            os: info.os,
            kernel: info.kernel,
            arch: info.arch,
            cpu: info.cpu,
            el: info.el,
            ram_mib: info.ram_mib,
            heap_total_kib: info.heap_total_kib,
            heap_free_kib: info.heap_free_kib,
            fs_entries: 0,
            fs_bytes: 0,
            uptime_ms: info.uptime_ms,
        }
    }

    /// Refresh the filesystem counters from a RAMFS.
    pub fn set_fs(&mut self, fs: &RamFs) {
        self.fs_entries = fs.entries();
        self.fs_bytes = fs.used_bytes();
    }
}

impl Default for SysInfo {
    fn default() -> Self {
        Self::new()
    }
}

/// Left-hand ASCII logo (five rows).
const LOGO: [&str; 5] = [
    "  ####   #   #   ####   #### ",
    "  #   #  #  #   #   #  #     ",
    "  ####   ###    #   #   ###  ",
    "  # #    #  #   #   #      # ",
    "  #  #   #   #  ####   ####  ",
];

/// Grid origin of the info column in the wide layout (width >= 520).
pub const INFO_X: i32 = 272;
/// Grid origin of the logo/info block in the wide layout.
pub const INFO_Y: i32 = 48;
/// Vertical distance between two text rows.
pub const ROW_STEP: i32 = 20;
/// Inner padding of the client area.
pub const PAD: i32 = 8;

/// System overview app.
pub struct SysInfoApp {
    info: SysInfo,
    uptime_source: Option<fn() -> u64>,
}

impl SysInfoApp {
    /// Create the app with default facts.
    pub fn new() -> Self {
        Self {
            info: SysInfo::new(),
            uptime_source: None,
        }
    }

    /// Replace all displayed facts (called by the kernel once it knows them).
    pub fn set_info(&mut self, info: SysInfo) {
        self.info = info;
    }

    /// Borrow the current facts.
    pub fn info(&self) -> &SysInfo {
        &self.info
    }

    /// Mutate individual facts (e.g. the free heap) in place.
    pub fn info_mut(&mut self) -> &mut SysInfo {
        &mut self.info
    }

    /// Refresh the filesystem counters from a RAMFS.
    pub fn set_fs(&mut self, fs: &RamFs) {
        self.info.set_fs(fs);
    }

    /// Install a clock used by [`Self::refresh`] (e.g. `timer::now_ms`).
    pub fn set_uptime_source(&mut self, source: fn() -> u64) {
        self.uptime_source = Some(source);
    }

    /// Re-read the uptime. Without a clock source the value advances by one
    /// second per refresh so the control still has a visible effect.
    pub fn refresh(&mut self) {
        self.info.uptime_ms = match self.uptime_source {
            Some(source) => source(),
            None => self.info.uptime_ms.saturating_add(1_000),
        };
    }

    /// Label/value rows as rendered (and inspected by tests).
    pub fn rows(&self) -> Vec<(&'static str, String)> {
        let mut rows: Vec<(&'static str, String)> = Vec::new();
        rows.push(("OS", String::from(self.info.os)));
        rows.push(("Kernel", String::from(self.info.kernel)));
        rows.push(("Arch", String::from(self.info.arch)));
        rows.push(("CPU", String::from(self.info.cpu)));
        rows.push(("EL", format!("EL{}", self.info.el)));
        if self.info.ram_mib > 0 {
            rows.push(("RAM", format!("{} MiB", self.info.ram_mib)));
        }
        if self.info.heap_total_kib > 0 {
            rows.push((
                "Heap",
                format!(
                    "{} / {} KiB",
                    self.info.heap_total_kib, self.info.heap_free_kib
                ),
            ));
        }
        rows.push(("Uptime", fmt_uptime(self.info.uptime_ms)));
        rows.push((
            "FS",
            format!(
                "{} Eintraege, {} B belegt",
                self.info.fs_entries, self.info.fs_bytes
            ),
        ));
        rows
    }
}

impl Default for SysInfoApp {
    fn default() -> Self {
        Self::new()
    }
}

fn fmt_uptime(ms: u64) -> String {
    let secs = ms / 1000;
    if secs < 60 {
        format!("{}.{:03} s", secs, ms % 1000)
    } else {
        format!("{}m {:02}s", secs / 60, secs % 60)
    }
}

impl App for SysInfoApp {
    fn title(&self) -> &str {
        "sysinfo"
    }

    fn preferred_size(&self) -> (i32, i32) {
        (620, 380)
    }

    fn draw(&mut self, fb: &mut Framebuffer, rect: Rect, palette: &Palette) {
        let mut canvas = Canvas::new(fb, rect);
        canvas.clear(palette.window);

        let width = canvas.width();
        let height = canvas.height();
        if width <= 0 || height <= 0 {
            return;
        }

        canvas.text(PAD, PAD, "rkos systeminfo", palette.accent);
        let rule_w = (width - 2 * PAD).max(0);
        canvas.fill(PAD, PAD + 20, rule_w, 1, palette.border);

        let rows = self.rows();
        let wide = width >= 520;
        let (info_x, row_y, logo_x) = if wide {
            (INFO_X, INFO_Y, PAD)
        } else {
            // Stack the logo above the facts on narrow windows.
            let logo_w = LOGO.iter().map(|line| line.len()).max().unwrap_or(0) as i32 * 8;
            let x = ((width - logo_w) / 2).max(PAD);
            (PAD, INFO_Y + 5 * ROW_STEP + 8, x)
        };

        for (index, line) in LOGO.iter().enumerate() {
            canvas.text(
                logo_x,
                INFO_Y + index as i32 * ROW_STEP,
                line,
                palette.accent,
            );
        }

        for (index, (label, value)) in rows.iter().enumerate() {
            let y = row_y + index as i32 * ROW_STEP;
            canvas.text(info_x, y, label, palette.text_dim);
            canvas.text(info_x + 88, y, ":", palette.border);
            let color = if *label == "OS" {
                palette.accent
            } else if *label == "Heap"
                && self.info.heap_total_kib > 0
                && self.info.heap_free_kib.saturating_mul(10) < self.info.heap_total_kib
            {
                palette.warn
            } else {
                palette.text
            };
            canvas.text(info_x + 96, y, value, color);
        }

        if height > 3 * PAD + 16 {
            canvas.text(
                PAD,
                height - PAD - 16,
                "F5: aktualisieren",
                palette.text_dim,
            );
        }
    }

    fn key(&mut self, key: Key) -> KeyOutcome {
        // F5 refreshes the uptime; the kernel delivers it as `Key::F(5)`.
        // `Key::Unknown` stays a fallback for backends without function keys.
        if matches!(key, Key::F(5) | Key::Unknown) {
            self.refresh();
            KeyOutcome::Handled
        } else {
            KeyOutcome::Ignored
        }
    }

    fn resize(&mut self, _width: i32, _height: i32) {}
}
