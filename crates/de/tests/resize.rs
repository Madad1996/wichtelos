//! Host tests for mouse window resizing: handles, drag clamping, minimum sizes,
//! app re-layout on release, maximize/restore and the pointer shape.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rkos_de::app::{App, Canvas, KeyOutcome, Rect};
use rkos_de::cursor::Shape;
use rkos_de::theme::{Palette, METRICS, MIN_RESIZE_H, MIN_RESIZE_W};
use rkos_de::wm::{Desktop, ResizeEdge, WindowId};
use rkos_gfx::{Color, Framebuffer, PixelFormat};
use rkos_terminal::Key;

/// Records what the WM does with the window.
#[derive(Default)]
struct Recorder {
    resizes: Cell<u32>,
    last_resize: Cell<(i32, i32)>,
    draws: Cell<u32>,
    keys: RefCell<Vec<Key>>,
}

struct MockApp {
    title: &'static str,
    size: (i32, i32),
    recorder: Rc<Recorder>,
}

impl MockApp {
    fn new(title: &'static str, size: (i32, i32)) -> Self {
        Self {
            title,
            size,
            recorder: Rc::new(Recorder::default()),
        }
    }

    fn recorder(&self) -> Rc<Recorder> {
        Rc::clone(&self.recorder)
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
        self.recorder.draws.set(self.recorder.draws.get() + 1);
        Canvas::new(fb, rect).clear(palette.window);
    }

    fn key(&mut self, key: Key) -> KeyOutcome {
        self.recorder.keys.borrow_mut().push(key);
        KeyOutcome::Ignored
    }

