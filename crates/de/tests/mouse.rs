//! Host tests for the pointer layer: cursor bitmap, clamping, hover, drag,
//! title bar buttons and double clicks.
//!
//! Everything renders into an offscreen `XRGB8888` framebuffer, exactly like
//! the kernel blits into the ramfb buffer.

use rkos_de::app::{App, Canvas, Rect};
use rkos_de::cursor::{self, CLICK_RING_MS, CURSOR_H, CURSOR_W};
use rkos_de::theme::{Palette, METRICS};
use rkos_de::wm::{Desktop, WindowId, DOUBLE_CLICK_MS};
use rkos_gfx::{Color, Framebuffer, PixelFormat};

// ---------------------------------------------------------------------------
// Test doubles
// ---------------------------------------------------------------------------

/// A minimal app: paints its client background and nothing else.
struct MockApp {
    title: &'static str,
    size: (i32, i32),
}

impl MockApp {
    fn new(title: &'static str, size: (i32, i32)) -> Self {
        Self { title, size }
    }
}

impl App for MockApp {
    fn title(&self) -> &str {
        self.title
    }

    fn preferred_size(&self) -> (i32, i32) {
        self.size
    }

    fn draw(&mut self, fb: &mut Framebuffer, rect: Rect, palette: &Palette) {
        Canvas::new(fb, rect).clear(palette.window);
    }
}

/// Offscreen `XRGB8888` framebuffer backed by a heap vector.
struct Offscreen {
    backing: Vec<u32>,
    fb: Framebuffer,
}

impl Offscreen {
    fn new(width: usize, height: usize) -> Self {
        let mut backing = vec![0u32; width * height];
        let ptr = backing.as_mut_ptr() as *mut u8;
        // SAFETY: the allocation is 4-byte aligned, `width * height` pixels
        // large and owned by `backing`, which outlives `fb`.
        let fb = unsafe { Framebuffer::new_ram(ptr, width, height, width, PixelFormat::Rgb32) }
            .expect("valid framebuffer geometry");
        Self { backing, fb }
    }

    fn pixel(&self, x: i32, y: i32) -> Option<Color> {
        self.fb.get_pixel(x, y)
    }

    fn snapshot(&self) -> Vec<u32> {
        self.backing.clone()
    }

    /// Number of pixels that differ from `other`.
    fn diff(&self, other: &[u32]) -> usize {
        self.backing
            .iter()
            .zip(other.iter())
            .filter(|(a, b)| a != b)
            .count()
    }
}

fn open(de: &mut Desktop, title: &'static str, size: (i32, i32)) -> WindowId {
    de.open(MockApp::new(title, size))
}

// ---------------------------------------------------------------------------
// Cursor bitmap and clamping
// ---------------------------------------------------------------------------

#[test]
fn cursor_bitmap_has_the_documented_shape() {
    assert_eq!((CURSOR_W, CURSOR_H), (12, 19));
    // Hotspot: black outline at the top-left tip, white body just inside it.
    assert!(cursor::is_opaque(0, 0));
    assert_eq!(cursor::cell_color(0, 0), Some(cursor::OUTLINE_COLOR));
    assert_eq!(cursor::cell_color(1, 2), Some(cursor::BODY_COLOR));
    // The top-right corner is transparent, so the arrow really is an arrow.
    assert!(!cursor::is_opaque(CURSOR_W - 1, 0));
    assert_eq!(cursor::cell_color(CURSOR_W, 0), None);
    assert_eq!(cursor::cell_color(0, -1), None);
}

#[test]
fn pointer_is_visible_by_default() {
    let de = Desktop::new();
    assert!(de.cursor_visible());
}

