//! Minimal GOP framebuffer renderer for the M1 boot screen.
//!
//! This is intentionally a *boot* renderer, not the future DE/compositor:
//! direct writes into the linear UEFI GOP framebuffer, an 8x16 bitmap font,
//! rectangles and circles. It exists to prove that the loader handed over a
//! usable linear framebuffer and that the kernel can write pixels after
//! `ExitBootServices`.

use core::fmt::Write as _;

use rkos_common::{FbFormat, FrameBuffer, X86BootInfo};

use crate::font;
use crate::text::LineBuf;

const BG_TOP: u32 = 0x0008_1020;
const BG_BOTTOM: u32 = 0x0012_2438;
const ACCENT: u32 = 0x0032_d4a0;
const ACCENT_DIM: u32 = 0x0018_7a60;
const TITLE: u32 = 0x00f2_f6fa;
const TEXT: u32 = 0x00b8_c8d8;
const DIM: u32 = 0x0070_8498;
const WARN: u32 = 0x00ff_b454;

/// A writable linear framebuffer.
pub struct Screen {
    base: *mut u32,
    width: u32,
    height: u32,
    stride: u32,
    format: FbFormat,
}

impl Screen {
    /// Validate the handoff framebuffer and create a renderer.
    pub fn new(fb: &FrameBuffer) -> Option<Self> {
        if fb.base == 0 || fb.width == 0 || fb.height == 0 || fb.stride < fb.width {
            return None;
        }
        // Never write past the linear surface the firmware described.
        let required = fb.stride as u64 * fb.height as u64 * 4;
        if fb.size < required {
            return None;
        }
        let format = match fb.pixel_format {
            0 => FbFormat::Rgb32,
            1 => FbFormat::Bgr32,
            // 16 bpp / BltOnly GOP modes are not supported in M1.
            _ => return None,
        };
        Some(Self {
            base: fb.base as *mut u32,
            width: fb.width,
            height: fb.height,
            stride: fb.stride,
            format,
        })
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    fn pack(&self, rgb: u32) -> u32 {
        self.format.pack(rgb)
    }

    #[inline]
    #[allow(dead_code)]
    pub fn put_pixel(&mut self, x: u32, y: u32, rgb: u32) {
        if x >= self.width || y >= self.height {
            return;
        }
        let index = (y as usize) * (self.stride as usize) + (x as usize);
        // SAFETY: index is inside stride*height, which the loader validated as
        // the mapped GOP surface. Volatile keeps the compiler from eliding the
        // writes to device/WB memory.
        unsafe {
            core::ptr::write_volatile(self.base.add(index), self.pack(rgb));
        }
    }

    pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, rgb: u32) {
        if w <= 0 || h <= 0 {
            return;
        }
        let x0 = x.max(0) as u32;
        let y0 = y.max(0) as u32;
        let x1 = (x + w).min(self.width as i32).max(0) as u32;
        let y1 = (y + h).min(self.height as i32).max(0) as u32;
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let color = self.pack(rgb);
        for py in y0..y1 {
            let mut index = (py as usize) * (self.stride as usize) + (x0 as usize);
            for _ in x0..x1 {
                // SAFETY: x/y are clamped to the surface above.
                unsafe {
                    core::ptr::write_volatile(self.base.add(index), color);
                }
                index += 1;
            }
        }
    }

    fn gradient_background(&mut self) {
        if self.height <= 1 {
            return;
        }
        for y in 0..self.height {
            let t = (y as u32 * 255) / (self.height - 1);
            let color = lerp_rgb(BG_TOP, BG_BOTTOM, t);
            self.fill_rect(0, y as i32, self.width as i32, 1, color);
        }
    }

    fn fill_circle(&mut self, cx: i32, cy: i32, radius: i32, rgb: u32) {
        if radius <= 0 {
            return;
        }
        for dy in -radius..=radius {
            let remaining = radius * radius - dy * dy;
            let dx = isqrt(remaining.max(0) as u32) as i32;
            self.fill_rect(cx - dx, cy + dy, dx * 2 + 1, 1, rgb);
        }
    }

    pub fn draw_char(&mut self, x: i32, y: i32, byte: u8, rgb: u32, scale: i32) {
        if scale <= 0 {
            return;
        }
        let glyph = font::glyph(byte);
        for (row, bits) in glyph.iter().enumerate() {
            for col in 0..8 {
                if bits & (0x80 >> col) != 0 {
                    self.fill_rect(x + col * scale, y + row as i32 * scale, scale, scale, rgb);
                }
            }
        }
    }

    /// Draw ASCII text; `\n` advances one line. Returns the next y position.
    pub fn draw_text(&mut self, x: i32, y: i32, text: &str, rgb: u32, scale: i32) -> i32 {
        let line_height = 16 * scale;
        let mut cx = x;
        let mut cy = y;
        for byte in text.bytes() {
            if byte == b'\n' {
                cx = x;
                cy += line_height;
                continue;
            }
            self.draw_char(cx, cy, byte, rgb, scale);
            cx += 8 * scale;
        }
        cy + line_height
    }

    fn draw_line(&mut self, text: &str, x: i32, y: &mut i32, line_h: i32, rgb: u32) {
        self.draw_text(x, *y, text, rgb, 1);
        *y += line_h;
    }
}

fn lerp_rgb(a: u32, b: u32, t: u32) -> u32 {
    let channel = |shift: u32| -> u32 {
        let ca = (a >> shift) & 0xff;
        let cb = (b >> shift) & 0xff;
        (ca * (255 - t) + cb * t) / 255
    };
    let r = channel(16);
    let g = channel(8);
    let bl = channel(0);
    (r << 16) | (g << 8) | bl
}

