//! Mouse pointer overlay.
//!
//! The pointer is a 12x19 arrow bitmap: a white body (`Color::hex(0xffffff)`)
//! with a one pixel black outline and a 50 % drop shadow one pixel down-right,
//! so it stays visible on the dark desktop as well as on bright title bars and
//! the help overlay. The WM draws it as the
//! very last overlay of a frame - after windows, taskbar and help - and every
//! pixel write is clipped silently at all four framebuffer edges.
//!
//! [`draw_shape`] selects the cursor for the current context (arrow, horizontal,
//! vertical or diagonal resize); [`draw`] is the plain arrow.
//!
//! [`draw`] can additionally paint the click ring: a small white ring with a
//! black outline that the WM shows for [`CLICK_RING_MS`] milliseconds after a
//! button press. The WM keeps the deadline; this module only knows how to
//! paint the ring once the caller decided it is still active.

use rkos_gfx::{Color, Framebuffer};

/// Width of the arrow bitmap in pixels.
pub const CURSOR_W: i32 = 12;
/// Height of the arrow bitmap in pixels.
pub const CURSOR_H: i32 = 19;
/// How long the click ring stays visible after a press, in milliseconds.
pub const CLICK_RING_MS: u64 = 150;
/// Radius of the white click ring in pixels.
pub const CLICK_RING_RADIUS: i32 = 4;

/// White body of the pointer.
pub const BODY_COLOR: Color = Color::hex(0xffffff);
/// Black one pixel outline of the pointer.
pub const OUTLINE_COLOR: Color = Color::hex(0x000000);
/// Drop shadow of the pointer: one pixel down-right, black at 50 % alpha.
pub const SHADOW_COLOR: Color = Color::rgba(0x00, 0x00, 0x00, 0x80);

const EMPTY: u8 = 0;
const OUTLINE: u8 = 1;
const BODY: u8 = 2;

/// The classic arrow cursor, top-left hotspot at `(0, 0)`.
///
/// `OUTLINE` cells form the one pixel contour, `BODY` cells the white fill and
/// `EMPTY` cells stay transparent so the desktop shimmers through.
const ARROW: [[u8; CURSOR_W as usize]; CURSOR_H as usize] = [
    [
        OUTLINE, EMPTY, EMPTY, EMPTY, EMPTY, EMPTY, EMPTY, EMPTY, EMPTY, EMPTY, EMPTY, EMPTY,
    ],
    [
        OUTLINE, OUTLINE, EMPTY, EMPTY, EMPTY, EMPTY, EMPTY, EMPTY, EMPTY, EMPTY, EMPTY, EMPTY,
    ],
    [
        OUTLINE, BODY, OUTLINE, EMPTY, EMPTY, EMPTY, EMPTY, EMPTY, EMPTY, EMPTY, EMPTY, EMPTY,
    ],
    [
        OUTLINE, BODY, BODY, OUTLINE, EMPTY, EMPTY, EMPTY, EMPTY, EMPTY, EMPTY, EMPTY, EMPTY,
    ],
    [
        OUTLINE, BODY, BODY, BODY, OUTLINE, EMPTY, EMPTY, EMPTY, EMPTY, EMPTY, EMPTY, EMPTY,
    ],
    [
        OUTLINE, BODY, BODY, BODY, BODY, OUTLINE, EMPTY, EMPTY, EMPTY, EMPTY, EMPTY, EMPTY,
    ],
    [
        OUTLINE, BODY, BODY, BODY, BODY, BODY, OUTLINE, EMPTY, EMPTY, EMPTY, EMPTY, EMPTY,
    ],
    [
        OUTLINE, BODY, BODY, BODY, BODY, BODY, BODY, OUTLINE, EMPTY, EMPTY, EMPTY, EMPTY,
    ],
    [
        OUTLINE, BODY, BODY, BODY, BODY, BODY, BODY, BODY, OUTLINE, EMPTY, EMPTY, EMPTY,
    ],
    [
        OUTLINE, BODY, BODY, BODY, BODY, BODY, BODY, BODY, BODY, OUTLINE, EMPTY, EMPTY,
    ],
    [
        OUTLINE, BODY, BODY, BODY, BODY, BODY, OUTLINE, OUTLINE, OUTLINE, OUTLINE, OUTLINE, EMPTY,
    ],
    [
        OUTLINE, BODY, BODY, OUTLINE, BODY, BODY, OUTLINE, EMPTY, EMPTY, EMPTY, EMPTY, EMPTY,
    ],
    [
        OUTLINE, BODY, OUTLINE, EMPTY, OUTLINE, BODY, BODY, OUTLINE, EMPTY, EMPTY, EMPTY, EMPTY,
    ],
    [
        OUTLINE, OUTLINE, EMPTY, EMPTY, OUTLINE, BODY, BODY, OUTLINE, EMPTY, EMPTY, EMPTY, EMPTY,
    ],
    [
        OUTLINE, EMPTY, EMPTY, EMPTY, EMPTY, OUTLINE, BODY, BODY, OUTLINE, EMPTY, EMPTY, EMPTY,
    ],
    [
        EMPTY, EMPTY, EMPTY, EMPTY, EMPTY, OUTLINE, BODY, BODY, OUTLINE, EMPTY, EMPTY, EMPTY,
    ],
    [
        EMPTY, EMPTY, EMPTY, EMPTY, EMPTY, EMPTY, OUTLINE, BODY, BODY, OUTLINE, EMPTY, EMPTY,
    ],
    [
        EMPTY, EMPTY, EMPTY, EMPTY, EMPTY, EMPTY, OUTLINE, BODY, BODY, OUTLINE, EMPTY, EMPTY,
    ],
    [
        EMPTY, EMPTY, EMPTY, EMPTY, EMPTY, EMPTY, EMPTY, OUTLINE, OUTLINE, EMPTY, EMPTY, EMPTY,
    ],
];