#[test]
fn cursor_clamps_at_all_four_edges() {
    let mut de = Desktop::new();
    de.set_screen_size(320, 200);
    assert_eq!(de.cursor_position(), (0, 0));
    assert!(de.set_cursor(100, 50));
    assert_eq!(de.cursor_position(), (100, 50));

    // Top-left.
    assert!(de.set_cursor(-1000, -1000));
    assert_eq!(de.cursor_position(), (0, 0));
    assert!(!de.set_cursor(-1, -1), "already clamped");
    // Top-right.
    assert!(de.set_cursor(1000, -1000));
    assert_eq!(de.cursor_position(), (319, 0));
    assert!(!de.set_cursor(319, 0));
    // Bottom-left.
    assert!(de.set_cursor(-1000, 1000));
    assert_eq!(de.cursor_position(), (0, 199));
    // Bottom-right.
    assert!(de.set_cursor(1000, 1000));
    assert_eq!(de.cursor_position(), (319, 199));
    assert!(!de.set_cursor(319, 199));

    // Relative movement clamps just like absolute movement.
    assert!(de.set_cursor(0, 0));
    assert!(!de.pointer_move(-10, -10));
    assert_eq!(de.cursor_position(), (0, 0));
    assert!(de.pointer_move(1000, 1000));
    assert_eq!(de.cursor_position(), (319, 199));
    assert!(!de.pointer_move(1, 1));
}

#[test]
fn cursor_is_only_drawn_by_render_with_cursor() {
    let mut de = Desktop::new();
    de.set_screen_size(1024, 768);
    let _id = open(&mut de, "terminal", (400, 300));
    de.set_cursor(400, 300);
    de.set_cursor_visible(true);

    let mut off = Offscreen::new(1024, 768);
    de.render(&mut off.fb);
    let plain = off.snapshot();
    de.render_with_cursor(&mut off.fb);
    assert!(off.diff(&plain) > 0);
    assert_eq!(off.pixel(400, 300), Some(cursor::OUTLINE_COLOR));
    // Row 2, column 1 of the bitmap is the white body.
    assert_eq!(off.pixel(401, 302), Some(cursor::BODY_COLOR));

    // `render` stays pointer-free and reproduces the plain frame.
    de.render(&mut off.fb);
    assert_eq!(off.diff(&plain), 0, "render must keep the cursor out");
    assert_ne!(off.pixel(400, 300), Some(cursor::OUTLINE_COLOR));

    // Hiding the pointer makes `render_with_cursor` pointer-free as well.
    de.set_cursor_visible(false);
    let plain = off.snapshot();
    de.render_with_cursor(&mut off.fb);
    assert_eq!(off.diff(&plain), 0);
}

#[test]
fn cursor_is_drawn_over_the_help_overlay() {
    let mut de = Desktop::new();
    de.set_screen_size(1024, 768);
    let _id = open(&mut de, "terminal", (400, 300));
    de.toggle_help();
    de.set_cursor_visible(true);
    de.set_cursor(512, 300);

    let mut off = Offscreen::new(1024, 768);
    de.render(&mut off.fb);
    let help_only = off.snapshot();
    de.render_with_cursor(&mut off.fb);
    assert!(off.diff(&help_only) > 0, "cursor must be visible over help");
    assert_eq!(off.pixel(512, 300), Some(cursor::OUTLINE_COLOR));
}

#[test]
fn render_with_cursor_is_idempotent() {
    let mut de = Desktop::new();
    de.set_screen_size(1024, 768);
    let id = open(&mut de, "terminal", (400, 300));
    let button = de.taskbar_button_rect(id).unwrap();
    de.set_cursor_visible(true);
    de.set_cursor(button.x + 10, button.y + 10);
    // A fresh click keeps the ring armed; two frames must still match.
    assert!(de.pointer_button(true, true, 1_000));

    let mut off = Offscreen::new(1024, 768);
    de.render_with_cursor(&mut off.fb);
    let first = off.snapshot();
    de.render_with_cursor(&mut off.fb);
    assert_eq!(off.diff(&first), 0, "render_with_cursor must be idempotent");
}

