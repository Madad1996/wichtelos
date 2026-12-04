//! UI text layer.
//!
//! Per user decision the desktop uses the classic **8x16 bitmap font** again
//! (only the terminal grid used it before); the TTF renderer is paused. This
//! module stays as the single place for UI label geometry.

use rkos_gfx::{Color, Framebuffer};

/// Bitmap glyph advance in pixels.
pub const CHAR_W: i32 = 8;
/// Bitmap glyph height in pixels.
pub const CHAR_H: i32 = 16;

/// Draw one UI label (bitmap font, top-left at `x`/`top`).
pub fn text(fb: &mut Framebuffer, x: i32, top: i32, value: &str, _size: f32, color: Color) {
    fb.draw_text(x, top, value, color);
}

/// Width of a label in pixels.
pub fn width(value: &str, _size: f32) -> i32 {
    value.chars().count() as i32 * CHAR_W
}

/// Height of one line.
pub fn line_height(_size: f32) -> i32 {
    CHAR_H
}

/// Centred x for a label inside `[left, right]`.
pub fn centered_x(value: &str, size: f32, left: i32, right: i32) -> i32 {
    left + ((right - left) - width(value, size)) / 2
}

/// Top y for a vertically centred label in `[top, bottom]`.
pub fn centered_baseline(_size: f32, top: i32, bottom: i32) -> i32 {
    top + (bottom - top - CHAR_H) / 2
}