    fn resize(&mut self, width: i32, height: i32) {
        self.recorder.resizes.set(self.recorder.resizes.get() + 1);
        self.recorder.last_resize.set((width, height));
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

    fn diff(&self, other: &[u32]) -> usize {
        self.backing
            .iter()
            .zip(other.iter())
            .filter(|(a, b)| a != b)
            .count()
    }
}

fn desktop(width: i32, height: i32) -> Desktop {
    let mut de = Desktop::new();
    de.set_screen_size(width, height);
    de
}

fn open(de: &mut Desktop, title: &'static str, size: (i32, i32)) -> (WindowId, Rc<Recorder>) {
    let app = MockApp::new(title, size);
    let recorder = app.recorder();
    let id = de.open(app);
    (id, recorder)
}

/// Outer size of a window with the given client size.
fn outer(client_w: i32, client_h: i32) -> (i32, i32) {
    (
        client_w + 2 * METRICS.border,
        client_h + 2 * METRICS.border + METRICS.titlebar_h,
    )
}

/// Place a window with a client size at `(x, y)` and return its outer rect.
fn place(de: &mut Desktop, id: WindowId, x: i32, y: i32, client_w: i32, client_h: i32) -> Rect {
    let (w, h) = outer(client_w, client_h);
    let rect = Rect::new(x, y, w, h);
    assert!(de.set_window_rect(id, rect));
    de.window(id).unwrap().rect
}

/// Press at `(x, y)`, drag by `(dx, dy)` and release.
fn drag(de: &mut Desktop, x: i32, y: i32, dx: i32, dy: i32, now: u64) {
    assert!(de.set_cursor(x, y), "cursor at ({x},{y})");
    assert!(
        de.pointer_button(true, true, now),
        "press at ({x},{y}) must start the gesture"
    );
    de.pointer_move(dx, dy);
    de.pointer_button(true, false, now + 10);
}

// ---------------------------------------------------------------------------
// Grips and hit zones
// ---------------------------------------------------------------------------

#[test]
fn right_bottom_and_corner_handles_are_found() {
    let mut de = desktop(1024, 768);
    let (id, _) = open(&mut de, "term", (400, 300));
    let rect = place(&mut de, id, 100, 100, 400, 300);
    let window = de.window(id).unwrap();
    let titlebar_bottom = window.titlebar_rect().bottom();

    assert_eq!(
        window.resize_edge_at(rect.right() - 2, titlebar_bottom + 10),
        Some(ResizeEdge::Right)
    );
    assert_eq!(
        window.resize_edge_at(rect.x + 40, rect.bottom() - 2),
        Some(ResizeEdge::Bottom)
    );
    assert_eq!(
        window.resize_edge_at(rect.right() - 2, rect.bottom() - 2),
        Some(ResizeEdge::BottomRight)
    );
    assert_eq!(
        window.resize_edge_at(rect.right() - 30, rect.bottom() - 30),
        None
    );
    // The title bar belongs to dragging and the buttons, not to handles.
    assert_eq!(window.resize_edge_at(rect.right() - 2, rect.y + 4), None);
}

#[test]
fn press_on_a_handle_starts_resizing_instead_of_focusing() {
    let mut de = desktop(1024, 768);
    let (id, _) = open(&mut de, "term", (400, 300));
    let rect = place(&mut de, id, 100, 100, 400, 300);
    let y = de.window(id).unwrap().titlebar_rect().bottom() + 20;

    assert!(de.set_cursor(rect.right() - 2, y));
    assert!(de.pointer_button(true, true, 1_000));
    assert_eq!(de.resizing(), Some(id));
    assert!(de.dragging().is_none(), "resize must not start a move drag");
    assert!(de.pointer_button(true, false, 1_010));

    // A press 40px inside is a plain client click: focus, no resize.
    assert!(de.set_cursor(rect.right() - 40, y));
    assert!(de.pointer_button(true, true, 2_000));
    assert_eq!(de.resizing(), None);
    assert!(de.dragging().is_none());
    // Releasing a plain press has nothing to finish.
    assert!(!de.pointer_button(true, false, 2_010));
}

// ---------------------------------------------------------------------------
// Dragging
// ---------------------------------------------------------------------------

#[test]
fn right_edge_changes_only_the_width() {
    let mut de = desktop(1024, 768);
    let (id, recorder) = open(&mut de, "term", (400, 300));
    let rect = place(&mut de, id, 100, 100, 400, 300);
    let baseline = recorder.resizes.get();
    assert_eq!(recorder.last_resize.get(), (400, 300));

    drag(&mut de, rect.right() - 5, rect.y + 150, 60, 40, 1_000);
    let resized = de.window(id).unwrap().rect;
    assert_eq!(resized.w, rect.w + 60);
    assert_eq!(resized.h, rect.h, "right edge must not change the height");
    assert_eq!((resized.x, resized.y), (100, 100));
    assert_eq!(recorder.resizes.get(), baseline + 1);
    assert_eq!(
        recorder.last_resize.get(),
        (resized.w - 2, resized.h - 2 - METRICS.titlebar_h)
    );
}

#[test]
fn bottom_edge_changes_only_the_height() {
    let mut de = desktop(1024, 768);
    let (id, recorder) = open(&mut de, "term", (400, 300));
    let rect = place(&mut de, id, 100, 100, 400, 300);
    let baseline = recorder.resizes.get();

    drag(&mut de, rect.x + 150, rect.bottom() - 5, 40, 60, 1_000);
    let resized = de.window(id).unwrap().rect;
    assert_eq!(resized.h, rect.h + 60);
    assert_eq!(resized.w, rect.w);
    assert_eq!(recorder.resizes.get(), baseline + 1);
    let client = de.window(id).unwrap().client_rect();
    assert_eq!((client.w, client.h), (400, 360));
}

#[test]
fn corner_changes_both_sizes() {
    let mut de = desktop(1024, 768);
    let (id, recorder) = open(&mut de, "term", (400, 300));
    let rect = place(&mut de, id, 100, 100, 400, 300);
    let baseline = recorder.resizes.get();

    drag(&mut de, rect.right() - 5, rect.bottom() - 5, 50, 40, 1_000);
    let resized = de.window(id).unwrap().rect;
    assert_eq!((resized.w, resized.h), (rect.w + 50, rect.h + 40));
    assert_eq!(recorder.resizes.get(), baseline + 1);
    assert_eq!(recorder.last_resize.get(), (450, 340));
}

#[test]
fn resize_is_clamped_to_the_workspace() {
    let mut de = desktop(1024, 768);
    let (id, _) = open(&mut de, "term", (400, 300));
    let rect = place(&mut de, id, 100, 100, 400, 300);

    drag(
        &mut de,
        rect.right() - 5,
        rect.bottom() - 5,
        5_000,
        5_000,
        1_000,
    );
    let resized = de.window(id).unwrap().rect;
    let work = de.workspace();
    assert_eq!(resized.right(), work.w, "right edge stays on screen");
    assert_eq!(
        resized.bottom(),
        work.h,
        "bottom edge stops above the taskbar"
    );
    assert_eq!(resized.w, work.w - 100);
    assert_eq!(resized.h, work.h - 100);
}

#[test]
fn resize_respects_the_app_minimum() {
    // A small app is floored at 320x200 client.
    let mut de = desktop(1024, 768);
    let (small, _) = open(&mut de, "small", (100, 80));
    let rect = place(&mut de, small, 100, 100, 100, 80);
    drag(&mut de, rect.right() - 5, rect.y + 40, -500, 0, 1_000);
    let shrunk = de.window(small).unwrap().rect;
    assert_eq!(shrunk.w, MIN_RESIZE_W + 2 * METRICS.border);
    assert_eq!(de.window(small).unwrap().client_rect().w, MIN_RESIZE_W);
    assert_eq!(
        de.window(small).unwrap().client_rect().h,
        MIN_RESIZE_H,
        "a right-edge drag lifts the height to the minimum as well"
    );

    // A big app cannot shrink below its preferred size.
    let (big, _) = open(&mut de, "big", (400, 300));
    let rect = place(&mut de, big, 500, 100, 400, 300);
    drag(
        &mut de,
        rect.right() - 5,
        rect.bottom() - 5,
        -800,
        -800,
        2_000,
    );
    let shrunk = de.window(big).unwrap().rect;
    assert_eq!(shrunk.w, 400 + 2 * METRICS.border);
    assert_eq!(shrunk.h, 300 + 2 * METRICS.border + METRICS.titlebar_h);
    assert_eq!(de.window(big).unwrap().client_rect().h, 300);
}

#[test]
fn no_negative_or_zero_sizes_on_a_tiny_screen() {
    let mut de = desktop(320, 200);
    let (id, _) = open(&mut de, "term", (400, 300));
    let rect = de.window(id).unwrap().rect;
    assert!(rect.w > 0 && rect.h > 0);
    let work = de.workspace();

    // Grow far beyond the screen: clamped to the workspace.
    drag(
        &mut de,
        rect.right() - 5,
        rect.bottom() - 5,
        400,
        400,
        1_000,
    );
    let grown = de.window(id).unwrap().rect;
    assert!(grown.w > 0 && grown.h > 0);
    assert!(grown.right() <= 320);
    assert_eq!(grown.bottom(), work.h);

    // Shrink far below the minimum: still positive and on screen.
    drag(
        &mut de,
        grown.right() - 5,
        grown.bottom() - 5,
        -400,
        -400,
        2_000,
    );
    let shrunk = de.window(id).unwrap().rect;
    assert!(shrunk.w > 0 && shrunk.h > 0);
    assert!(shrunk.right() <= 320 && shrunk.bottom() <= work.h);
}

#[test]
fn release_calls_app_resize_exactly_once() {
    let mut de = desktop(1024, 768);
    let (id, recorder) = open(&mut de, "term", (400, 300));
    let rect = place(&mut de, id, 100, 100, 400, 300);
    let baseline = recorder.resizes.get();

    assert!(de.set_cursor(rect.right() - 5, rect.y + 150));
    assert!(de.pointer_button(true, true, 1_000));
    assert_eq!(
        recorder.resizes.get(),
        baseline,
        "no layout during the drag"
    );
    de.pointer_move(20, 0);
    de.pointer_move(20, 0);
    assert_eq!(recorder.resizes.get(), baseline);
    assert!(de.pointer_button(true, false, 1_000));
    assert_eq!(
        recorder.resizes.get(),
        baseline + 1,
        "exactly one layout on release"
    );
    let client = de.window(id).unwrap().client_rect();
    assert_eq!(recorder.last_resize.get(), (client.w, client.h));
}

#[test]
fn resize_without_a_window_is_a_noop() {
    let mut de = desktop(1024, 768);
    assert!(de.set_cursor(500, 400));
    // Pressing empty desktop focuses nothing; the click ring still marks dirty.
    de.pointer_button(true, true, 1_000);
    assert_eq!(de.resizing(), None);
    de.pointer_button(true, false, 1_010);
    assert_eq!(de.window_count(), 0);
    assert!(!de.resize_window(WindowId(999), 400, 300));
    assert!(!de.toggle_maximize(WindowId(999)));
}

// ---------------------------------------------------------------------------
// Pointer shape
// ---------------------------------------------------------------------------

#[test]
fn cursor_shape_follows_the_handle() {
    let mut de = desktop(1024, 768);
    let (id, _) = open(&mut de, "term", (400, 300));
    let rect = place(&mut de, id, 100, 100, 400, 300);
    let y = de.window(id).unwrap().titlebar_rect().bottom() + 20;

    de.set_cursor(rect.x + rect.w / 2, y + 40);
    assert_eq!(de.cursor_shape(), Shape::Arrow);
    de.set_cursor(rect.right() - 3, y);
    assert_eq!(de.cursor_shape(), Shape::ResizeH);
    de.set_cursor(rect.x + 40, rect.bottom() - 3);
    assert_eq!(de.cursor_shape(), Shape::ResizeV);
    de.set_cursor(rect.right() - 3, rect.bottom() - 3);
    assert_eq!(de.cursor_shape(), Shape::ResizeDiag);

    // While dragging, the shape sticks to the grabbed edge.
    assert!(de.pointer_button(true, true, 1_000));
    de.set_cursor(600, 400);
    assert_eq!(de.cursor_shape(), Shape::ResizeDiag);
    assert!(de.pointer_button(true, false, 1_010));
}

// ---------------------------------------------------------------------------
// Maximize / restore
// ---------------------------------------------------------------------------

#[test]
fn maximize_and_restore_keep_the_exact_rectangle() {
    let mut de = desktop(1024, 768);
    let (id, _) = open(&mut de, "term", (400, 300));
    let original = place(&mut de, id, 100, 100, 400, 300);

    assert!(de.toggle_maximize(id));
    let maximized = de.window(id).unwrap().rect;
    assert!(de.window(id).unwrap().is_maximized());
    assert!(maximized.w > original.w && maximized.h > original.h);

    assert!(de.toggle_maximize(id));
    assert_eq!(de.window(id).unwrap().rect, original, "restore is exact");
    assert!(!de.window(id).unwrap().is_maximized());
}

#[test]
fn double_click_on_the_titlebar_toggles_maximize() {
    let mut de = desktop(1024, 768);
    let (id, _) = open(&mut de, "term", (400, 300));
    let original = place(&mut de, id, 100, 100, 400, 300);
    let titlebar = de.window(id).unwrap().titlebar_rect();
    let (x, y) = (titlebar.x + 40, titlebar.y + 8);

    assert!(de.set_cursor(x, y));
    assert!(de.pointer_button(true, true, 1_000));
    de.pointer_button(true, false, 1_000);
    // Second press within the double-click window toggles.
    assert!(de.pointer_button(true, true, 1_200));
    de.pointer_button(true, false, 1_200);
    assert!(de.window(id).unwrap().is_maximized());

    // And again to restore: the maximized title bar moved, so use its point.
    let titlebar = de.window(id).unwrap().titlebar_rect();
    let (x, y) = (titlebar.x + 40, titlebar.y + 8);
    assert!(de.set_cursor(x, y));
    assert!(de.pointer_button(true, true, 2_000));
    de.pointer_button(true, false, 2_000);
    assert!(de.pointer_button(true, true, 2_200));
    de.pointer_button(true, false, 2_200);
    assert!(!de.window(id).unwrap().is_maximized());
    assert_eq!(de.window(id).unwrap().rect, original);
}

#[test]
fn titlebar_buttons_still_win_over_resize_handles() {
    let mut de = desktop(1024, 768);
    let (id, _) = open(&mut de, "term", (400, 300));
    place(&mut de, id, 100, 100, 400, 300);
    let close = de.window(id).unwrap().close_button_rect();

    assert!(de.set_cursor(close.x + 2, close.y + 2));
    assert!(de.pointer_button(true, true, 1_000));
    assert_eq!(de.resizing(), None);
    de.pointer_button(true, false, 1_010);
    assert_eq!(de.window_count(), 0, "close button closed the window");
}

// ---------------------------------------------------------------------------
// API and rendering
// ---------------------------------------------------------------------------

#[test]
fn resize_window_api_clamps_and_notifies() {
    let mut de = desktop(1024, 768);
    let (id, recorder) = open(&mut de, "term", (400, 300));
    place(&mut de, id, 100, 100, 400, 300);
    let baseline = recorder.resizes.get();

    // Grow to 600x450 client.
    assert!(de.resize_window(id, 600, 450));
    assert_eq!(de.window(id).unwrap().client_rect().w, 600);
    assert_eq!(de.window(id).unwrap().client_rect().h, 450);
    assert_eq!(recorder.resizes.get(), baseline + 1);

    // Below the minimum: clamped to the app's preferred size.
    assert!(de.resize_window(id, 10, 10));
    assert_eq!(de.window(id).unwrap().client_rect().w, 400);
    assert_eq!(de.window(id).unwrap().client_rect().h, 300);

    // Huge values: clamped to the workspace.
    assert!(de.resize_window(id, 100_000, 100_000));
    let rect = de.window(id).unwrap().rect;
    let work = de.workspace();
    assert_eq!(rect.right(), work.w);
    assert_eq!(rect.bottom(), work.h);

    // Unchanged values are a no-op.
    let client = de.window(id).unwrap().client_rect();
    assert!(!de.resize_window(id, client.w, client.h));
}

#[test]
fn resized_window_renders_with_grip_and_no_panic() {
    let mut de = desktop(1024, 768);
    let (id, _) = open(&mut de, "term", (400, 300));
    let rect = place(&mut de, id, 100, 100, 400, 300);

    // Start a corner resize so the accent edge is drawn.
    de.set_cursor(rect.right() - 2, rect.bottom() - 2);
    assert!(de.pointer_button(true, true, 1_000));
    de.pointer_move(40, 30);
    let mut off = Offscreen::new(1024, 768);
    de.render_with_cursor(&mut off.fb);
    let resized = de.window(id).unwrap().rect;
    assert!(resized.w > rect.w && resized.h > rect.h);
    // The active bottom edge carries the accent colour.
    assert_eq!(
        off.pixel(resized.x + 20, resized.bottom() - 1),
        Some(de.palette.accent)
    );
    // The visible grip sits inside the bottom-right corner.
    assert!(off
        .pixel(resized.right() - 8, resized.bottom() - 8)
        .is_some());

    // Rendering is idempotent while the gesture is active.
    let frame = off.snapshot();
    de.render_with_cursor(&mut off.fb);
    assert_eq!(off.diff(&frame), 0);

    assert!(de.pointer_button(true, false, 1_010));
}

// ---------------------------------------------------------------------------
// Absolute pointer API (kernel devices)
// ---------------------------------------------------------------------------

#[test]
fn pointer_move_to_drives_a_resize_gesture() {
    let mut de = desktop(1024, 768);
    let (id, recorder) = open(&mut de, "term", (400, 300));
    let rect = place(&mut de, id, 100, 100, 400, 300);
    let baseline = recorder.resizes.get();

    assert!(de.set_cursor(rect.right() - 3, rect.bottom() - 3));
    assert!(de.pointer_button(true, true, 1_000));
    // The kernel reports absolute tablet positions, not deltas.
    assert!(de.pointer_move_to(rect.right() - 3 + 70, rect.bottom() - 3 + 50));
    let resized = de.window(id).unwrap().rect;
    assert_eq!(
        (resized.w, resized.h),
        (rect.w + 70, rect.h + 50),
        "absolute move must drive the corner gesture"
    );
    assert_eq!(de.resizing(), Some(id));
    assert!(de.pointer_button(true, false, 1_010));
    assert_eq!(recorder.resizes.get(), baseline + 1);
    let client = de.window(id).unwrap().client_rect();
    assert_eq!(recorder.last_resize.get(), (client.w, client.h));
}

#[test]
fn pointer_move_to_without_a_gesture_only_moves_the_cursor() {
    let mut de = desktop(1024, 768);
    let (id, _) = open(&mut de, "term", (400, 300));
    let rect = place(&mut de, id, 100, 100, 400, 300);

    assert!(de.pointer_move_to(700, 500));
    assert_eq!(de.cursor_position(), (700, 500));
    assert_eq!(de.window(id).unwrap().rect, rect, "no gesture, no resize");
    assert_eq!(de.resizing(), None);
    assert!(de.dragging().is_none());
    // The same position is a no-op.
    assert!(!de.pointer_move_to(700, 500));
    // Out-of-screen positions still clamp to the screen.
    assert!(de.pointer_move_to(50_000, 50_000));
    assert_eq!(de.cursor_position(), (1023, 767));
}

#[test]
fn pointer_move_to_moves_windows_and_updates_menu_hover() {
    let mut de = desktop(1024, 768);
    de.set_launchers(&[
        (1, "Terminal"),
        (2, "Sysinfo"),
        (3, "Dateien"),
        (4, "GameBoy"),
        (5, "Einstellungen"),
        (6, "Editor"),
    ]);
    let (id, _) = open(&mut de, "term", (400, 300));
    let rect = place(&mut de, id, 200, 150, 400, 300);

    // Title bar drag through the absolute API.
    let titlebar = de.window(id).unwrap().titlebar_rect();
    assert!(de.pointer_move_to(titlebar.x + 40, titlebar.y + 8));
    assert!(de.pointer_button(true, true, 1_000));
    assert!(de.pointer_move_to(titlebar.x + 40 + 60, titlebar.y + 8 + 40));
    let moved = de.window(id).unwrap().rect;
    assert_eq!((moved.x, moved.y), (rect.x + 60, rect.y + 40));
    assert!(de.pointer_button(true, false, 1_010));

    // Start menu hover follows the absolute pointer too.
    de.open_start_menu();
    let row = de.launchers()[2].rect;
    assert!(de.pointer_move_to(row.x + row.w / 2, row.y + row.h / 2));
    assert_eq!(de.start_menu_index(), 2);
}