#[test]
fn click_ring_lasts_150_ms() {
    let mut de = Desktop::new();
    de.set_screen_size(320, 200);
    de.set_cursor_visible(true);
    de.set_cursor(160, 100);

    let mut off = Offscreen::new(320, 200);
    de.render(&mut off.fb);
    let background = off.pixel(164, 100);

    assert!(de.pointer_button(true, true, 1_000));
    assert!(de.click_ring_active());
    de.render_with_cursor(&mut off.fb);
    // The ring is a white circle at radius 4 around the hotspot.
    assert_eq!(off.pixel(164, 100), Some(cursor::BODY_COLOR));

    // 149 ms later it is still visible...
    assert!(!de.pointer_tick(1_000 + CLICK_RING_MS - 1));
    assert!(de.click_ring_active());
    de.render_with_cursor(&mut off.fb);
    assert_eq!(off.pixel(164, 100), Some(cursor::BODY_COLOR));

    // ...and exactly CLICK_RING_MS later it is gone.
    assert!(de.pointer_tick(1_000 + CLICK_RING_MS));
    assert!(!de.click_ring_active());
    de.render_with_cursor(&mut off.fb);
    assert_eq!(off.pixel(164, 100), background);
}

// ---------------------------------------------------------------------------
// Click routing
// ---------------------------------------------------------------------------

#[test]
fn titlebar_click_focuses_and_raises() {
    let mut de = Desktop::new();
    de.set_screen_size(1024, 768);
    let a = open(&mut de, "a", (300, 200));
    let b = open(&mut de, "b", (300, 200));
    de.set_window_rect(a, Rect::new(20, 20, 300, 200));
    de.set_window_rect(b, Rect::new(380, 220, 300, 200));
    assert_eq!(de.focused_id(), Some(b));

    let titlebar = de.window(a).unwrap().titlebar_rect();
    assert!(de.click(titlebar.x + 4, titlebar.y + 4));
    assert_eq!(de.focused_id(), Some(a));
    assert_eq!(de.windows.last().unwrap().id, a, "focus must raise");
}

#[test]
fn titlebar_buttons_close_minimize_and_maximize() {
    let mut de = Desktop::new();
    de.set_screen_size(1024, 768);

    // `x` closes.
    let close_id = open(&mut de, "close", (300, 200));
    let close = de.window(close_id).unwrap().close_button_rect();
    assert!(de.click(close.x + 2, close.y + 2));
    assert!(de.window(close_id).is_none());
    assert_eq!(de.window_count(), 0);

    // `>` maximizes, a second click restores.
    let max_id = open(&mut de, "max", (300, 200));
    let before = de.window(max_id).unwrap().rect;
    let maximize = de.window(max_id).unwrap().maximize_button_rect();
    assert!(de.click(maximize.x + 2, maximize.y + 2));
    assert!(de.window(max_id).unwrap().is_maximized());
    let maximize = de.window(max_id).unwrap().maximize_button_rect();
    assert!(de.click(maximize.x + 2, maximize.y + 2));
    assert!(!de.window(max_id).unwrap().is_maximized());
    assert_eq!(de.window(max_id).unwrap().rect, before);

    // `<` minimizes.
    let minimize = de.window(max_id).unwrap().minimize_button_rect();
    assert!(de.click(minimize.x + 2, minimize.y + 2));
    assert!(de.window(max_id).unwrap().minimized);
}

#[test]
fn taskbar_click_focuses_and_restores() {
    let mut de = Desktop::new();
    de.set_screen_size(1024, 768);
    let a = open(&mut de, "a", (300, 200));
    let b = open(&mut de, "b", (300, 200));
    assert_eq!(de.focused_id(), Some(b));

    let button = de.taskbar_button_rect(a).unwrap();
    assert!(de.click(button.x + 2, button.y + 2));
    assert_eq!(de.focused_id(), Some(a));

    // Minimizing and clicking the button again restores the window.
    assert!(de.minimize(a));
    assert!(de.window(a).unwrap().minimized);
    let button = de.taskbar_button_rect(a).unwrap();
    assert!(de.click(button.x + 2, button.y + 2));
    assert!(!de.window(a).unwrap().minimized);
    assert_eq!(de.focused_id(), Some(a));

    // The help hint toggles the overlay (any click closes it again).
    let layout = de.taskbar_layout();
    assert!(de.click(layout.help.x + 4, layout.help.y + 4));
    assert!(de.help_visible());
    assert!(de.click(layout.help.x + 4, layout.help.y + 4));
    assert!(!de.help_visible());
}