/// Context-dependent pointer shape.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Shape {
    /// The classic arrow.
    #[default]
    Arrow,
    /// Horizontal resize (left/right window edge).
    ResizeH,
    /// Vertical resize (top/bottom window edge).
    ResizeV,
    /// Diagonal resize (bottom-right corner).
    ResizeDiag,
}

/// Draw the pointer with its top-left hotspot at `(x, y)`.
///
/// When `click_ring` is set, the ring is painted first and the arrow on top of
/// it. All writes go through [`Framebuffer::set_pixel`]/`draw_circle` and are
/// therefore clipped at every edge; coordinates never overflow.
pub fn draw(fb: &mut Framebuffer, x: i32, y: i32, click_ring: bool) {
    draw_shape(fb, x, y, Shape::Arrow, click_ring);
}

/// Draw the pointer for a context-dependent [`Shape`].
///
/// The resize shapes are white double arrows with a black outline (and the
/// same 50 % drop shadow as the arrow), centred on the hotspot.
pub fn draw_shape(fb: &mut Framebuffer, x: i32, y: i32, shape: Shape, click_ring: bool) {
    if click_ring {
        draw_click_ring(fb, x, y);
    }
    match shape {
        Shape::Arrow => draw_arrow(fb, x, y),
        Shape::ResizeH => draw_resize_arrow(fb, x, y, true),
        Shape::ResizeV => draw_resize_arrow(fb, x, y, false),
        Shape::ResizeDiag => draw_diagonal_arrow(fb, x, y),
    }
}

/// The classic arrow with its drop shadow.
fn draw_arrow(fb: &mut Framebuffer, x: i32, y: i32) {
    // Soft drop shadow first: one pixel down-right, blended over whatever is
    // underneath so the arrow stays readable on bright title bars too.
    for (row, cells) in ARROW.iter().enumerate() {
        for (col, &cell) in cells.iter().enumerate() {
            if cell == EMPTY {
                continue;
            }
            let px = x.saturating_add(col as i32 + 1);
            let py = y.saturating_add(row as i32 + 1);
            if let Some(background) = fb.get_pixel(px, py) {
                let _ = fb.set_pixel(px, py, SHADOW_COLOR.blend_over(background));
            }
        }
    }
    for (row, cells) in ARROW.iter().enumerate() {
        for (col, &cell) in cells.iter().enumerate() {
            let color = match cell {
                OUTLINE => OUTLINE_COLOR,
                BODY => BODY_COLOR,
                _ => continue,
            };
            let px = x.saturating_add(col as i32);
            let py = y.saturating_add(row as i32);
            let _ = fb.set_pixel(px, py, color);
        }
    }
}