/// Integer square root (no floating point in the boot path).
fn isqrt(value: u32) -> u32 {
    if value == 0 {
        return 0;
    }
    let mut x = value;
    let mut y = (x + 1) / 2;
    while y < x {
        x = y;
        y = (x + value / x) / 2;
    }
    x
}

/// Format name for log output (`X86BootInfo::framebuffer.pixel_format`).
pub fn format_name(pixel_format: u32) -> &'static str {
    match pixel_format {
        0 => "RGB32 (0x00RRGGBB)",
        1 => "BGR32 (0x00BBGGRR)",
        2 => "RGB565",
        _ => "unknown",
    }
}

/// Draw the complete M1 boot screen.
///
/// `rotation` is the *planned* native panel rotation from the kernel constant;
/// M1 draws unrotated on purpose (see `PANEL_ROTATION_DEGREES` in `main.rs`).
pub fn draw_boot_screen(
    screen: &mut Screen,
    info: &X86BootInfo,
    cr3: u64,
    usable_mib: u64,
    mapped_mib: u64,
    rotation: u32,
) {
    let width = screen.width() as i32;
    let height = screen.height() as i32;
    screen.gradient_background();

    // Top accent bar.
    screen.fill_rect(0, 0, width, 6, ACCENT);
    screen.fill_rect(0, height - 4, width, 4, ACCENT_DIM);

    let margin = if width >= 640 { 40 } else { 16 };
    let title_scale = if width >= 1000 {
        4
    } else if width >= 700 {
        3
    } else if width >= 480 {
        2
    } else {
        1
    };
    let logo_r = if height >= 900 { 56 } else { 44 };
    let logo_cx = margin + logo_r;
    let logo_cy = margin + logo_r;

    // Logo: accent ring, dark core, "R" glyph.
    screen.fill_circle(logo_cx, logo_cy, logo_r, ACCENT);
    screen.fill_circle(logo_cx, logo_cy, logo_r - 6, BG_BOTTOM);
    let r_scale = if logo_r >= 50 { 4 } else { 3 };
    let glyph_w = 8 * r_scale;
    let glyph_h = 16 * r_scale;
    screen.draw_text(
        logo_cx - glyph_w / 2,
        logo_cy - glyph_h / 2,
        "R",
        ACCENT,
        r_scale,
    );

    let text_x = logo_cx + logo_r + 24;
    screen.draw_text(text_x, margin, "rkos 0.2.0 (x86_64)", TITLE, title_scale);
    screen.draw_text(
        text_x,
        margin + 16 * title_scale + 8,
        "M1 bring-up: UEFI handoff -> long mode -> GOP",
        ACCENT,
        1,
    );

    let mut y = margin + (logo_r * 2).max(16 * title_scale + 40) + 24;
    screen.fill_rect(margin, y, width - margin * 2, 2, ACCENT_DIM);
    y += 18;

    let line_h = if height >= 700 { 26 } else { 22 };
    let mut line = LineBuf::new();

    line.clear();
    let _ = write!(
        line,
        "CPU   : x86_64 long mode | 2 MiB identity pages | CR3 0x{:016x}",
        cr3
    );
    screen.draw_line(line.as_str(), margin, &mut y, line_h, TEXT);

    line.clear();
    let _ = write!(
        line,
        "MEM   : {} MiB usable / {} MiB mapped | {} regions",
        usable_mib, mapped_mib, info.memory_map.count
    );
    screen.draw_line(line.as_str(), margin, &mut y, line_h, TEXT);

    line.clear();
    let _ = write!(
        line,
        "GOP   : {}x{}x32 | stride {} px | {}",
        info.framebuffer.width,
        info.framebuffer.height,
        info.framebuffer.stride,
        format_name(info.framebuffer.pixel_format)
    );
    screen.draw_line(line.as_str(), margin, &mut y, line_h, TEXT);

    line.clear();
    let _ = write!(
        line,
        "FB    : 0x{:016x} | {} KiB",
        info.framebuffer.base,
        info.framebuffer.size / 1024
    );
    screen.draw_line(line.as_str(), margin, &mut y, line_h, TEXT);

    line.clear();
    let _ = write!(
        line,
        "KERN  : 0x{:016x} + {} KiB",
        info.kernel_base,
        info.kernel_size / 1024
    );
    screen.draw_line(line.as_str(), margin, &mut y, line_h, TEXT);

    line.clear();
    if info.rsdp != 0 {
        let _ = write!(
            line,
            "ACPI  : RSDP 0x{:016x} (passed, not parsed in M1)",
            info.rsdp
        );
    } else {
        let _ = write!(line, "ACPI  : no RSDP provided");
    }
    screen.draw_line(line.as_str(), margin, &mut y, line_h, DIM);

    line.clear();
    let _ = write!(
        line,
        "BOOT  : UEFI => ExitBootServices => RDI BootInfo => kernel"
    );
    screen.draw_line(line.as_str(), margin, &mut y, line_h, TEXT);

    line.clear();
    let _ = write!(line, "SER   : COM1 0x3F8 | 115200 8N1 | log on host");
    screen.draw_line(line.as_str(), margin, &mut y, line_h, DIM);

    line.clear();
    let _ = write!(
        line,
        "PANEL : {} deg planned (P1/DE TODO, not applied in M1)",
        rotation
    );
    screen.draw_line(line.as_str(), margin, &mut y, line_h, WARN);

    line.clear();
    let _ = write!(line, "M1    : no input, no disk, no userland -- halted");
    screen.draw_line(line.as_str(), margin, &mut y, line_h, ACCENT);

    // Footer.
    let footer = "rkos x86_64 M1  |  serial log: COM1  |  halt";
    let footer_y = height - 30;
    screen.draw_text(margin, footer_y, footer, DIM, 1);
}