// ---------------------------------------------------------------------------
// Drag and double click
// ---------------------------------------------------------------------------

#[test]
fn titlebar_drag_moves_the_window_and_clamps() {
    let mut de = Desktop::new();
    de.set_screen_size(1024, 768);
    let id = open(&mut de, "term", (300, 200));
    de.set_window_rect(id, Rect::new(100, 100, 300, 200));
    de.set_cursor_visible(true);

    // Press on the title bar and drag by (60, 40).
    let titlebar = de.window(id).unwrap().titlebar_rect();
    assert!(de.set_cursor(titlebar.x + 40, titlebar.y + 10));
    assert!(de.pointer_button(true, true, 1_000));
    assert_eq!(de.dragging(), Some(id));
    assert!(de.pointer_move(60, 40));
    let rect = de.window(id).unwrap().rect;
    assert_eq!((rect.x, rect.y), (160, 140));
    assert!(de.pointer_button(true, false, 1_020));
    assert_eq!(de.dragging(), None);
    let settled = de.window(id).unwrap().rect;
    // The pointer still moves after the release, but the window does not.
    assert!(de.pointer_move(10, 10));
    assert_eq!(de.window(id).unwrap().rect, settled);

    // Drag far beyond the top-left corner: clamped to (0, 0).
    let titlebar = de.window(id).unwrap().titlebar_rect();
    assert!(de.set_cursor(titlebar.x + 40, titlebar.y + 10));
    assert!(de.pointer_button(true, true, 2_000));
    assert!(de.pointer_move(-10_000, -10_000));
    let rect = de.window(id).unwrap().rect;
    assert_eq!((rect.x, rect.y), (0, 0));
    assert!(de.pointer_button(true, false, 2_020));

    // Drag far beyond the bottom-right corner: clamped above the taskbar.
    let titlebar = de.window(id).unwrap().titlebar_rect();
    assert!(de.set_cursor(titlebar.x + 40, titlebar.y + 10));
    assert!(de.pointer_button(true, true, 3_000));
    assert!(de.pointer_move(10_000, 10_000));
    let rect = de.window(id).unwrap().rect;
    let work = de.workspace();
    assert_eq!(rect.right(), work.w);
    assert_eq!(rect.bottom(), work.h);
    assert!(rect.bottom() <= 768 - METRICS.taskbar_h);
    assert!(de.pointer_button(true, false, 3_020));
}

