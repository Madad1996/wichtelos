//! The "Symptom 7" chrome primitives: the Macintosh System 7 look after the
//! XFCE4/GTK3 theme by Molten Software.
//!
//! The original theme (`Symptom 7 Taller`, GPL-2.0) is a GTK3 + xfwm4 theme;
//! rkos has neither GTK nor xfwm4, so this module transfers its design
//! language into the software renderer:
//!
//! * 1 px black window frame on an off-white `#efe8ef` chrome,
//! * document interior white (`#ffffff`, the original `.view` colour),
//! * a 23 px title bar: `#cfc8ff` highlight on top, `#efe8ef` body,
//!   `#707070` stripes every other row in the middle and an `#a0a0d0` bottom
//!   edge; inactive windows keep the body but lose the stripes,
//! * a 13x13 close box at x+10 and a zoom box at the right edge, both with a
//!   1 px black frame, white fill and an inner zoom glyph,
//! * **no** drop shadow (System 7 had none),
//! * 1 px black frames / white faces for buttons and a dotted scroll trough
//!   reconstructed from `assets/scrollbg.png`.
//!
//! Geometry and colours below are the values measured from the upstream
//! `gtk.css`, `xfwm4/title-*.xpm`, `xfwm4/close-active.xpm` and the README
//! screenshots (see `build/agents/symptom7/orig/`).

use rkos_gfx::{Color, Framebuffer};

use crate::app::Rect;
use crate::theme::Palette;

/// Height of the top menu bar in pixels (same as the 1-bit look).
pub const MENU_BAR_H: i32 = 22;
/// Height of the title bar body (the 24 px WM band minus the 1 px rule).
pub const TITLEBAR_H: i32 = 23;
/// Edge length of the close/zoom boxes (`xfwm4` assets are 13x13).
pub const BOX: i32 = 13;
/// Distance between a title box and the title bar edge (`button_offset=10`).
pub const BOX_MARGIN: i32 = 10;
/// No drop shadow: System 7 windows are flat on the desktop.
pub const SHADOW: i32 = 0;
/// Width of a scroll bar in pixels.
pub const SCROLLBAR_W: i32 = 16;
/// Edge length of a scroll bar arrow box.
pub const ARROW_BOX: i32 = 16;
/// Default height of a dialog button.
pub const BUTTON_H: i32 = 24;

/// Fill a rectangle (clipped by the framebuffer).
pub fn fill(fb: &mut Framebuffer, rect: Rect, color: Color) {
    if rect.w > 0 && rect.h > 0 {
        fb.fill_rect(rect.x, rect.y, rect.w, rect.h, color);
    }
}

/// Draw a 1 px frame inside `rect` with `color`.
pub fn frame(fb: &mut Framebuffer, rect: Rect, color: Color) {
    if rect.w <= 0 || rect.h <= 0 {
        return;
    }
    fb.fill_rect(rect.x, rect.y, rect.w, 1, color);
    fb.fill_rect(rect.x, rect.bottom() - 1, rect.w, 1, color);
    fb.fill_rect(rect.x, rect.y, 1, rect.h, color);
    fb.fill_rect(rect.right() - 1, rect.y, 1, rect.h, color);
}

/// Draw the striped title bar background.
///
/// Active: original row order (highlight, 4 plain rows, 6 grey stripes,
/// bottom edge). Inactive: plain chrome without stripes, as requested for the
/// rkos implementation.
pub fn titlebar(fb: &mut Framebuffer, rect: Rect, palette: &Palette, active: bool) {
    if rect.w <= 0 || rect.h <= 0 {
        return;
    }
    let bg = palette.titlebar_bg(active);
    fill(fb, rect, bg);
    let height = rect.h.min(TITLEBAR_H).max(0);
    if height <= 0 {
        return;
    }
    // `#cfc8ff` highlight along the top edge of the original titlebar.
    fb.fill_rect(rect.x, rect.y, rect.w, 1, palette.grid);
    if active {
        // Six `#707070` stripes, one row on / one row off, matching the
        // upstream title-1-active.xpm (rows 6..16 of 23).
        let mut row = 5;
        while row <= 15 && row < height {
            fb.fill_rect(rect.x, rect.y + row, rect.w, 1, palette.text_dim);
            row += 2;
        }
    }
    // `#a0a0d0` bottom edge of the title body.
    if height >= 21 {
        fb.fill_rect(rect.x, rect.y + 20, rect.w, 1, palette.secondary);
    }
    // Hard 1 px separator between title bar and client, like xfwm4's bottom
    // frame row. The WM titlebar band is 24 px (23 body + 1 rule).
    if rect.h > TITLEBAR_H {
        fb.fill_rect(
            rect.x,
            rect.y + TITLEBAR_H,
            rect.w,
            (rect.h - TITLEBAR_H).min(1),
            palette.border,
        );
    }
}

