//! Application contract and shared geometry types.
use alloc::sync::Arc;
use alloc::vec::Vec;

use rkos_gfx::{Color, Framebuffer};

use crate::theme::Palette;
use rkos_terminal::Key;

/// Axis-aligned rectangle in screen pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }

    pub fn right(&self) -> i32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> i32 {
        self.y + self.h
    }

    pub fn contains(&self, px: i32, py: i32) -> bool {
        px >= self.x && py >= self.y && px < self.right() && py < self.bottom()
    }

    pub fn inset(&self, by: i32) -> Rect {
        Rect::new(
            self.x + by,
            self.y + by,
            (self.w - 2 * by).max(0),
            (self.h - 2 * by).max(0),
        )
    }

    pub fn clip(&self, other: &Rect) -> Rect {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let r = self.right().min(other.right());
        let b = self.bottom().min(other.bottom());
        Rect::new(x, y, (r - x).max(0), (b - y).max(0))
    }
}

/// Identifier a window uses to address its app instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AppId(pub u32);

/// One desktop application.
///
/// The window manager owns the window frame (title bar, focus, borders) and
/// calls back into the app to paint its client area.
pub trait App {
    /// Title shown in the title bar and taskbar.
    fn title(&self) -> &str;

    /// Update the title (surface clients use `SET_TITLE`).
    fn set_title(&mut self, _title: &str) {}
    /// Desired client size in pixels (the WM may clamp it to the screen).
    fn preferred_size(&self) -> (i32, i32) {
        (560, 360)
    }
    /// Paint the client area. The framebuffer origin is the window content
    /// origin: draw at (0, 0) .. (rect.w, rect.h).
    fn draw(&mut self, fb: &mut Framebuffer, rect: Rect, palette: &Palette);
    /// Handle a key press while this window has focus.
    fn key(&mut self, key: Key) -> KeyOutcome {
        let _ = key;
        KeyOutcome::Ignored
    }
    /// Called when the window is resized.
    fn resize(&mut self, width: i32, height: i32) {
        let _ = (width, height);
    }

    /// Whether the app paints with its own colours instead of the passed
    /// [`Palette`].
    ///
    /// Surface clients render into their own buffer with their own theme, so
    /// the DE cannot assume `palette.window`/`palette.text`. In the 1-bit
    /// System 7 look the window manager thresholds such a client area to black
    /// and white; regular [`App`] implementations leave this `false`.
    fn paints_own_palette(&self) -> bool {
        false
    }

    /// Whether the app needs a redraw even without input (animation).
    ///
    /// The kernel uses this to keep the desktop loop dirty while a game or
    /// other animated app is focused. Defaults to `false`.
    fn wants_animation(&self) -> bool {
        false
    }

    /// Kernel-supplied binary data, e.g. a ROM read from the initramfs.
    ///
    /// The slice is only valid for the duration of the call; the app must copy
    /// what it needs. Defaults to ignoring the data.
    fn set_data(&mut self, data: &[u8]) {
        let _ = data;
    }

    /// Optional fast path: opaque client pixels the WM may copy directly to
    /// the scanout buffer during present.
    ///
    /// Return `Some` only when the surface fills `rect` completely and is
    /// opaque (XRGB8888). The WM still checks stacking, the pointer and open
    /// menus before using it, and falls back to [`App::draw`] otherwise.
    fn direct_surface(&mut self, _rect: Rect, _palette: &Palette) -> Option<DirectSurface> {
        None
    }
}

/// Opaque client pixels that the WM may present without a backbuffer copy.
///
/// A surface client (shared-memory window) can hand these over from
/// [`App::direct_surface`]. The WM copies the rows straight into the scanout
/// buffer during present, so the 1 MiB window is not first composited into the
/// backbuffer and then diffed again. The WM only uses it when the window is
/// topmost, fully covers `rect`, and nothing (pointer, menu, dialog) is drawn
/// over it.
#[derive(Clone)]
pub struct DirectSurface {
    /// Destination rectangle in screen coordinates (the window client area).
    pub rect: Rect,
    /// Visible source width in pixels.
    pub width: usize,
    /// Visible source height in pixels.
    pub height: usize,
    /// Source row stride in pixels.
    pub stride: usize,
    /// Source pixels (`0x00RRGGBB`), shared with the client.
    pub pixels: Arc<Vec<u32>>,
}

/// Result of an app handling a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyOutcome {
    /// The app consumed the key.
    Handled,
    /// The app does not care; the WM may use it (e.g. window switching).
    Ignored,
    /// The app asks the WM to close its window.
    Close,
}

/// Helper: fill a rect with a colour, clipped to the framebuffer.
pub fn fill(fb: &mut Framebuffer, rect: Rect, color: Color) {
    if rect.w <= 0 || rect.h <= 0 {
        return;
    }
    fb.fill_rect(rect.x, rect.y, rect.w, rect.h, color);
}

/// A clipped, origin-shifted drawing surface for one window's client area.
///
/// Coordinates passed to the methods are relative to the client origin, so apps
/// never have to add the window position themselves.
pub struct Canvas<'a> {
    fb: &'a mut Framebuffer,
    rect: Rect,
}

impl<'a> Canvas<'a> {
    pub fn new(fb: &'a mut Framebuffer, rect: Rect) -> Self {
        Self { fb, rect }
    }

    pub fn rect(&self) -> Rect {
        self.rect
    }

    pub fn width(&self) -> i32 {
        self.rect.w
    }

    pub fn height(&self) -> i32 {
        self.rect.h
    }

    fn clip(&self, x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect::new(self.rect.x + x, self.rect.y + y, w, h).clip(&self.rect)
    }

    pub fn fill(&mut self, x: i32, y: i32, w: i32, h: i32, color: Color) {
        let r = self.clip(x, y, w, h);
        if r.w > 0 && r.h > 0 {
            self.fb.fill_rect(r.x, r.y, r.w, r.h, color);
        }
    }

    pub fn clear(&mut self, color: Color) {
        self.fill(0, 0, self.rect.w, self.rect.h, color);
    }

    /// Draw text; `y` addresses the top of the 8x16 glyph row. Clipped per glyph.
    pub fn text(&mut self, x: i32, y: i32, text: &str, color: Color) {
        let mut cx = x;
        for ch in text.bytes() {
            if cx >= self.rect.w {
                break;
            }
            if cx + 8 > 0 && y + 16 > 0 && y < self.rect.h && cx >= 0 {
                let r = self.clip(cx, y, 8, 16);
                if r.w == 8 && r.h == 16 {
                    self.fb
                        .draw_char(self.rect.x + cx, self.rect.y + y, ch, color);
                }
            }
            cx += 8;
        }
    }

    /// Draw a string and return the x coordinate after the last glyph.
    pub fn text_advance(&mut self, x: i32, y: i32, text: &str, color: Color) -> i32 {
        self.text(x, y, text, color);
        x + 8 * text.chars().count() as i32
    }

    /// Draw a 1px border inside `rect` (relative coordinates).
    pub fn border(&mut self, x: i32, y: i32, w: i32, h: i32, color: Color) {
        self.fill(x, y, w, 1, color);
        self.fill(x, y + h - 1, w, 1, color);
        self.fill(x, y, 1, h, color);
        self.fill(x + w - 1, y, 1, h, color);
    }
}
