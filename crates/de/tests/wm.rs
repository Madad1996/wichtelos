//! Host tests for the rkos window manager.
//!
//! The tests run against offscreen framebuffers (a `Vec<u32>` in `XRGB8888`),
//! exactly like the kernel would render into the ramfb buffer, so a good part
//! of the rendering pipeline is exercised without QEMU.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rkos_de::app::{App, Canvas, KeyOutcome, Rect};
use rkos_de::theme::{Palette, METRICS};
use rkos_de::wm::{client_rect_of, Desktop, WindowId};
use rkos_gfx::{Color, Framebuffer, PixelFormat};
use rkos_terminal::Key;

// ---------------------------------------------------------------------------
// Test doubles
// ---------------------------------------------------------------------------

/// Observes what the WM did with a [`MockApp`], independent of ownership.
#[derive(Default)]
struct Recorder {
    draws: Cell<u32>,
    keys: RefCell<Vec<Key>>,
    resizes: Cell<(i32, i32)>,
    last_rect: Cell<Rect>,
}

struct MockApp {
    title: &'static str,
    size: (i32, i32),
    outcome: KeyOutcome,
    marker: bool,
    animate: bool,
    recorder: Rc<Recorder>,
}

impl MockApp {
    fn new(title: &'static str, size: (i32, i32)) -> Self {
        Self {
            title,
            size,
            outcome: KeyOutcome::Ignored,
            marker: true,
            animate: false,
            recorder: Rc::new(Recorder::default()),
        }
    }

    fn with_outcome(title: &'static str, size: (i32, i32), outcome: KeyOutcome) -> Self {
        Self {
            outcome,
            ..Self::new(title, size)
        }
    }

    fn recorder(&self) -> Rc<Recorder> {
        Rc::clone(&self.recorder)
    }

    fn with_animation(mut self) -> Self {
        self.animate = true;
        self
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
        self.recorder.last_rect.set(rect);
        let mut canvas = Canvas::new(fb, rect);
        canvas.clear(palette.window);
        if self.marker {
            // A distinctive pixel at the client origin proves that the WM
            // hands the app a rect with the right origin and size.
            canvas.fill(0, 0, 4, 4, Color::MAGENTA);
        }
    }

    fn key(&mut self, key: Key) -> KeyOutcome {
        self.recorder.keys.borrow_mut().push(key);
        self.outcome
    }

    fn resize(&mut self, width: i32, height: i32) {
        self.recorder.resizes.set((width, height));
    }

