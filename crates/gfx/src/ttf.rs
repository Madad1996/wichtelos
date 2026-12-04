//! TrueType text rendering for rkos (embedded Inter, SIL OFL).
//!
//! Rasterizes glyph outlines with `ab_glyph` (no_std + libm) and blends the
//! antialiased coverage into any [`crate::Framebuffer`]. Intended for UI text
//! (titles, menus, labels); the terminal keeps its fixed-cell bitmap font
//! because a monospace grid needs uniform advances.
//!
//! Font data is embedded at compile time; no filesystem access is required.
//!
//! **Not wired into the UI/character path right now**: the user decision is to
//! keep the old 8x16 bitmap font active; this module stays available for later.

use ab_glyph::{Font, FontRef, Glyph, PxScale, ScaleFont};
use core::sync::atomic::{AtomicBool, Ordering};

use crate::Color;
use crate::Framebuffer;

/// Embedded Inter Regular (SIL Open Font License 1.1).
static FONT_DATA: &[u8] = include_bytes!("../assets/inter.ttf");

static INITIALIZED: AtomicBool = AtomicBool::new(false);
static mut FONT: Option<FontRef<'static>> = None;

fn font() -> &'static FontRef<'static> {
    if !INITIALIZED.load(Ordering::Acquire) {
        let parsed = FontRef::try_from_slice(FONT_DATA).expect("embedded Inter font");
        // SAFETY: single-threaded userland; written exactly once before the
        // release store that publishes it.
        unsafe {
            *core::ptr::addr_of_mut!(FONT) = Some(parsed);
        }
        INITIALIZED.store(true, Ordering::Release);
    }
    // SAFETY: initialized above with a static-lifetime font.
    unsafe { (*core::ptr::addr_of!(FONT)).as_ref().expect("font") }
}

fn scale_factor(font: &FontRef<'static>, px_size: f32) -> f32 {
    let upem = font.units_per_em().unwrap_or(1000.0);
    px_size / upem
}

/// Height of one text line for `px_size`.
pub fn line_height(px_size: f32) -> i32 {
    let font = font();
    let k = scale_factor(font, px_size);
    let height = font.ascent_unscaled() - font.descent_unscaled() + font.line_gap_unscaled();
    libm::ceilf(height * k) as i32
}

/// Ascent above the baseline for `px_size` (positive, in pixels).
pub fn ascent(px_size: f32) -> i32 {
    let font = font();
    libm::ceilf(font.ascent_unscaled() * scale_factor(font, px_size)) as i32
}

/// Advance width of `text` at `px_size`, in pixels.
pub fn text_width(text: &str, px_size: f32) -> i32 {
    let font = font();
    let k = scale_factor(font, px_size);
    let scaled = font.as_scaled(px_size);
    let mut width = 0.0f32;
    let mut previous: Option<ab_glyph::GlyphId> = None;
    for ch in text.chars() {
        let id = scaled.glyph_id(ch).into();
        if let Some(previous) = previous {
            width += font.kern_unscaled(previous, id) * k;
        }
        width += font.h_advance_unscaled(id) * k;
        previous = Some(id);
    }
    libm::ceilf(width) as i32
}

/// Draw `text` with the embedded Inter font.
///
/// `x`/`y` describe the **baseline origin** (left end of the baseline). The
/// function blends antialiased coverage over the existing pixels, clipped to
/// the framebuffer bounds.
pub fn draw_text(fb: &mut Framebuffer, x: i32, y: i32, text: &str, px_size: f32, color: Color) {
    let font = font();
    let k = scale_factor(font, px_size);
    let scale = PxScale::from(px_size);
    let mut pen_x = x as f32;
    let mut previous: Option<ab_glyph::GlyphId> = None;

    for ch in text.chars() {
        let id: ab_glyph::GlyphId = font.as_scaled(px_size).glyph_id(ch).into();
        if let Some(previous) = previous {
            pen_x += font.kern_unscaled(previous, id) * k;
        }
        let glyph = Glyph {
            id,
            scale,
            position: ab_glyph::point(pen_x, y as f32),
        };
        if let Some(outline) = font.outline_glyph(glyph) {
            let bounds = outline.px_bounds();
            let origin_x = bounds.min.x;
            let origin_y = bounds.min.y;
            outline.draw(|gx, gy, coverage| {
                let px = origin_x as i32 + gx as i32;
                let py = origin_y as i32 + gy as i32;
                let existing = match fb.get_pixel(px, py) {
                    Some(value) => value,
                    None => return,
                };
                let blended = blend(existing, color, coverage);
                fb.set_pixel(px, py, blended);
            });
        }
        pen_x += font.h_advance_unscaled(id) * k;
        previous = Some(id);
    }
}

fn blend(background: Color, foreground: Color, coverage: f32) -> Color {
    let alpha = coverage.clamp(0.0, 1.0);
    let mix = |bg: u8, fg: u8| -> u8 {
        libm::roundf(bg as f32 + (fg as f32 - bg as f32) * alpha) as u8
    };
    Color {
        r: mix(background.r, foreground.r),
        g: mix(background.g, foreground.g),
        b: mix(background.b, foreground.b),
        a: 255,
    }
}