#[test]
fn double_click_on_the_titlebar_toggles_maximize() {
    let mut de = Desktop::new();
    de.set_screen_size(1024, 768);
    let id = open(&mut de, "term", (300, 200));
    de.set_window_rect(id, Rect::new(100, 100, 300, 200));
    de.set_cursor_visible(true);
    let before = de.window(id).unwrap().rect;

    // First pair: focus + maximize.
    let titlebar = de.window(id).unwrap().titlebar_rect();
    let point = (titlebar.x + 40, titlebar.y + 10);
    assert!(de.set_cursor(point.0, point.1));
    assert!(de.pointer_button(true, true, 1_000));
    // The first press starts a drag, so its release asks for a repaint.
    assert!(de.pointer_button(true, false, 1_010));
    assert!(de.pointer_button(true, true, 1_100));
    assert!(!de.pointer_button(true, false, 1_110));
    assert!(de.window(id).unwrap().is_maximized());

    // Second pair on the (now larger) title bar: restore.
    let titlebar = de.window(id).unwrap().titlebar_rect();
    let point = (titlebar.x + 40, titlebar.y + 10);
    assert!(de.set_cursor(point.0, point.1));
    assert!(de.pointer_button(true, true, 2_000));
    assert!(de.pointer_button(true, false, 2_010));
    assert!(de.pointer_button(true, true, 2_100));
    assert!(!de.pointer_button(true, false, 2_110));
    assert!(!de.window(id).unwrap().is_maximized());
    assert_eq!(de.window(id).unwrap().rect, before);

    // Two clicks at exactly DOUBLE_CLICK_MS apart are NOT a double click.
    let titlebar = de.window(id).unwrap().titlebar_rect();
    let point = (titlebar.x + 40, titlebar.y + 10);
    assert!(de.set_cursor(point.0, point.1));
    assert!(de.pointer_button(true, true, 3_000));
    assert!(de.pointer_button(true, false, 3_010));
    assert!(de.pointer_button(true, true, 3_000 + DOUBLE_CLICK_MS));
    assert!(de.pointer_button(true, false, 3_010 + DOUBLE_CLICK_MS));
    assert!(!de.window(id).unwrap().is_maximized());
}

#[test]
fn clicks_on_buttons_do_not_start_a_drag() {
    let mut de = Desktop::new();
    de.set_screen_size(1024, 768);
    let id = open(&mut de, "term", (300, 200));
    de.set_window_rect(id, Rect::new(100, 100, 300, 200));
    de.set_cursor_visible(true);

    let maximize = de.window(id).unwrap().maximize_button_rect();
    assert!(de.set_cursor(maximize.x + 2, maximize.y + 2));
    assert!(de.pointer_button(true, true, 1_000));
    assert_eq!(de.dragging(), None, "button press must not drag");
    // Releasing a plain button press ends no drag, so it needs no repaint.
    assert!(!de.pointer_button(true, false, 1_010));
    assert!(de.window(id).unwrap().is_maximized());
}

// ---------------------------------------------------------------------------
// Hover
// ---------------------------------------------------------------------------

#[test]
fn hover_reports_the_window_under_the_pointer() {
    let mut de = Desktop::new();
    de.set_screen_size(1024, 768);
    let a = open(&mut de, "a", (300, 200));
    let b = open(&mut de, "b", (300, 200));
    de.set_window_rect(a, Rect::new(20, 20, 300, 200));
    de.set_window_rect(b, Rect::new(500, 400, 300, 200));

    de.set_cursor(50, 100);
    assert_eq!(de.hover(), Some(a));
    // A title bar also belongs to the window.
    let titlebar = de.window(a).unwrap().titlebar_rect();
    de.set_cursor(titlebar.x + 20, titlebar.y + 4);
    assert_eq!(de.hover(), Some(a));
    // Taskbar and empty background are not windows.
    de.set_cursor(500, 767);
    assert_eq!(de.hover(), None);
    de.set_cursor(900, 50);
    assert_eq!(de.hover(), None);
    // A visible help overlay swallows the hover.
    de.toggle_help();
    de.set_cursor(50, 100);
    assert_eq!(de.hover(), None);
}

