//! The 1-bit "System 7" chrome primitives.
//!
//! Everything in this module draws with exactly two colours: opaque black
//! lines/text on white surfaces. It is deliberately independent of
//! [`crate::theme::Palette`]: the window manager only calls into it while
//! [`rkos_theme::Palette::system7`] is active, so the Material themes stay
//! untouched.
//!
//! The shapes follow the Mac OS 7 look:
//!
//! * hard 1px black frames, no rounded corners, no gradients,
//! * striped title bars (solid black stripes when active, paler when not),
//! * an empty close box on the left and a zoom box on the right,
//! * a hard black drop shadow offset by two pixels,
//! * a 22px menu bar with menu titles and a clock,
//! * rectangular buttons that invert while pressed,
//! * double-line dialogs and 16px scroll bars with arrow boxes.

use rkos_gfx::{Color, Framebuffer};

use crate::app::Rect;

/// Height of the top menu bar in pixels.
pub const MENU_BAR_H: i32 = 22;
/// Edge length of the close/zoom boxes.
pub const BOX: i32 = 11;
/// Distance between a title box and the title bar edge.
pub const BOX_MARGIN: i32 = 5;
/// Width of a scroll bar in pixels.
pub const SCROLLBAR_W: i32 = 16;
/// Edge length of a scroll bar arrow box.
pub const ARROW_BOX: i32 = 16;
/// Hard shadow offset of every window.
pub const SHADOW: i32 = 2;
/// Default height of a dialog button.
pub const BUTTON_H: i32 = 24;

/// Opaque black.
pub const BLACK: Color = Color::rgb(0x00, 0x00, 0x00);
/// Opaque white.
pub const WHITE: Color = Color::rgb(0xff, 0xff, 0xff);

/// Fill a rectangle (clipped by the framebuffer).
pub fn fill(fb: &mut Framebuffer, rect: Rect, color: Color) {
    if rect.w > 0 && rect.h > 0 {
        fb.fill_rect(rect.x, rect.y, rect.w, rect.h, color);
    }
}

/// Draw a 1px black frame inside `rect`.
pub fn frame(fb: &mut Framebuffer, rect: Rect) {
    if rect.w <= 0 || rect.h <= 0 {
        return;
    }
    fb.fill_rect(rect.x, rect.y, rect.w, 1, BLACK);
    fb.fill_rect(rect.x, rect.bottom() - 1, rect.w, 1, BLACK);
    fb.fill_rect(rect.x, rect.y, 1, rect.h, BLACK);
    fb.fill_rect(rect.right() - 1, rect.y, 1, rect.h, BLACK);
}

/// Draw a double frame: a black line at the edge and another one two pixels
/// inside, with a white gap between them. This is the classic dialog frame.
pub fn double_frame(fb: &mut Framebuffer, rect: Rect) {
    frame(fb, rect);
    if rect.w > 4 && rect.h > 4 {
        frame(fb, rect.inset(2));
    }
}

/// Fill `rect` with a 50 % black/white checkerboard.
pub fn dither(fb: &mut Framebuffer, rect: Rect) {
    if rect.w <= 0 || rect.h <= 0 {
        return;
    }
    fill(fb, rect, WHITE);
    for y in rect.y..rect.bottom() {
        let mut x = rect.x + (y & 1);
        while x < rect.right() {
            let _ = fb.set_pixel(x, y, BLACK);
            x += 2;
        }
    }
}

/// Checkerboard over the current content (leaves the white pixels as they are).
pub fn dither_over(fb: &mut Framebuffer, rect: Rect) {
    for y in rect.y..rect.bottom() {
        let mut x = rect.x + (y & 1);
        while x < rect.right() {
            let _ = fb.set_pixel(x, y, BLACK);
            x += 2;
        }
    }
}