/// The close box at the left end of a title bar.
pub fn close_box_rect(titlebar: Rect) -> Rect {
    let y = titlebar.y + ((TITLEBAR_H - BOX) / 2).max(0);
    Rect::new(titlebar.x + BOX_MARGIN, y, BOX, BOX)
}

/// The zoom box at the right end of a title bar.
pub fn zoom_box_rect(titlebar: Rect) -> Rect {
    let y = titlebar.y + ((TITLEBAR_H - BOX) / 2).max(0);
    Rect::new(titlebar.right() - BOX_MARGIN - BOX, y, BOX, BOX)
}

/// Empty close box: white square with a 1 px black frame; inverted on press.
pub fn close_box(fb: &mut Framebuffer, rect: Rect, palette: &Palette, pressed: bool) {
    if rect.w <= 0 || rect.h <= 0 {
        return;
    }
    fill(
        fb,
        rect,
        if pressed {
            palette.accent
        } else {
            palette.window
        },
    );
    frame(fb, rect, palette.border);
    if pressed {
        frame(fb, rect.inset(1), palette.window);
    }
}

/// Zoom box: framed square with a small centred square outline.
pub fn zoom_box(fb: &mut Framebuffer, rect: Rect, palette: &Palette, pressed: bool) {
    if rect.w <= 0 || rect.h <= 0 {
        return;
    }
    fill(
        fb,
        rect,
        if pressed {
            palette.accent
        } else {
            palette.window
        },
    );
    frame(fb, rect, palette.border);
    let glyph = if pressed {
        palette.window
    } else {
        palette.border
    };
    let size = (rect.w.min(rect.h) - 7).max(3);
    let inner = Rect::new(
        rect.x + (rect.w - size) / 2,
        rect.y + (rect.h - size) / 2,
        size,
        size,
    );
    frame(fb, inner, glyph);
}

/// One rectangular Symptom 7 button: white face, 1 px black frame and a black
/// label; pressing inverts to black on white, like the Macintosh default.
pub fn button(
    fb: &mut Framebuffer,
    rect: Rect,
    label: &str,
    pressed: bool,
    default: bool,
    palette: &Palette,
) {
    if rect.w <= 0 || rect.h <= 0 {
        return;
    }
    if pressed {
        fill(fb, rect, palette.accent);
    } else {
        fill(fb, rect, palette.window);
        frame(fb, rect, palette.border);
        if default && rect.w > 6 && rect.h > 6 {
            frame(fb, rect.inset(2), palette.border);
        }
    }
    let text_w = label.chars().count() as i32 * 8;
    let x = rect.x + ((rect.w - text_w) / 2).max(2);
    let y = rect.y + ((rect.h - 16) / 2).max(0);
    let fg = if pressed {
        palette.window
    } else {
        palette.text
    };
    let mut cx = x;
    for ch in label.bytes() {
        if cx + 8 > rect.right() - 1 {
            break;
        }
        fb.draw_char(cx, y, ch, fg);
        cx += 8;
    }
}