#[test]
fn hover_brightens_titlebar_and_taskbar_buttons() {
    let mut de = Desktop::new();
    de.set_screen_size(1024, 768);
    let id = open(&mut de, "term", (400, 300));
    de.set_window_rect(id, Rect::new(50, 50, 400, 300));
    de.set_cursor_visible(true);

    let mut off = Offscreen::new(1024, 768);
    de.render(&mut off.fb);
    let close = de.window(id).unwrap().close_button_rect();
    let taskbar_button = de.taskbar_button_rect(id).unwrap();
    // Round buttons: sample inside the disc, above the glyph.
    let (close_px, close_py) = (close.x + 7, close.y + 2);
    let (task_px, task_py) = (
        taskbar_button.x + taskbar_button.w / 2,
        taskbar_button.y + 3,
    );
    let plain_close = off.pixel(close_px, close_py);
    let plain_taskbar = off.pixel(task_px, task_py);
    assert_eq!(plain_close, Some(de.palette.title_button_bg(false, true)));
    assert_eq!(
        plain_taskbar,
        Some(de.palette.taskbar_button_bg(true)),
        "the only window is focused"
    );

    // Hovering the `x` button brightens its background.
    de.set_cursor(close.x + 3, close.y + 3);
    de.render_with_cursor(&mut off.fb);
    assert_eq!(
        off.pixel(close_px, close_py),
        Some(de.palette.title_button_bg(true, true))
    );
    assert_ne!(off.pixel(close_px, close_py), plain_close);

    // Hovering the taskbar button brightens it as well.
    de.set_cursor(
        taskbar_button.x + taskbar_button.w - 4,
        taskbar_button.y + 4,
    );
    de.render_with_cursor(&mut off.fb);
    assert_eq!(
        off.pixel(task_px, task_py),
        Some(de.palette.taskbar_button_bg_hovered(true, true))
    );
    assert_ne!(off.pixel(task_px, task_py), plain_taskbar);

    // `render` (pointer-free) still uses the plain colours.
    de.render(&mut off.fb);
    assert_eq!(off.pixel(close_px, close_py), plain_close);
    assert_eq!(off.pixel(task_px, task_py), plain_taskbar);
}

// ---------------------------------------------------------------------------
// Small screen and robustness
// ---------------------------------------------------------------------------

#[test]
fn render_with_cursor_on_320x200_never_panics() {
    let mut de = Desktop::new();
    de.set_screen_size(320, 200);
    de.set_cursor_visible(true);

    let mut off = Offscreen::new(320, 200);
    de.render_with_cursor(&mut off.fb);

    let big = open(&mut de, "sehr langer fenstertitel", (900, 700));
    let small = open(&mut de, "b", (50, 40));
    de.maximize(small);
    de.move_focused(i32::MIN, i32::MIN);
    de.resize_focused(i32::MAX, i32::MAX);

    for (x, y) in [
        (0, 0),
        (319, 0),
        (0, 199),
        (319, 199),
        (160, 100),
        (-5, -5),
        (500, 500),
    ] {
        de.set_cursor(x, y);
        de.render_with_cursor(&mut off.fb);
        assert!(
            de.cursor_position().0 >= 0
                && de.cursor_position().0 < 320
                && de.cursor_position().1 >= 0
                && de.cursor_position().1 < 200
        );
    }

    // Help overlay and click ring on a tiny screen must clip, not panic.
    de.toggle_help();
    de.set_cursor(160, 100);
    assert!(de.pointer_button(true, true, 1_000));
    de.render_with_cursor(&mut off.fb);
    de.set_cursor(0, 0);
    assert!(de.pointer_button(true, true, 2_000));
    de.render_with_cursor(&mut off.fb);
    de.set_cursor(319, 199);
    assert!(de.pointer_button(true, true, 3_000));
    de.render_with_cursor(&mut off.fb);

    // Closing everything leaves a renderable pointer-only screen.
    de.close_window(big);
    de.close_window(small);
    de.set_cursor(100, 100);
    de.render_with_cursor(&mut off.fb);
    assert_eq!(off.pixel(100, 100), Some(cursor::OUTLINE_COLOR));
}

#[test]
fn right_button_and_empty_desktop_presses_are_harmless() {
    let mut de = Desktop::new();
    de.set_screen_size(320, 200);
    assert!(!de.pointer_button(false, true, 1_000));
    // A visible pointer turns an empty press into a repaint (click ring).
    assert!(de.pointer_button(true, true, 1_000));
    assert!(de.click_ring_active());
    assert!(!de.pointer_button(true, false, 1_010));

    // Hiding the pointer suppresses the repaint request, but not the state.
    de.set_cursor_visible(false);
    assert!(!de.pointer_button(true, true, 2_000));
    assert!(de.click_ring_active());
    assert_eq!(de.hover(), None);
}