/// The striped title bar background: white with black horizontal lines.
///
/// The active window uses a line every two rows (50 % coverage). An inactive
/// window is drawn paler with a line every four rows.
pub fn striped_title(fb: &mut Framebuffer, rect: Rect, active: bool) {
    if rect.w <= 0 || rect.h <= 0 {
        return;
    }
    fill(fb, rect, WHITE);
    let step = if active { 2 } else { 4 };
    let mut y = rect.y + 1;
    while y < rect.bottom() {
        fb.fill_rect(rect.x, y, rect.w, 1, BLACK);
        y += step;
    }
}

/// The close box at the left end of a title bar (inside the border).
pub fn close_box_rect(titlebar: Rect) -> Rect {
    let y = titlebar.y + ((titlebar.h - BOX) / 2).max(0);
    Rect::new(titlebar.x + BOX_MARGIN, y, BOX, BOX)
}

/// The zoom box at the right end of a title bar (inside the border).
pub fn zoom_box_rect(titlebar: Rect) -> Rect {
    let y = titlebar.y + ((titlebar.h - BOX) / 2).max(0);
    Rect::new(titlebar.right() - BOX_MARGIN - BOX, y, BOX, BOX)
}

/// Empty close box: a white square with a 1px black frame. `pressed` inverts it.
pub fn close_box(fb: &mut Framebuffer, rect: Rect, pressed: bool) {
    if rect.w <= 0 || rect.h <= 0 {
        return;
    }
    fill(fb, rect, if pressed { BLACK } else { WHITE });
    frame(fb, rect);
    if pressed {
        // Keep the frame visible against the inverted fill.
        frame(fb, rect.inset(1));
    }
}

/// Zoom box: a white square with a frame and a small centred square outline.
pub fn zoom_box(fb: &mut Framebuffer, rect: Rect, pressed: bool) {
    if rect.w <= 0 || rect.h <= 0 {
        return;
    }
    fill(fb, rect, if pressed { BLACK } else { WHITE });
    frame(fb, rect);
    let glyph = if pressed { WHITE } else { BLACK };
    let size = (rect.w.min(rect.h) - 6).max(3);
    let inner = Rect::new(
        rect.x + (rect.w - size) / 2,
        rect.y + (rect.h - size) / 2,
        size,
        size,
    );
    fb.fill_rect(inner.x, inner.y, inner.w, 1, glyph);
    fb.fill_rect(inner.x, inner.bottom() - 1, inner.w, 1, glyph);
    fb.fill_rect(inner.x, inner.y, 1, inner.h, glyph);
    fb.fill_rect(inner.right() - 1, inner.y, 1, inner.h, glyph);
}

/// One rectangular System 7 button.
///
/// Unpressed: white face, 1px black frame, black label. Pressed: black face,
/// white label (the "invert while pressing" behaviour). `default` adds the
/// second inner line of a default button.
pub fn button(fb: &mut Framebuffer, rect: Rect, label: &str, pressed: bool, default: bool) -> Rect {
    if rect.w <= 0 || rect.h <= 0 {
        return rect;
    }
    if pressed {
        fill(fb, rect, BLACK);
    } else {
        fill(fb, rect, WHITE);
        frame(fb, rect);
        if default && rect.w > 6 && rect.h > 6 {
            frame(fb, rect.inset(2));
        }
    }
    let text_w = label.chars().count() as i32 * 8;
    let x = rect.x + ((rect.w - text_w) / 2).max(2);
    let y = rect.y + ((rect.h - 16) / 2).max(0);
    let mut cx = x;
    for ch in label.bytes() {
        if cx + 8 > rect.right() - 1 {
            break;
        }
        fb.draw_char(cx, y, ch, if pressed { WHITE } else { BLACK });
        cx += 8;
    }
    rect
}

