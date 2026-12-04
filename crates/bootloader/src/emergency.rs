//! Last-resort bootloader screen on the firmware (GOP) framebuffer.
//!
//! When the kernel cannot be handed over - a missing/invalid `system.rkos`, a
//! broken kernel ELF (`kernel segment is outside ...`, bad entry point), a
//! failed `ExitBootServices` - the UEFI console message alone is easy to miss.
//! This module paints a large, readable summary directly into the GOP
//! framebuffer before the bootloader falls back to the UEFI terminal.
//!
//! It owns a small 8x16 ASCII font as a byte table (no external assets, no
//! graphics crate) and only writes raw pixels. Failures are silent: if GOP is
//! unavailable (`BltOnly`) or the protocol cannot be opened, the UEFI console
//! still carries the message.

use core::ptr;

use uefi::boot::{self, OpenProtocolAttributes, OpenProtocolParams};
use uefi::proto::console::gop::{GraphicsOutput, PixelFormat};

#[path = "emergency_font.rs"]
mod font;

/// Glyph cell width in pixels.
const CELL_W: usize = 8;
/// Glyph cell height in pixels.
const CELL_H: usize = 16;

const BG: u32 = 0x000b_1018;
const ACCENT: u32 = 0x00ff_5555;
const TEXT: u32 = 0x00f2_f7ff;
const MUTED: u32 = 0x008b_a3bf;
const DIM: u32 = 0x0055_6a80;

/// Draw a large error screen for `reason` (also visible when the UEFI console
/// already scrolled). Does nothing when no linear GOP framebuffer exists.
pub fn report(reason: &str) {
    let Ok(handle) = boot::get_handle_for_protocol::<GraphicsOutput>() else {
        return;
    };
    let params = OpenProtocolParams {
        handle,
        agent: boot::image_handle(),
        controller: None,
    };
    // SAFETY: the GOP interface is only used here while boot services are
    // active; the bootloader never calls this after `ExitBootServices`.
    let mut gop = match unsafe {
        boot::open_protocol::<GraphicsOutput>(params, OpenProtocolAttributes::GetProtocol)
    } {
        Ok(gop) => gop,
        Err(_) => return,
    };
    let mode = gop.current_mode_info();
    let format = match mode.pixel_format() {
        PixelFormat::Rgb => PixelFormat::Rgb,
        PixelFormat::Bgr => PixelFormat::Bgr,
        // `BltOnly`: no linear framebuffer to paint into.
        _ => return,
    };
    let (width, height) = mode.resolution();
    let stride = mode.stride();
    if width < 320 || height < 200 || stride < width {
        return;
    }
    let mut frame = gop.frame_buffer();
    let words = frame.size() / 4;
    if words == 0 {
        return;
    }
    let visible = stride.saturating_mul(height).min(words);
    let mut surface = Surface {
        base: frame.as_mut_ptr() as *mut u32,
        words: visible,
        width,
        height,
        stride,
        format,
    };

    let margin: usize = 32;
    surface.fill(0, 0, width, height, BG);
    surface.fill(0, 0, width, 10, ACCENT);

    let title_scale: usize = if width >= 1024 { 3 } else { 2 };
    let body_scale: usize = if width >= 640 { 2 } else { 1 };
    let body_width = width.saturating_sub(margin.saturating_mul(2));

    let mut y = margin;
    y = surface.wrap(
        margin,
        y,
        body_width,
        "rkos: Start fehlgeschlagen",
        ACCENT,
        title_scale,
    );
    y = y.saturating_add(8);
    surface.fill(margin, y, body_width, 2, ACCENT);
    y = y.saturating_add(20);
    let _ = surface.wrap(margin, y, body_width, reason, TEXT, body_scale);

    // Keep the UEFI console hint close to the error, not buried in a footer.
    let footer_y = height.saturating_sub(margin).saturating_sub(CELL_H);
    surface.draw_text(
        margin,
        footer_y,
        "UEFI-Konsole und serielles Log bleiben aktiv.",
        MUTED,
        1,
    );
    surface.draw_text(
        margin,
        footer_y.saturating_add(CELL_H),
        "Kernel wurde nicht gestartet.",
        DIM,
        1,
    );
}