/// Reconstruct the original `assets/scrollbg.png`: `#dddddd` with `#777777`
/// dots on every fourth pixel (`x + y == 1 (mod 4)`).
pub fn dotted_trough(fb: &mut Framebuffer, rect: Rect) {
    if rect.w <= 0 || rect.h <= 0 {
        return;
    }
    fill(fb, rect, Color::rgb(0xdd, 0xdd, 0xdd));
    for y in rect.y..rect.bottom() {
        let mut x = rect.x + (1 - y).rem_euclid(4);
        while x < rect.right() {
            let _ = fb.set_pixel(x, y, Color::rgb(0x77, 0x77, 0x77));
            x += 4;
        }
    }
}

/// One 16 px scroll bar with arrow boxes at both ends and a dotted trough.
///
/// `thumb` is `(start, length)` in pixels relative to the track (the area
/// between the arrow boxes); the value is clamped so the thumb stays inside.
pub fn scrollbar(
    fb: &mut Framebuffer,
    rect: Rect,
    vertical: bool,
    thumb: (i32, i32),
    palette: &Palette,
) {
    if rect.w <= 0 || rect.h <= 0 {
        return;
    }
    fill(fb, rect, palette.window);
    frame(fb, rect, palette.border);

    let track;
    let thumb_rect;
    if vertical {
        let arrow = ARROW_BOX.min(rect.h / 2).max(0);
        let top = Rect::new(rect.x + 1, rect.y + 1, (rect.w - 2).max(0), arrow);
        let bottom = Rect::new(
            rect.x + 1,
            rect.bottom() - 1 - arrow,
            (rect.w - 2).max(0),
            arrow,
        );
        arrow_box(fb, top, Arrow::Up, palette);
        arrow_box(fb, bottom, Arrow::Down, palette);
        track = Rect::new(
            rect.x + 1,
            top.bottom(),
            (rect.w - 2).max(0),
            (bottom.y - top.bottom()).max(0),
        );
        let (start, len) = clamped_thumb(track.h, thumb);
        thumb_rect = Rect::new(track.x, track.y + start, track.w, len);
    } else {
        let arrow = ARROW_BOX.min(rect.w / 2).max(0);
        let left = Rect::new(rect.x + 1, rect.y + 1, arrow, (rect.h - 2).max(0));
        let right = Rect::new(
            rect.right() - 1 - arrow,
            rect.y + 1,
            arrow,
            (rect.h - 2).max(0),
        );
        arrow_box(fb, left, Arrow::Left, palette);
        arrow_box(fb, right, Arrow::Right, palette);
        track = Rect::new(
            left.right(),
            rect.y + 1,
            (right.x - left.right()).max(0),
            (rect.h - 2).max(0),
        );
        let (start, len) = clamped_thumb(track.w, thumb);
        thumb_rect = Rect::new(track.x + start, track.y, len, track.h);
    }
    dotted_trough(fb, track);
    fill(fb, thumb_rect, palette.window);
    frame(fb, thumb_rect, palette.border);
    // The original thumb keeps the dotted texture inside its frame.
    dotted_trough(fb, thumb_rect.inset(1));
    // Re-draw the frame after the trough texture, which otherwise covers it.
    frame(fb, thumb_rect, palette.border);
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
pub fn arrow_box(fb: &mut Framebuffer, rect: Rect, arrow: Arrow, palette: &Palette) {
    if rect.w <= 0 || rect.h <= 0 {
        return;
    }
    fill(fb, rect, palette.window);
    frame(fb, rect, palette.border);
    let cx = rect.x + rect.w / 2;
    let cy = rect.y + rect.h / 2;
    let size = 4;
    for step in 0..=size {
        match arrow {
            Arrow::Up => {
                fb.fill_rect(cx - step, cy - step, 1 + 2 * step, 1, palette.border);
            }
            Arrow::Down => {
                fb.fill_rect(cx - step, cy + step, 1 + 2 * step, 1, palette.border);
            }
            Arrow::Left => {
                fb.fill_rect(cx - step, cy - step, 1, 1 + 2 * step, palette.border);
            }
            Arrow::Right => {
                fb.fill_rect(cx + step, cy - step, 1, 1 + 2 * step, palette.border);
            }
        }
    }
}