/// A complete double-line dialog: hard shadow, double frame, striped title
/// strip, message area and optional OK/Cancel buttons.
///
/// Returns the two button rectangles `(ok, cancel)`; `None` when the dialog is
/// too small to carry buttons.
#[allow(clippy::too_many_arguments)]
pub fn dialog(
    fb: &mut Framebuffer,
    rect: Rect,
    title: &str,
    message: &str,
    ok: &str,
    cancel: &str,
    pressed: Option<bool>,
) -> Option<(Rect, Rect)> {
    if rect.w <= 0 || rect.h <= 0 {
        return None;
    }
    // Hard shadow first, then the white body.
    fill(
        fb,
        Rect::new(rect.x + SHADOW, rect.y + SHADOW, rect.w, rect.h),
        BLACK,
    );
    fill(fb, rect, WHITE);
    double_frame(fb, rect);

    let inner = rect.inset(3);
    let title_h = 20.min(inner.h);
    let title_rect = Rect::new(inner.x, inner.y, inner.w, title_h);
    if title_rect.h > 0 {
        striped_title(fb, title_rect, true);
        // Clear the striped background behind the title text, like the real
        // title bar does for its window title.
        let text_w = title.chars().count() as i32 * 8;
        let label = Rect::new(
            title_rect.x + ((title_rect.w - text_w) / 2 - 4).max(2),
            title_rect.y,
            text_w + 8,
            title_rect.h,
        );
        fill(fb, label, WHITE);
        let mut x = label.x + 4;
        let y = label.y + (label.h - 16) / 2;
        for ch in title.bytes() {
            if x + 8 > label.right() {
                break;
            }
            fb.draw_char(x, y, ch, BLACK);
            x += 8;
        }
        fb.fill_rect(inner.x, title_rect.bottom(), inner.w, 1, BLACK);
    }

    // Message lines, clipped to the body.
    let body = Rect::new(
        inner.x,
        title_rect.bottom() + 1,
        inner.w,
        (inner.h - title_h - 1).max(0),
    );
    let mut y = body.y + 8;
    for line in message.lines() {
        if y + 16 > body.bottom() {
            break;
        }
        let mut x = body.x + 12;
        for ch in line.bytes() {
            if x + 8 > body.right() - 8 {
                break;
            }
            fb.draw_char(x, y, ch, BLACK);
            x += 8;
        }
        y += 18;
    }

    let (ok_rect, cancel_rect) = dialog_button_rects(rect, ok)?;
    button(fb, ok_rect, ok, pressed == Some(true), true);
    button(fb, cancel_rect, cancel, pressed == Some(false), false);
    Some((ok_rect, cancel_rect))
}

/// The `(OK, Abbrechen)` button rectangles of a dialog drawn with [`dialog`].
///
/// `None` when the dialog is too small to carry buttons.
pub fn dialog_button_rects(rect: Rect, ok: &str) -> Option<(Rect, Rect)> {
    if rect.w <= 0 || rect.h <= 0 {
        return None;
    }
    let inner = rect.inset(3);
    let title_h = 20.min(inner.h);
    let body_top = inner.y + title_h + 1;
    let body_h = (inner.h - title_h - 1).max(0);
    if inner.w < 200 || body_h < 100 {
        return None;
    }
    let button_w = 84.max(ok.chars().count() as i32 * 8 + 20);
    let gap = 12;
    let total = 2 * button_w + gap;
    let x = inner.right() - 12 - total;
    let by = body_top + body_h - BUTTON_H - 12;
    if x < inner.x {
        return None;
    }
    Some((
        Rect::new(x, by, button_w, BUTTON_H),
        Rect::new(x + button_w + gap, by, button_w, BUTTON_H),
    ))
}

