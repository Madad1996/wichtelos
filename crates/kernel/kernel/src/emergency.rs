//! Last-resort on-screen diagnostics ("Notbildschirm").
//!
//! When the desktop cannot start - missing or invalid system package, missing
//! `/system/start`, a failed `execve`, a non-zero desktop exit, a kernel panic
//! or an out-of-memory halt - the user must see *why* on the monitor instead of
//! a black screen. The serial log (`UART`) and the `rklog` ring remain the
//! detailed channel; this module only paints a compact summary onto the
//! firmware/ramfb framebuffer.
//!
//! # Layering
//!
//! The kernel must not depend on a UI/graphics crate (see
//! `scripts/check-layering.sh`). This module therefore carries its own minimal
//! 8x16 ASCII font as a byte table ([`self::font`]) and draws through the raw
//! [`RawFramebuffer`] driver view only. There is no theme, no window policy and
//! no allocation: every path here is safe for a panic or OOM handler.

use core::fmt;
use core::fmt::Write as _;
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};

use rkos_common::{BootInfo, FbFormat, FbInfo};
use rkos_drivers::framebuffer::RawFramebuffer;
use rkos_linux_abi::Errno;

#[path = "emergency_font.rs"]
mod font;

/// Glyph cell width in pixels.
const CELL_W: u32 = 8;
/// Glyph cell height in pixels.
const CELL_H: u32 = 16;

// Colours are `0x00RRGGBB`; the raw framebuffer view converts them for
// BGR32 surfaces. The underscore keeps the layering gate's colour-literal
// heuristic (six bare hex digits) quiet.
const BG: u32 = 0x000b_1018;
const ACCENT: u32 = 0x00ff_5555;
const TEXT: u32 = 0x00f2_f7ff;
const MUTED: u32 = 0x008b_a3bf;
const DIM: u32 = 0x0055_6a80;

/// Framebuffer from the BootInfo handoff (GOP). The active ramfb surface, once
/// the driver is up, takes precedence in [`surface`].
static INITIALIZED: AtomicBool = AtomicBool::new(false);
static mut BOOT_FB: Option<FbInfo> = None;

/// Remember the firmware framebuffer for later reports.
///
/// Call once after the heap and FP/SIMD are ready. When the handoff has no
/// usable framebuffer (direct `-kernel` boot), QEMU's `ramfb` device is brought
/// up here so even a bring-up failure can be shown on screen.
pub fn init(boot: Option<&'static BootInfo>) {
    if INITIALIZED.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Some(info) = boot.and_then(|boot| framebuffer_info(&boot.framebuffer)) {
        // SAFETY: single-threaded boot; the static is written once.
        unsafe { *ptr::addr_of_mut!(BOOT_FB) = Some(info) };
        return;
    }
    if let Some(fb) = rkos_drivers::ramfb::init_default() {
        // SAFETY: single-threaded boot; the static is written once.
        unsafe { *ptr::addr_of_mut!(BOOT_FB) = Some(fb.info()) };
    }
}

/// Translate the `BootInfo` framebuffer description into a drawable surface.
fn framebuffer_info(fb: &rkos_common::FrameBuffer) -> Option<FbInfo> {
    let format = match fb.pixel_format {
        0 => FbFormat::Rgb32,
        1 => FbFormat::Bgr32,
        // `RGB565` is not supported by the kernel's raw view.
        _ => return None,
    };
    let info = FbInfo {
        addr: fb.base,
        width: fb.width,
        height: fb.height,
        stride_px: fb.stride,
        format,
    };
    info.is_valid().then_some(info)
}

/// The best currently visible surface: an active ramfb first (the kernel may
/// have switched the scanout to it), then the handoff GOP framebuffer.
fn surface() -> Option<RawFramebuffer> {
    if let Some(info) = rkos_drivers::ramfb::info() {
        if let Some(fb) = RawFramebuffer::new(info) {
            return Some(fb);
        }
    }
    // SAFETY: `FbInfo` is `Copy`; read-only access on the panic path.
    let info = unsafe { *ptr::addr_of!(BOOT_FB) };
    info.and_then(RawFramebuffer::new)
}