/// Minimal pixel surface over the GOP linear framebuffer.
struct Surface {
    base: *mut u32,
    /// Usable number of 32-bit words (clamped to the firmware buffer size).
    words: usize,
    width: usize,
    height: usize,
    stride: usize,
    format: PixelFormat,
}

impl Surface {
    /// Write one pixel; clips to the visible area and the reported buffer.
    fn pixel(&mut self, x: usize, y: usize, rgb: u32) {
        if x >= self.width || y >= self.height {
            return;
        }
        let index = y.saturating_mul(self.stride).saturating_add(x);
        if index >= self.words {
            return;
        }
        let value = match self.format {
            // GOP "Rgb" means the bytes are R,G,B,X; as a little-endian word
            // that is 0xXXBBGGRR, so red and blue must be swapped.
            PixelFormat::Rgb => {
                ((rgb & 0x0000_00ff) << 16)
                    | (rgb & 0x0000_ff00)
                    | ((rgb & 0x00ff_0000) >> 16)
            }
            // GOP "Bgr" = B,G,R,X bytes = 0xXXRRGGBB word.
            _ => rgb & 0x00ff_ffff,
        };
        // SAFETY: `index` was bounds-checked against the firmware buffer.
        unsafe { ptr::write_volatile(self.base.add(index), value) };
    }

    fn fill(&mut self, x: usize, y: usize, width: usize, height: usize, rgb: u32) {
        let right = x.saturating_add(width).min(self.width);
        let bottom = y.saturating_add(height).min(self.height);
        let mut row = y;
        while row < bottom {
            let mut col = x;
            while col < right {
                self.pixel(col, row, rgb);
                col += 1;
            }
            row += 1;
        }
    }

    fn draw_text(&mut self, x: usize, y: usize, text: &str, rgb: u32, scale: usize) {
        let scale = scale.max(1);
        let mut cursor = x;
        for &byte in text.as_bytes() {
            self.draw_char(cursor, y, byte, rgb, scale);
            cursor = cursor.saturating_add(CELL_W.saturating_mul(scale));
        }
    }

    fn draw_char(&mut self, x: usize, y: usize, byte: u8, rgb: u32, scale: usize) {
        let glyph = font::glyph(byte);
        for (row, bits) in glyph.iter().enumerate() {
            for col in 0..CELL_W {
                if *bits & (0x80 >> col) == 0 {
                    continue;
                }
                for dy in 0..scale {
                    for dx in 0..scale {
                        self.pixel(
                            x.saturating_add(col.saturating_mul(scale)).saturating_add(dx),
                            y.saturating_add(row.saturating_mul(scale)).saturating_add(dy),
                            rgb,
                        );
                    }
                }
            }
        }
    }

    /// Word-wrapped paragraph; returns the y coordinate after the last line.
    fn wrap(
        &mut self,
        x0: usize,
        y0: usize,
        max_width: usize,
        text: &str,
        rgb: u32,
        scale: usize,
    ) -> usize {
        let scale = scale.max(1);
        let cell_w = CELL_W.saturating_mul(scale);
        let line_h = CELL_H.saturating_mul(scale).saturating_add(8);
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
                    let word_width = word.len().saturating_mul(cell_w);
                    if x > x0 && x.saturating_add(word_width) > right {
                        x = x0;
                        y = y.saturating_add(line_h);
                    }
                    for &byte in word {
                        if x.saturating_add(cell_w) > right {
                            x = x0;
                            y = y.saturating_add(line_h);
                        }
                        self.draw_char(x, y, byte, rgb, scale);
                        x = x.saturating_add(cell_w);
                    }
                }
            }
        }
        y.saturating_add(line_h)
    }
}