/// One 16px scroll bar with arrow boxes at both ends and a dithered thumb.
///
/// `thumb` is `(start, length)` in pixels relative to the track (the area
/// between the arrow boxes); the value is clamped so the thumb always stays
/// inside the track.
pub fn scrollbar(fb: &mut Framebuffer, rect: Rect, vertical: bool, thumb: (i32, i32)) {
    if rect.w <= 0 || rect.h <= 0 {
        return;
    }
    fill(fb, rect, WHITE);
    frame(fb, rect);

    if vertical {
        let arrow = ARROW_BOX.min(rect.h / 2).max(0);
        let top = Rect::new(rect.x + 1, rect.y + 1, (rect.w - 2).max(0), arrow);
        let bottom = Rect::new(
            rect.x + 1,
            rect.bottom() - 1 - arrow,
            (rect.w - 2).max(0),
            arrow,
        );
        arrow_box(fb, top, Arrow::Up);
        arrow_box(fb, bottom, Arrow::Down);
        let track = Rect::new(
            rect.x + 1,
            top.bottom(),
            (rect.w - 2).max(0),
            (bottom.y - top.bottom()).max(0),
        );
        let (start, len) = clamped_thumb(track.h, thumb);
        let thumb_rect = Rect::new(track.x, track.y + start, track.w, len);
        dither(fb, track);
        fill(fb, thumb_rect, WHITE);
        frame(fb, thumb_rect);
        dither_over(fb, thumb_rect.inset(1));
    } else {
        let arrow = ARROW_BOX.min(rect.w / 2).max(0);
        let left = Rect::new(rect.x + 1, rect.y + 1, arrow, (rect.h - 2).max(0));
        let right = Rect::new(
            rect.right() - 1 - arrow,
            rect.y + 1,
            arrow,
            (rect.h - 2).max(0),
        );
        arrow_box(fb, left, Arrow::Left);
        arrow_box(fb, right, Arrow::Right);
        let track = Rect::new(
            left.right(),
            rect.y + 1,
            (right.x - left.right()).max(0),
            (rect.h - 2).max(0),
        );
        let (start, len) = clamped_thumb(track.w, thumb);
        let thumb_rect = Rect::new(track.x + start, track.y, len, track.h);
        dither(fb, track);
        fill(fb, thumb_rect, WHITE);
        frame(fb, thumb_rect);
        dither_over(fb, thumb_rect.inset(1));
    }
}

fn clamped_thumb(track: i32, thumb: (i32, i32)) -> (i32, i32) {
    if track <= 0 {
        return (0, 0);
    }
    let len = thumb.1.clamp(ARROW_BOX.min(track).max(4), track);
    let start = thumb.0.clamp(0, track - len);
    (start, len)
}

/// Direction of a scroll bar arrow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arrow {
    Up,
    Down,
    Left,
    Right,
}

/// One arrow box: framed white square with a solid black triangle.
pub fn arrow_box(fb: &mut Framebuffer, rect: Rect, arrow: Arrow) {
    if rect.w <= 0 || rect.h <= 0 {
        return;
    }
    fill(fb, rect, WHITE);
    frame(fb, rect);
    let cx = rect.x + rect.w / 2;
    let cy = rect.y + rect.h / 2;
    let size = 4;
    for step in 0..=size {
        match arrow {
            Arrow::Up => {
                fb.fill_rect(cx - step, cy - step, 1 + 2 * step, 1, BLACK);
            }
            Arrow::Down => {
                fb.fill_rect(cx - step, cy + step, 1 + 2 * step, 1, BLACK);
            }
            Arrow::Left => {
                fb.fill_rect(cx - step, cy - step, 1, 1 + 2 * step, BLACK);
            }
            Arrow::Right => {
                fb.fill_rect(cx + step, cy - step, 1, 1 + 2 * step, BLACK);
            }
        }
        if step == size {
            break;
        }
    }
}

/// Number of black pixels in `rect` (test/diagnostic helper).
pub fn black_pixels(fb: &Framebuffer, rect: Rect) -> usize {
    let mut count = 0;
    for y in rect.y..rect.bottom() {
        for x in rect.x..rect.right() {
            if fb.get_pixel(x, y) == Some(BLACK) {
                count += 1;
            }
        }
    }
    count
}