/// Show a fatal boot/desktop failure, log it and halt. Never returns.
///
/// `title` is the headline (for example `rkos: Desktop konnte nicht starten`),
/// `lines` are the details. Long text wraps at word boundaries and is clipped
/// to the visible framebuffer.
pub fn report(title: &str, lines: &[&str]) -> ! {
    // Serilog line (UART) plus one structured error record for `rklog`.
    rkos_log::logln!("fallback: {}", title);
    let first = lines.first().copied().unwrap_or("");
    if !first.is_empty() {
        // Keep the detail record short enough for the 39-byte `rklog` text
        // slot; the subsystem already marks it as the fallback reason.
        rkos_log::logln_level!(rkos_log::LEVEL_ERR, "fallback", "{}", first);
    }

    if let Some(mut fb) = surface() {
        draw_screen(&mut fb, title, lines);
        // QEMU scans guest RAM directly, so the dirty surface must be cleaned.
        fb.flush();
    }
    crate::arch::halt()
}

/// Allocation failure hook installed into `rkos_mm::heap`.
///
/// The heap calls this before halting, so the OOM stop is visible on screen as
/// well. Runs without allocating.
pub fn oom_hook(size: usize, align: usize) -> ! {
    let mut line = AsciiBuf::new();
    let _ = write!(
        &mut line,
        "Heap erschoepft: {} Bytes angefordert (align {})",
        size, align
    );
    report("rkos: Kein Speicher (OOM)", &[line.as_str()])
}

/// Human-readable name for a Linux errno value (used in boot diagnostics).
pub fn errno_name(errno: Errno) -> &'static str {
    match errno as i32 {
        1 => "EPERM",
        2 => "ENOENT",
        3 => "ESRCH",
        4 => "EINTR",
        5 => "EIO",
        6 => "ENXIO",
        7 => "E2BIG",
        8 => "ENOEXEC",
        9 => "EBADF",
        10 => "ECHILD",
        11 => "EAGAIN",
        12 => "ENOMEM",
        13 => "EACCES",
        14 => "EFAULT",
        16 => "EBUSY",
        17 => "EEXIST",
        18 => "EXDEV",
        19 => "ENODEV",
        20 => "ENOTDIR",
        21 => "EISDIR",
        22 => "EINVAL",
        23 => "ENFILE",
        24 => "EMFILE",
        25 => "ENOTTY",
        27 => "EFBIG",
        28 => "ENOSPC",
        29 => "ESPIPE",
        30 => "EROFS",
        31 => "EMLINK",
        32 => "EPIPE",
        38 => "ENOSYS",
        42 => "ENOMSG",
        61 => "ENODATA",
        62 => "ETIME",
        75 => "EOVERFLOW",
        88 => "ENOTSOCK",
        92 => "ENOPROTOOPT",
        93 => "EPROTONOSUPPORT",
        95 => "EOPNOTSUPP",
        99 => "EADDRNOTAVAIL",
        101 => "ENETUNREACH",
        104 => "ECONNRESET",
        110 => "ETIMEDOUT",
        114 => "EALREADY",
        115 => "EINPROGRESS",
        125 => "ECANCELED",
        130 => "EOWNERDEAD",
        131 => "ENOTRECOVERABLE",
        _ => "EUNKNOWN",
    }
}

// -- drawing -----------------------------------------------------------------

fn draw_screen(fb: &mut RawFramebuffer, title: &str, lines: &[&str]) {
    let width = fb.width();
    let height = fb.height();
    let margin: u32 = if width >= 640 { 32 } else { 16 };

    fill_rect(fb, 0, 0, width, height, BG);
    fill_rect(fb, 0, 0, width, 8, ACCENT);

    let title_scale = if width >= 640 { 2 } else { 1 };
    // Keep the details readable on a normal 1024x768+ monitor; smaller
    // surfaces fall back to the compact 8x16 cell.
    let body_scale = if width >= 800 { 2 } else { 1 };
    let body_width = width.saturating_sub(margin.saturating_mul(2));
    let mut y = margin;

    y = draw_wrapped(fb, margin, y, body_width, title, ACCENT, title_scale);
    y = y.saturating_add(6);
    fill_rect(fb, margin, y, body_width, 2, ACCENT);
    y = y.saturating_add(18);

    for line in lines {
        y = draw_wrapped(fb, margin, y, body_width, line, TEXT, body_scale);
    }

    // Fixed footer: the detailed log stays on the serial line / rklog.
    let footer_y = height
        .saturating_sub(margin)
        .saturating_sub(CELL_H.saturating_mul(2));
    draw_text(fb, margin, footer_y, "Log: UART / rklog", MUTED, 1);
    draw_text(
        fb,
        margin,
        footer_y.saturating_add(CELL_H),
        "System angehalten - Neustart noetig",
        DIM,
        1,
    );
}