/// Double-headed resize arrow (horizontal or vertical), centred on `(x, y)`.
fn draw_resize_arrow(fb: &mut Framebuffer, x: i32, y: i32, horizontal: bool) {
    // Outline first (one pixel larger), then the white body on top.
    for (grow, color) in [(1i32, OUTLINE_COLOR), (0, BODY_COLOR)] {
        let half = 5 + grow;
        let thickness = 1 + grow;
        let head = 3 + grow;
        if horizontal {
            fb.fill_rect(
                x - half,
                y - thickness,
                2 * half + 1,
                2 * thickness + 1,
                color,
            );
            for i in 0..head {
                let spread = head - i;
                let left = x - half - i;
                let right = x + half + i;
                fb.fill_rect(left, y - spread, 1, 2 * spread + 1, color);
                fb.fill_rect(right, y - spread, 1, 2 * spread + 1, color);
            }
        } else {
            fb.fill_rect(
                x - thickness,
                y - half,
                2 * thickness + 1,
                2 * half + 1,
                color,
            );
            for i in 0..head {
                let spread = head - i;
                let top = y - half - i;
                let bottom = y + half + i;
                fb.fill_rect(x - spread, top, 2 * spread + 1, 1, color);
                fb.fill_rect(x - spread, bottom, 2 * spread + 1, 1, color);
            }
        }
    }
}

/// Diagonal resize arrow (bottom-right corner), centred on `(x, y)`.
fn draw_diagonal_arrow(fb: &mut Framebuffer, x: i32, y: i32) {
    for (grow, color) in [(1i32, OUTLINE_COLOR), (0, BODY_COLOR)] {
        let reach = 4 + grow;
        let spread = 1 + grow;
        for offset in -spread..=spread {
            fb.draw_line(
                x - reach + offset,
                y - reach + offset,
                x + reach + offset,
                y + reach + offset,
                color,
            );
        }
        // Rounded tips so the handle reads as a grab point.
        fb.fill_rect(x - reach - 1, y - reach - 1, 2 + grow, 2 + grow, color);
        fb.fill_rect(x + reach, y + reach, 2 + grow, 2 + grow, color);
    }
}

/// Draw only the click ring, centred on the pointer hotspot `(x, y)`.
///
/// The ring is two pixels thick: a white circle at [`CLICK_RING_RADIUS`] with a
/// black circle one pixel outside, so it remains readable on every background.
pub fn draw_click_ring(fb: &mut Framebuffer, x: i32, y: i32) {
    fb.draw_circle(x, y, CLICK_RING_RADIUS + 1, OUTLINE_COLOR);
    fb.draw_circle(x, y, CLICK_RING_RADIUS, BODY_COLOR);
}

/// Draw the pointer without a click ring (convenience for examples and apps).
pub fn draw_pointer(fb: &mut Framebuffer, x: i32, y: i32) {
    draw(fb, x, y, false);
}

/// Whether the bitmap cell at `(col, row)` is opaque.
///
/// Exposed for tests and tools that want to sanity check the bitmap without
/// duplicating the shape.
pub fn is_opaque(col: i32, row: i32) -> bool {
    if col < 0 || row < 0 || col >= CURSOR_W || row >= CURSOR_H {
        return false;
    }
    ARROW[row as usize][col as usize] != EMPTY
}

/// Colour of an opaque bitmap cell, or `None` when it is transparent.
pub fn cell_color(col: i32, row: i32) -> Option<Color> {
    if col < 0 || row < 0 || col >= CURSOR_W || row >= CURSOR_H {
        return None;
    }
    match ARROW[row as usize][col as usize] {
        OUTLINE => Some(OUTLINE_COLOR),
        BODY => Some(BODY_COLOR),
        _ => None,
    }
}