    fn wants_animation(&self) -> bool {
        self.animate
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

    fn distinct_colors(&self) -> usize {
        let mut seen = std::collections::HashSet::new();
        for y in (0..self.fb.height() as i32).step_by(3) {
            for x in (0..self.fb.width() as i32).step_by(7) {
                seen.insert(self.pixel(x, y));
            }
        }
        seen.len()
    }

    /// Number of pixels that differ between two renders of the same size.
    fn diff(&self, other: &[u32]) -> usize {
        self.backing
            .iter()
            .zip(other.iter())
            .filter(|(a, b)| a != b)
            .count()
    }
}

fn open(de: &mut Desktop, title: &'static str, size: (i32, i32)) -> (WindowId, Rc<Recorder>) {
    let app = MockApp::new(title, size);
    let recorder = app.recorder();
    let id = de.open(app);
    (id, recorder)
}

// ---------------------------------------------------------------------------
// Open, stacking and focus
// ---------------------------------------------------------------------------

#[test]
fn open_focuses_and_cascades() {
    let mut de = Desktop::new();
    de.set_screen_size(1024, 768);
    assert_eq!(de.window_count(), 0);
    assert_eq!(de.focused_id(), None);

    let (a, _) = open(&mut de, "terminal", (400, 300));
    assert_eq!(de.window_count(), 1);
    assert_eq!(de.focused_id(), Some(a));
    let first = de.window(a).unwrap().rect;
    assert_eq!(first.w, 400 + 2 * METRICS.border);
    assert_eq!(first.h, 300 + 2 * METRICS.border + METRICS.titlebar_h);

    let (b, _) = open(&mut de, "sysinfo", (400, 300));
    let second = de.window(b).unwrap().rect;
    assert!(
        second.x > first.x && second.y > first.y,
        "cascade must offset windows"
    );
    assert_eq!(de.focused_id(), Some(b), "newest window is focused");
    assert_eq!(de.windows.last().unwrap().id, b, "newest window is on top");
    assert_eq!(de.windows.iter().filter(|w| w.focused).count(), 1);
    // The first window keeps its client size and lost the focus flag.
    assert!(!de.window(a).unwrap().focused);
    assert_eq!(de.window(a).unwrap().client_rect(), client_rect_of(first));
}

#[test]
fn open_places_windows_inside_a_small_screen() {
    let mut de = Desktop::new();
    de.set_screen_size(320, 200);
    let (id, _) = open(&mut de, "big", (900, 700));
    let rect = de.window(id).unwrap().rect;
    assert!(
        rect.w <= 320 && rect.h <= 200,
        "rect {rect:?} exceeds the screen"
    );
    assert!(rect.x >= 0 && rect.y >= 0);
    assert!(rect.right() <= 320);
    assert!(rect.bottom() <= 200 - METRICS.taskbar_h);
}

#[test]
fn raise_moves_window_to_the_top() {
    let mut de = Desktop::new();
    let (a, _) = open(&mut de, "a", (300, 200));
    let (_b, _) = open(&mut de, "b", (300, 200));
    let (_c, _) = open(&mut de, "c", (300, 200));

    assert!(de.raise(a));
    assert_eq!(de.windows.last().unwrap().id, a);
    assert!(!de.raise(a), "raising the topmost window is a no-op");
    assert_eq!(de.windows.last().unwrap().id, a);

    // Focusing a window raises it as well.
    let b = de.windows[1].id;
    assert!(de.focus(b));
    assert_eq!(de.windows.last().unwrap().id, b);
    assert_eq!(de.focused_id(), Some(b));
    assert!(
        !de.focus(b),
        "focusing the active topmost window changes nothing"
    );
}

#[test]
fn tab_cycles_in_creation_order() {
    let mut de = Desktop::new();
    let (a, _) = open(&mut de, "a", (300, 200));
    let (b, _) = open(&mut de, "b", (300, 200));
    let (c, _) = open(&mut de, "c", (300, 200));
    // Window c was opened last, so it has the focus.
    assert_eq!(de.focused_id(), Some(c));

    // Tab is delivered by the app first (all mocks ignore it), then the WM
    // cycles in creation order: c -> a -> b -> c.
    assert!(de.handle_key(Key::Tab));
    assert_eq!(de.focused_id(), Some(a));
    assert!(de.handle_key(Key::Tab));
    assert_eq!(de.focused_id(), Some(b));
    assert!(de.handle_key(Key::Tab));
    assert_eq!(de.focused_id(), Some(c));
    assert!(de.handle_key(Key::Tab));
    assert_eq!(de.focused_id(), Some(a));

    // focus_prev walks the other way.
    assert!(de.focus_prev());
    assert_eq!(de.focused_id(), Some(c));
    assert!(de.focus_prev());
    assert_eq!(de.focused_id(), Some(b));

    // Minimized windows are skipped by the cycle.
    assert!(de.minimize(b));
    assert_eq!(de.focused_id(), Some(c));
    assert!(de.focus_next());
    assert_eq!(de.focused_id(), Some(a));
    assert!(de.focus_next());
    assert_eq!(de.focused_id(), Some(c));
}

#[test]
fn close_focused_removes_the_window_and_refocuses() {
    let mut de = Desktop::new();
    let (a, _) = open(&mut de, "a", (300, 200));
    let (b, _) = open(&mut de, "b", (300, 200));

    assert!(de.close_focused());
    assert_eq!(de.window_count(), 1);
    assert_eq!(de.focused_id(), Some(a));

    assert!(de.close_focused());
    assert_eq!(de.window_count(), 0);
    assert_eq!(de.focused_id(), None);
    assert!(!de.close_focused());
    assert!(!de.close_window(b), "already closed");
    assert!(de.window(a).is_none());
}

// ---------------------------------------------------------------------------
// Key routing
// ---------------------------------------------------------------------------

#[test]
fn handled_keys_stay_with_the_app() {
    let mut de = Desktop::new();
    let app = MockApp::with_outcome("term", (400, 300), KeyOutcome::Handled);
    let recorder = app.recorder();
    let id = de.open(app);

    assert!(de.handle_key(Key::Char('q')));
    assert_eq!(recorder.keys.borrow().as_slice(), &[Key::Char('q')]);

    // A handled Tab must not switch windows.
    assert!(de.handle_key(Key::Tab));
    assert_eq!(de.focused_id(), Some(id));
    assert_eq!(recorder.keys.borrow().len(), 2);
    assert_eq!(de.windows.len(), 1);
}

#[test]
fn close_outcome_closes_the_window() {
    let mut de = Desktop::new();
    let app = MockApp::with_outcome("term", (400, 300), KeyOutcome::Close);
    let _id = de.open(app);

    assert!(de.handle_key(Key::Enter));
    assert_eq!(de.window_count(), 0);
    assert_eq!(de.focused_id(), None);
}

#[test]
fn ignored_keys_fall_through_to_the_wm() {
    let mut de = Desktop::new();
    let (a, recorder_a) = open(&mut de, "a", (300, 200));
    let (b, recorder_b) = open(&mut de, "b", (300, 200));
    assert_eq!(de.focused_id(), Some(b));

    assert!(de.handle_key(Key::Tab));
    assert_eq!(de.focused_id(), Some(a));
    // The key went to the window that had the focus at press time; the window
    // that was focused afterwards never sees it.
    assert_eq!(recorder_b.keys.borrow().as_slice(), &[Key::Tab]);
    assert_eq!(recorder_a.keys.borrow().len(), 0);

    // Unknown keys are the F1 fallback and toggle the help overlay.
    assert!(!de.help_visible());
    assert!(de.handle_key(Key::Unknown));
    assert!(de.help_visible());
    assert!(de.handle_key(Key::Unknown));
    assert!(!de.help_visible());

    // Ctrl+D closes the focused window from the keyboard.
    assert!(de.handle_key(Key::CtrlD));
    assert_eq!(de.window_count(), 1);
    assert_eq!(de.focused_id(), Some(b));
}

#[test]
fn empty_desktop_ignores_keys_and_clicks() {
    let mut de = Desktop::new();
    assert!(!de.handle_key(Key::Tab));
    assert!(!de.handle_key(Key::Enter));
    assert!(!de.handle_key(Key::Escape));
    assert!(!de.handle_key(Key::CtrlD));
    assert!(!de.close_focused());
    assert!(!de.focus_next());
    assert!(!de.focus_prev());
    assert!(!de.move_focused(10, 10));
    assert!(!de.resize_focused(10, 10));
    assert!(!de.click(10, 10));
    // Empty taskbar area right of the `rkos` start button.
    assert!(!de.click(200, 760));
    // The start button itself is a real action now (see tests/launcher.rs).
    assert!(de.click(30, 750));
    assert!(de.start_menu_open());
    // A click outside the menu dismisses it and is consumed.
    assert!(de.click(10, 10));
    assert!(!de.start_menu_open());
    assert_eq!(de.window_at(10, 10), None);
}

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

#[test]
fn move_focused_clamps_to_the_workspace() {
    let mut de = Desktop::new();
    de.set_screen_size(1024, 768);
    let (id, _) = open(&mut de, "term", (400, 300));
    let work = de.workspace();
    let rect = de.window(id).unwrap().rect;

    assert!(de.move_focused(-10_000, -10_000));
    let moved = de.window(id).unwrap().rect;
    assert_eq!((moved.x, moved.y), (0, 0));
    assert!(!de.move_focused(-5, -5), "already clamped");

    assert!(de.move_focused(i32::MAX, i32::MAX));
    let moved = de.window(id).unwrap().rect;
    assert_eq!(moved.right(), work.w);
    assert_eq!(moved.bottom(), work.h);
    assert_eq!(moved.w, rect.w, "moving must not resize");
    assert!(!de.move_focused(i32::MAX, 0), "already clamped");

    // A window opened after shrinking the screen is clamped by render.
    let mut off = Offscreen::new(320, 200);
    de.set_screen_size(320, 200);
    de.render(&mut off.fb);
    for window in &de.windows {
        assert!(window.rect.x >= 0 && window.rect.y >= 0);
        assert!(window.rect.right() <= 320, "{:?}", window.rect);
        assert!(window.rect.bottom() <= 170, "{:?}", window.rect);
    }
}

#[test]
fn resize_focused_enforces_the_minimum_and_the_screen() {
    let mut de = Desktop::new();
    de.set_screen_size(1024, 768);
    let app = MockApp::new("term", (400, 300));
    let recorder = app.recorder();
    let id = de.open(app);
    assert!(de.move_focused(-1000, -1000));

    // Minimum: the app's preferred size, but never below 320x200 client.
    // Grow first, because the window already starts at its minimum.
    assert!(de.resize_focused(100, 100));
    assert!(de.resize_focused(-10_000, -10_000));
    let rect = de.window(id).unwrap().rect;
    let client = de.window(id).unwrap().client_rect();
    assert_eq!((client.w, client.h), (400, 300));
    assert_eq!(rect.w, 400 + 2 * METRICS.border);
    assert_eq!(rect.h, 300 + 2 * METRICS.border + METRICS.titlebar_h);
    assert_eq!(recorder.resizes.get(), (400, 300));
    assert!(!de.resize_focused(-10, -10), "minimum reached");

    assert!(de.resize_focused(i32::MAX, i32::MAX));
    let rect = de.window(id).unwrap().rect;
    assert_eq!(rect.right(), 1024);
    assert_eq!(rect.bottom(), 768 - METRICS.taskbar_h);

    // No panics with an empty desktop.
    de.close_focused();
    assert!(!de.resize_focused(10, 10));
    assert!(!de.move_focused(10, 10));
}

#[test]
fn set_window_rect_clamps_and_notifies_the_app() {
    let mut de = Desktop::new();
    de.set_screen_size(1024, 768);
    let app = MockApp::new("term", (400, 300));
    let recorder = app.recorder();
    let id = de.open(app);

    assert!(de.set_window_rect(id, Rect::new(-50, -50, 5000, 5000)));
    let rect = de.window(id).unwrap().rect;
    assert_eq!(rect, Rect::new(0, 0, 1024, 768 - METRICS.taskbar_h));
    assert_eq!(recorder.resizes.get(), (1022, 712));
    assert!(!de.set_window_rect(id, rect), "unchanged rect is a no-op");
    assert!(!de.set_window_rect(WindowId(999), rect), "unknown id");
}

#[test]
fn maximize_fills_the_workspace_and_restores() {
    let mut de = Desktop::new();
    de.set_screen_size(1024, 768);
    let (id, _) = open(&mut de, "terminal", (640, 420));
    let before = de.window(id).unwrap().rect;

    de.maximize(id);
    let rect = de.window(id).unwrap().rect;
    assert_eq!(rect, Rect::new(4, 4, 1016, 730));
    assert!(de.window(id).unwrap().is_maximized());
    let client = de.window(id).unwrap().client_rect();
    assert_eq!((client.w, client.h), (1014, 704));

    // Idempotent: maximizing twice keeps the original restore rect.
    de.maximize(id);
    assert_eq!(de.window(id).unwrap().rect, rect);

    assert!(de.toggle_maximize(id));
    assert_eq!(de.window(id).unwrap().rect, before);
    assert!(!de.window(id).unwrap().is_maximized());
    assert!(!de.restore(id), "nothing to restore any more");
}

// ---------------------------------------------------------------------------
// Taskbar
// ---------------------------------------------------------------------------

#[test]
fn taskbar_geometry_follows_the_screen_and_the_windows() {
    let mut de = Desktop::new();
    de.set_screen_size(1024, 768);
    let layout = de.taskbar_layout();
    assert_eq!(layout.bar.y, 768 - METRICS.taskbar_h);
    assert_eq!(layout.bar.h, METRICS.taskbar_h);
    assert_eq!(layout.bar.bottom(), 768);
    assert_eq!(layout.bar.w, 1024);
    assert_eq!(layout.button_count, 0);
    assert_eq!(layout.clock.w, 0, "an empty clock reserves no space");
    assert!(layout.help.right() <= 1024);
    assert!(layout.label.x >= 0);

    assert!(de.set_clock("20:42"), "the first set is a change");
    assert!(!de.set_clock("20:42"), "setting the same text is a no-op");
    let layout = de.taskbar_layout();
    assert_eq!(layout.clock.w, 5 * 8, "five glyphs for 20:42");
    assert!(layout.clock.right() <= layout.help.x);
    assert!(layout.buttons_left > layout.label.x);

    let (id, _) = open(&mut de, "terminal", (400, 300));
    let layout = de.taskbar_layout();
    assert_eq!(layout.button_count, 1);
    let button = layout.button_rect(0).unwrap();
    assert!(layout.bar.contains(button.x, button.y + 1));
    assert_eq!(de.taskbar_button_rect(id), Some(button));
    assert_eq!(layout.button_rect(1), None, "only one window button");
}

#[test]
fn taskbar_clicks_focus_minimize_and_restore() {
    let mut de = Desktop::new();
    de.set_screen_size(1024, 768);
    let (a, _) = open(&mut de, "a", (300, 200));
    let (b, _) = open(&mut de, "b", (300, 200));
    assert_eq!(de.focused_id(), Some(b));

    let button = de.taskbar_button_rect(a).unwrap();
    assert!(de.click(button.x + 2, button.y + 2));
    assert_eq!(de.focused_id(), Some(a));

    // Clicking the active button minimizes the window and moves the focus.
    let button = de.taskbar_button_rect(a).unwrap();
    assert!(de.click(button.x + 2, button.y + 2));
    assert!(de.window(a).unwrap().minimized);
    assert_eq!(de.focused_id(), Some(b));

    // Clicking the minimized window's button restores and focuses it.
    let button = de.taskbar_button_rect(a).unwrap();
    assert!(de.click(button.x + 2, button.y + 2));
    assert!(!de.window(a).unwrap().minimized);
    assert_eq!(de.focused_id(), Some(a));
}

#[test]
fn help_hint_click_toggles_the_overlay() {
    let mut de = Desktop::new();
    de.set_screen_size(1024, 768);
    let layout = de.taskbar_layout();
    assert!(de.click(layout.help.x + 4, layout.help.y + 4));
    assert!(de.help_visible());
    // Any click closes the overlay first.
    assert!(de.click(100, 100));
    assert!(!de.help_visible());
    assert!(!de.click(100, 100), "plain desktop clicks do nothing");
}

#[test]
fn titlebar_button_clicks_close_minimize_and_maximize() {
    let mut de = Desktop::new();
    de.set_screen_size(1024, 768);
    let (id, _) = open(&mut de, "term", (400, 300));
    let window = de.window(id).unwrap();
    let (minimize, maximize, close) = window.title_buttons();
    assert!(close.x > maximize.x && maximize.x > minimize.x);
    let before = window.rect;

    // Clicking the title bar (not a button) only focuses the window.
    let titlebar = window.titlebar_rect();
    assert!(!de.click(titlebar.x + 4, titlebar.y + 4));
    assert_eq!(de.window_count(), 1);
    assert_eq!(de.focused_id(), Some(id));

    // `>` maximizes.
    assert!(de.click(maximize.x + 2, maximize.y + 2));
    assert!(de.window(id).unwrap().is_maximized());
    // `>` again restores.
    let maximize = de.window(id).unwrap().maximize_button_rect();
    assert!(de.click(maximize.x + 2, maximize.y + 2));
    assert_eq!(de.window(id).unwrap().rect, before);

    // `<` minimizes.
    let minimize = de.window(id).unwrap().minimize_button_rect();
    assert!(de.click(minimize.x + 2, minimize.y + 2));
    assert!(de.window(id).unwrap().minimized);
    assert_eq!(de.focused_id(), None);

    // A minimized window cannot be hit on the desktop...
    assert!(!de.click(before.x + 20, before.y + 20));
    // ...but its taskbar button brings it back.
    let button = de.taskbar_button_rect(id).unwrap();
    assert!(de.click(button.x + 2, button.y + 2));
    assert!(!de.window(id).unwrap().minimized);
    assert_eq!(de.focused_id(), Some(id));

    // `x` closes it.
    let close = de.window(id).unwrap().close_button_rect();
    assert!(de.click(close.x + 2, close.y + 2));
    assert_eq!(de.window_count(), 0);
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

#[test]
fn render_full_screen_paints_chrome_and_taskbar() {
    let mut de = Desktop::new();
    de.set_screen_size(1024, 768);
    let app = MockApp::new("terminal", (640, 420));
    let recorder = app.recorder();
    let id = de.open(app);
    de.set_clock("20:15");

    let mut off = Offscreen::new(1024, 768);
    de.render(&mut off.fb);

    let window = de.window(id).unwrap();
    let titlebar = window.titlebar_rect();
    let client = window.client_rect();
    let palette = de.palette;

    // Focused title bar starts with the gradient's top colour; the 1px frame
    // carries the accent along the left edge (the corners are rounded away).
    assert_eq!(
        off.pixel(titlebar.x + titlebar.w / 2, titlebar.y),
        Some(palette.titlebar_top(true))
    );
    assert_eq!(
        off.pixel(window.rect.x, window.rect.y + window.rect.h / 2),
        Some(palette.accent)
    );
    // Accent underline under the title bar.
    assert_eq!(
        off.pixel(titlebar.x + 40, titlebar.bottom() - 1),
        Some(palette.accent)
    );
    // The app really painted into its client rect, at the right origin.
    assert_eq!(off.pixel(client.x + 1, client.y + 1), Some(Color::MAGENTA));
    assert!(recorder.draws.get() >= 1);
    assert_eq!(recorder.last_rect.get(), client);
    // Taskbar strip at the bottom, below the workspace.
    let bar_y = 768 - METRICS.taskbar_h;
    assert_eq!(off.pixel(2, 767), Some(palette.taskbar));
    assert_eq!(off.pixel(2, bar_y), Some(palette.taskbar_edge()));
    assert_eq!(off.pixel(1023, 767), Some(palette.taskbar));
    // Background gradient and grid: the frame is not a flat colour.
    assert!(off.distinct_colors() > 10);
    // Nothing of the window bleeds into the taskbar.
    assert_eq!(off.pixel(500, 767), Some(palette.taskbar));

    // Rendering is idempotent: the same state produces the same pixels.
    let first = off.backing.clone();
    de.render(&mut off.fb);
    assert_eq!(off.diff(&first), 0, "render must be idempotent");
}

#[test]
fn render_shows_unfocused_windows_dimmed() {
    let mut de = Desktop::new();
    de.set_screen_size(1024, 768);
    let (a, _) = open(&mut de, "background", (500, 300));
    let (b, _) = open(&mut de, "foreground", (500, 300));
    let mut off = Offscreen::new(1024, 768);
    de.render(&mut off.fb);

    let back = de.window(a).unwrap();
    let front = de.window(b).unwrap();
    // The corner pixels are rounded away; sample the middle of the left frame.
    assert_eq!(
        off.pixel(back.rect.x, back.rect.y + back.rect.h / 2),
        Some(de.palette.border)
    );
    assert_eq!(
        off.pixel(front.rect.x, front.rect.y + front.rect.h / 2),
        Some(de.palette.accent)
    );
    let back_title = back.titlebar_rect();
    assert_eq!(
        off.pixel(back_title.x + back_title.w / 2, back_title.y),
        Some(de.palette.titlebar_top(false))
    );
    // The focused window is drawn on top of the older one.
    let overlap = front.rect.clip(&back.rect);
    assert!(overlap.w > 0 && overlap.h > 0);
    assert_eq!(
        off.pixel(overlap.x + overlap.w / 2, overlap.y + overlap.h / 2),
        Some(de.palette.window)
    );
}

#[test]
fn help_overlay_is_visible_and_modal_for_escape() {
    let mut de = Desktop::new();
    de.set_screen_size(1024, 768);
    let app = MockApp::new("term", (400, 300));
    let recorder = app.recorder();
    de.open(app);

    let mut off = Offscreen::new(1024, 768);
    de.render(&mut off.fb);
    let without_help = off.backing.clone();

    de.toggle_help();
    de.render(&mut off.fb);
    assert!(de.help_visible());
    assert!(
        off.diff(&without_help) > 5_000,
        "help overlay must be visible"
    );

    // Escape closes the overlay and never reaches the app.
    let keys_before = recorder.keys.borrow().len();
    assert!(de.handle_key(Key::Escape));
    assert!(!de.help_visible());
    assert_eq!(recorder.keys.borrow().len(), keys_before);

    // Without the overlay, Escape reaches the app and is not a WM shortcut.
    assert!(!de.handle_key(Key::Escape));
    assert_eq!(recorder.keys.borrow().len(), keys_before + 1);
}

#[test]
fn f1_function_key_toggles_help_and_other_function_keys_are_ignored() {
    let mut de = Desktop::new();
    de.set_screen_size(1024, 768);
    let app = MockApp::new("terminal", (400, 300));
    let recorder = app.recorder();
    de.open(app);
    let keys_before = recorder.keys.borrow().len();

    // F1 reaches the app first (it ignores function keys) and then toggles the
    // help overlay: the kernel sends `Key::F(1)`, not `Key::Unknown`.
    assert!(de.handle_key(Key::F(1)));
    assert!(de.help_visible());
    assert_eq!(recorder.keys.borrow().as_slice(), &[Key::F(1)]);

    // Esc closes the overlay again without involving the app.
    assert!(de.handle_key(Key::Escape));
    assert!(!de.help_visible());
    assert_eq!(recorder.keys.borrow().len(), keys_before + 1);

    // F2..F4 belong to the kernel (app registry); F5 is the restart
    // shortcut (see the dedicated test), F6/F11 are unused here.
    for number in [2u8, 3, 4, 6, 11] {
        assert!(
            !de.handle_key(Key::F(number)),
            "F{number} is not a DE shortcut"
        );
        assert!(!de.help_visible());
    }
    assert_eq!(recorder.keys.borrow().len(), keys_before + 6);

    // F12 toggles the start menu; the second press is swallowed by the menu.
    assert!(de.handle_key(Key::F(12)));
    assert!(de.start_menu_open());
    assert!(de.handle_key(Key::F(12)));
    assert!(!de.start_menu_open());
    assert_eq!(recorder.keys.borrow().len(), keys_before + 7);
}

#[test]
fn f5_and_ctrl_r_request_a_userland_restart() {
    let mut de = Desktop::new();
    de.set_screen_size(1024, 768);
    let app = MockApp::new("terminal", (400, 300));
    let recorder = app.recorder();
    de.open(app);
    let keys_before = recorder.keys.borrow().len();

    // F5 is global: it must not reach the focused app, even though the app is
    // otherwise the first key consumer.
    assert!(de.handle_key(Key::F(5)));
    assert_eq!(de.take_restart_request(), Some("F5"));
    assert_eq!(de.take_restart_request(), None);
    assert_eq!(recorder.keys.borrow().len(), keys_before);

    // Ctrl+R is an alias with its own log label.
    assert!(de.handle_key(Key::CtrlR));
    assert_eq!(de.take_restart_request(), Some("Strg+R"));
    assert_eq!(recorder.keys.borrow().len(), keys_before);

    // A restart request also works from the start menu and help overlay.
    assert!(de.handle_key(Key::F(12)));
    assert!(de.start_menu_open());
    assert!(de.handle_key(Key::CtrlR));
    assert_eq!(de.take_restart_request(), Some("Strg+R"));
}

#[test]
fn help_overlay_lists_the_restart_shortcut() {
    let lines = rkos_de::wm::help_lines();
    assert!(
        lines
            .iter()
            .any(|line| line.trim_start().starts_with("F5") && line.contains("DE neu starten")),
        "help overlay must document F5: {lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|line| line.contains("Strg+R") && line.contains("DE neu starten")),
        "help overlay must document the Ctrl+R alias: {lines:?}"
    );
}

#[test]
fn render_mini_framebuffer_never_panics() {
    let mut off = Offscreen::new(320, 200);
    let mut de = Desktop::new();
    de.set_screen_size(320, 200);

    // Empty desktop first.
    de.render(&mut off.fb);
    assert!(
        off.distinct_colors() > 2,
        "background and taskbar must be painted"
    );

    let (a, _) = open(&mut de, "sehr langer fenstertitel", (900, 700));
    let (b, _) = open(&mut de, "b", (50, 40));
    de.maximize(b);
    de.move_focused(i32::MIN, i32::MIN);
    de.resize_focused(i32::MAX, i32::MAX);
    de.render(&mut off.fb);

    for window in &de.windows {
        assert!(
            window.rect.x >= 0 && window.rect.y >= 0,
            "{:?}",
            window.rect
        );
        assert!(window.rect.right() <= 320, "{:?}", window.rect);
        assert!(
            window.rect.bottom() <= 200 - METRICS.taskbar_h,
            "{:?}",
            window.rect
        );
        assert!(window.client_rect().w >= 0 && window.client_rect().h >= 0);
    }

    // Help overlay on a tiny screen must be clipped, not panic.
    de.toggle_help();
    de.render(&mut off.fb);
    de.click(160, 100);
    assert!(!de.help_visible());

    // Every corner plus a few odd coordinates: no panic, sane return values.
    for (x, y) in [
        (0, 0),
        (319, 0),
        (0, 199),
        (319, 199),
        (160, 100),
        (-5, -5),
        (500, 500),
    ] {
        let _ = de.click(x, y);
        de.render(&mut off.fb);
    }

    // Closing everything leaves a renderable taskbar-only screen.
    de.close_window(a);
    de.close_window(b);
    assert_eq!(de.window_count(), 0);
    de.render(&mut off.fb);
    assert_eq!(off.pixel(2, 199), Some(de.palette.taskbar));
}

#[test]
fn kernel_flow_open_boxed_maximize_clock_render() {
    // Mirrors what the kernel does: build the app, hand it over boxed,
    // maximize it, publish the uptime clock, render, feed keys.
    let mut de = Desktop::new();
    de.set_screen_size(1024, 768);

    let app = MockApp::with_outcome("terminal", (640, 420), KeyOutcome::Handled);
    let recorder = app.recorder();
    let boxed: Box<dyn App> = Box::new(app);
    let id = de.open_boxed(boxed);
    assert_eq!(de.focused_id(), Some(id));

    de.maximize(id);
    de.set_clock("20:15");

    let mut off = Offscreen::new(1024, 768);
    de.render(&mut off.fb);
    let window = de.window(id).unwrap();
    assert_eq!((window.rect.w, window.rect.h), (1016, 730));
    assert_eq!(
        (window.client_rect().w, window.client_rect().h),
        (1014, 704)
    );
    assert_eq!(off.pixel(4, 4 + window.rect.h / 2), Some(de.palette.accent));

    // Keyboard input reaches the focused app, no WM interference.
    assert!(de.handle_key(Key::Char('l')));
    assert!(de.handle_key(Key::Char('s')));
    assert!(de.handle_key(Key::Interrupt));
    assert_eq!(recorder.keys.borrow().len(), 3);

    // A second frame stays identical.
    let first = off.backing.clone();
    de.render(&mut off.fb);
    assert_eq!(off.diff(&first), 0);
}

#[test]
fn wants_animation_follows_focus_minimize_and_help() {
    let mut de = Desktop::new();
    de.set_screen_size(1024, 768);
    let static_id = de.open_boxed(Box::new(MockApp::new("static", (320, 200))));
    assert!(!de.wants_animation(), "default apps must not animate");

    let animated = de.open_boxed(Box::new(MockApp::new("game", (320, 200)).with_animation()));
    assert_eq!(de.focused_id(), Some(animated));
    assert!(de.wants_animation());

    assert!(de.minimize(animated));
    assert!(!de.wants_animation(), "minimized windows do not animate");
    assert!(de.unminimize(animated));
    assert!(de.wants_animation());

    de.set_help(true);
    assert!(!de.wants_animation(), "the help overlay pauses animation");
    de.set_help(false);
    assert!(de.wants_animation());

    de.focus(static_id);
    assert!(!de.wants_animation(), "only the focused app animates");
}

#[test]
fn maximized_window_follows_a_display_mode_change() {
    let mut de = Desktop::new();
    de.set_screen_size(1024, 768);
    let (id, _) = open(&mut de, "term", (400, 300));
    let original = de.window(id).unwrap().rect;
    assert!(de.toggle_maximize(id));
    let maximized = de.window(id).unwrap().rect;
    assert_eq!(maximized.w, 1024 - 8);
    assert_eq!(maximized.h, 768 - METRICS.taskbar_h - 8);

    // A larger display re-anchors the maximized window ...
    de.set_screen_size(1280, 800);
    let larger = de.window(id).unwrap().rect;
    assert_eq!(larger.w, 1280 - 8);
    assert_eq!(larger.h, 800 - METRICS.taskbar_h - 8);
    assert!(de.window(id).unwrap().is_maximized());

    // ... and restore still returns the exact pre-maximize rectangle.
    assert!(de.toggle_maximize(id));
    assert_eq!(de.window(id).unwrap().rect, original);
}