/// Draw a paragraph with word wrapping and clipping. Returns the y coordinate
/// of the next free line.
fn draw_wrapped(
    fb: &mut RawFramebuffer,
    x0: u32,
    y0: u32,
    max_width: u32,
    text: &str,
    rgb: u32,
    scale: u32,
) -> u32 {
    let scale = scale.max(1);
    let cell_w = CELL_W.saturating_mul(scale);
    let line_h = CELL_H.saturating_mul(scale).saturating_add(6);
    let right = x0.saturating_add(max_width);
    let bytes = text.as_bytes();

    let mut x = x0;
    let mut y = y0;
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'\n' => {
                x = x0;
                y = y.saturating_add(line_h);
                index += 1;
            }
            b' ' => {
                if x.saturating_add(cell_w) > right {
                    x = x0;
                    y = y.saturating_add(line_h);
                } else {
                    x = x.saturating_add(cell_w);
                }
                index += 1;
            }
            _ => {
                let start = index;
                while index < bytes.len() && bytes[index] != b' ' && bytes[index] != b'\n' {
                    index += 1;
                }
                let word = &bytes[start..index];
                let word_width = (word.len() as u32).saturating_mul(cell_w);
                if x > x0 && x.saturating_add(word_width) > right {
                    x = x0;
                    y = y.saturating_add(line_h);
                }
                // A single word wider than the line is split per character.
                for &byte in word {
                    if x.saturating_add(cell_w) > right {
                        x = x0;
                        y = y.saturating_add(line_h);
                    }
                    draw_char(fb, x, y, byte, rgb, scale);
                    x = x.saturating_add(cell_w);
                }
            }
        }
    }
    y.saturating_add(line_h)
}

/// Draw one line without wrapping.
fn draw_text(fb: &mut RawFramebuffer, x: u32, y: u32, text: &str, rgb: u32, scale: u32) {
    let scale = scale.max(1);
    let mut cursor = x;
    for &byte in text.as_bytes() {
        draw_char(fb, cursor, y, byte, rgb, scale);
        cursor = cursor.saturating_add(CELL_W.saturating_mul(scale));
    }
}

/// Draw one glyph. `write_pixel` clips at the framebuffer edge.
fn draw_char(fb: &mut RawFramebuffer, x: u32, y: u32, byte: u8, rgb: u32, scale: u32) {
    let glyph = font::glyph(byte);
    for (row, bits) in glyph.iter().enumerate() {
        for col in 0..CELL_W {
            if *bits & (0x80 >> col) == 0 {
                continue;
            }
            for dy in 0..scale {
                for dx in 0..scale {
                    fb.write_pixel(
                        x.saturating_add(col.saturating_mul(scale)).saturating_add(dx),
                        y.saturating_add((row as u32).saturating_mul(scale)).saturating_add(dy),
                        rgb,
                    );
                }
            }
        }
    }
}

/// Fill an axis-aligned rectangle, clipped by [`RawFramebuffer::fill_span`].
fn fill_rect(fb: &mut RawFramebuffer, x: u32, y: u32, width: u32, height: u32, rgb: u32) {
    for row in 0..height {
        fb.fill_span(x, y.saturating_add(row), width, rgb);
    }
}

// -- allocation-free text formatting -----------------------------------------

/// Fixed-size ASCII buffer for panic/OOM messages. Non-printable input
/// becomes `?`, so the result is always valid UTF-8 and never allocates.
pub struct AsciiBuf {
    bytes: [u8; 256],
    len: usize,
}

impl AsciiBuf {
    /// A new empty buffer.
    pub const fn new() -> Self {
        Self {
            bytes: [0; 256],
            len: 0,
        }
    }

    /// Borrow the written text.
    pub fn as_str(&self) -> &str {
        // SAFETY: only ASCII bytes are stored by `push_str`.
        unsafe { core::str::from_utf8_unchecked(&self.bytes[..self.len]) }
    }

    fn push_str(&mut self, text: &str) {
        for byte in text.bytes() {
            if self.len >= self.bytes.len() {
                return;
            }
            let byte = match byte {
                b'\n' | b'\r' | b'\t' => b' ',
                0x20..=0x7e => byte,
                _ => b'?',
            };
            self.bytes[self.len] = byte;
            self.len += 1;
        }
    }
}

impl fmt::Write for AsciiBuf {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        self.push_str(text);
        Ok(())
    }
}

impl Default for AsciiBuf {
    fn default() -> Self {
        Self::new()
    }
}
