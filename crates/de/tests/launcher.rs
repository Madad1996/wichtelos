//! Host tests for the taskbar start menu.
//!
//! The kernel installs the entries via `set_launchers` and owns app creation:
//! the `rkos` logo opens a menu panel above the taskbar, a row selection records
//! the request in the WM and the kernel picks it up with `take_launch`. These
//! tests cover the panel geometry, mouse/keyboard selection, modality,
//! idempotent rendering and the 320x200 edge case.

use std::cell::RefCell;
use std::rc::Rc;

use rkos_de::app::{App, Canvas, KeyOutcome, Rect};
use rkos_de::theme::{Palette, MENU_HEADER_H, METRICS};
use rkos_de::wm::{Desktop, WindowId};
use rkos_gfx::{Color, Framebuffer, PixelFormat};
use rkos_terminal::Key;

/// Start menu entries the kernel installs (ids 1..4).
const APPS: &[(u8, &str)] = &[
    (1, "terminal"),
    (2, "sysinfo"),
    (3, "files"),
    (4, "GameBoy"),
];

/// A minimal app: paints its client background and nothing else.
struct MockApp {
    title: &'static str,
    size: (i32, i32),
    keys: Rc<RefCell<Vec<Key>>>,
}

impl MockApp {
    fn new(title: &'static str, size: (i32, i32)) -> Self {
        Self {
            title,
            size,
            keys: Rc::new(RefCell::new(Vec::new())),
        }
    }

    fn recorder(&self) -> Rc<RefCell<Vec<Key>>> {
        Rc::clone(&self.keys)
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

    fn key(&mut self, key: Key) -> KeyOutcome {
        self.keys.borrow_mut().push(key);
        KeyOutcome::Ignored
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

fn open(de: &mut Desktop, title: &'static str, size: (i32, i32)) -> WindowId {
    de.open(MockApp::new(title, size))
}

fn desktop(width: i32, height: i32) -> Desktop {
    let mut de = Desktop::new();
    de.set_screen_size(width, height);
    de.set_launchers(APPS);
    de
}

fn click_center(de: &mut Desktop, rect: Rect) -> bool {
    de.click(rect.x + rect.w / 2, rect.y + rect.h / 2)
}

// ---------------------------------------------------------------------------
// Entries and panel geometry
// ---------------------------------------------------------------------------

#[test]
fn entries_are_menu_rows_instead_of_taskbar_buttons() {
    let mut de = desktop(1024, 768);
    let layout = de.taskbar_layout();
    let menu = de.start_menu_rect();

    assert_eq!(de.launchers().len(), 4);
    assert_eq!(
        de.launchers()
            .iter()
            .map(|entry| (entry.id, entry.label.as_str()))
            .collect::<Vec<_>>(),
        vec![
            (1, "terminal"),
            (2, "sysinfo"),
            (3, "files"),
            (4, "GameBoy")
        ]
    );

    // The menu sits above the taskbar, on the left edge.
    assert_eq!(menu.x, METRICS.padding);
    assert!(
        menu.bottom() <= layout.bar.y,
        "{menu:?} overlaps the taskbar"
    );
    assert_eq!(menu.w, 200);

    // Each entry is a row inside the panel, top to bottom.
    let mut previous_bottom = menu.y;
    for entry in de.launchers() {
        let row = entry.rect;
        assert!(row.w > 0 && row.h > 0, "row {row:?} has no size");
        assert!(menu.contains(row.x, row.y) && row.right() <= menu.right());
        assert!(row.bottom() <= menu.bottom());
        assert!(row.y >= previous_bottom);
        previous_bottom = row.bottom();
    }

    // The taskbar no longer reserves a launcher area: window buttons start
    // directly after the `rkos` start button.
    assert_eq!(layout.buttons_left, layout.label.right() + METRICS.padding);
    let window = open(&mut de, "terminal", (300, 200));
    let button = de.taskbar_button_rect(window).expect("window button");
    assert_eq!(button.x, layout.buttons_left);
    for entry in de.launchers() {
        assert!(
            entry.rect.bottom() <= layout.bar.y,
            "entry {:?} is drawn in the taskbar",
            entry.rect
        );
    }
}

#[test]
fn start_menu_rect_grows_with_entries_and_fits_320x200() {
    let mut de = Desktop::new();
    de.set_screen_size(320, 200);
    de.set_launchers(&APPS[..1]);
    let one = de.start_menu_rect();
    de.set_launchers(APPS);
    let four = de.start_menu_rect();
    assert!(four.h > one.h, "menu must grow with its entries");
    assert!(four.w <= 320 && four.x >= 0);
    assert!(four.right() <= 320);
    assert!(four.bottom() <= de.taskbar_layout().bar.y);
    assert!(four.y >= 0);

    // Every row is reachable; a click focuses it without launching the app.
    for (index, entry) in de.launchers().iter().enumerate() {
        let row = entry.rect;
        assert!(four.contains(row.x, row.y), "row {index} outside the panel");
        assert!(row.right() <= four.right() && row.bottom() <= four.bottom());
    }
    de.open_start_menu();
    for index in 0..de.launchers().len() {
        let row = de.launchers()[index].rect;
        assert!(de.click(row.x + 2, row.y + 2));
        assert_eq!(de.start_menu_index(), index);
        assert_eq!(
            de.take_launch(),
            Some((index + 1) as u8),
            "a menu click launches the entry"
        );
        de.open_start_menu();
    }
}

// ---------------------------------------------------------------------------
// Opening and closing
// ---------------------------------------------------------------------------

#[test]
fn logo_click_opens_and_closes_the_menu() {
    let mut de = desktop(1024, 768);
    let start = de.taskbar_layout().start_button_rect();

    assert!(!de.start_menu_open());
    assert!(click_center(&mut de, start));
    assert!(de.start_menu_open());
    assert_eq!(de.start_menu_index(), 0);

    // A second click on the logo dismisses the menu (it is outside the panel).
    assert!(click_center(&mut de, start));
    assert!(!de.start_menu_open());
}

#[test]
fn f12_toggles_the_menu() {
    let mut de = desktop(1024, 768);
    assert!(de.handle_key(Key::F(12)));
    assert!(de.start_menu_open());
    assert!(de.handle_key(Key::F(12)));
    assert!(!de.start_menu_open());
}

#[test]
fn escape_and_outside_clicks_close_the_menu() {
    let mut de = desktop(1024, 768);
    let _window = open(&mut de, "terminal", (300, 200));

    de.open_start_menu();
    assert!(de.handle_key(Key::Escape));
    assert!(!de.start_menu_open());

    // A click on the desktop dismisses the menu and is consumed.
    de.open_start_menu();
    assert!(de.click(900, 300));
    assert!(!de.start_menu_open());
    assert_eq!(de.take_launch(), None);

    // A click on a window title bar also only dismisses the menu: it must not
    // click through to the window.
    de.open_start_menu();
    let window = de.focused_id().expect("focused window");
    let titlebar = de.window(window).unwrap().titlebar_rect();
    let focused_before = de.window(window).unwrap().focused;
    assert!(de.click(titlebar.x + 40, titlebar.y + 4));
    assert!(!de.start_menu_open());
    assert_eq!(de.window(window).unwrap().focused, focused_before);
}

// ---------------------------------------------------------------------------
// Selection
// ---------------------------------------------------------------------------

#[test]
fn keyboard_selection_launches_exactly_once() {
    let mut de = desktop(1024, 768);
    de.open_start_menu();

    // Enter on the first row.
    assert!(de.handle_key(Key::Enter));
    assert_eq!(de.take_launch(), Some(1));
    assert_eq!(de.take_launch(), None, "take_launch consumes the request");
    assert!(!de.start_menu_open(), "selection closes the menu");

    // Down, Down, Enter picks the third row.
    de.open_start_menu();
    assert!(de.handle_key(Key::Down));
    assert!(de.handle_key(Key::Down));
    assert_eq!(de.start_menu_index(), 2);
    assert!(de.handle_key(Key::Enter));
    assert_eq!(de.take_launch(), Some(3));

    // Up from the first row wraps to the last entry (GameBoy).
    de.open_start_menu();
    assert_eq!(de.start_menu_index(), 0);
    assert!(de.handle_key(Key::Up));
    assert_eq!(de.start_menu_index(), 3);
    assert!(de.handle_key(Key::Enter));
    assert_eq!(de.take_launch(), Some(4));
}

#[test]
fn keys_do_not_reach_the_app_while_the_menu_is_open() {
    let mut de = desktop(1024, 768);
    let app = MockApp::new("terminal", (300, 200));
    let recorder = app.recorder();
    de.open(app);

    de.open_start_menu();
    for key in [Key::Up, Key::Down, Key::Enter, Key::Escape] {
        de.handle_key(key);
        de.open_start_menu();
    }
    assert!(
        recorder.borrow().is_empty(),
        "menu keys leaked to the app: {:?}",
        recorder.borrow()
    );

    // With the menu closed the app sees the keys again (and handles Enter
    // itself, so the WM has nothing to redraw).
    de.close_start_menu();
    assert!(!de.handle_key(Key::Enter));
    assert_eq!(recorder.borrow().as_slice(), &[Key::Enter]);
}

#[test]
fn pointer_click_on_a_row_only_focuses_it() {
    let mut de = desktop(1024, 768);
    let row = de.launchers()[1].rect;
    let (x, y) = (row.x + row.w / 2, row.y + row.h / 2);
    de.open_start_menu();
    assert!(de.set_cursor(x, y));

    assert!(de.pointer_button(true, true, 1_000));
    assert_eq!(de.start_menu_index(), 1);
    assert_eq!(de.take_launch(), Some(2), "a menu click launches the entry");
    assert!(!de.start_menu_open(), "the menu closes after launching");
    let _ = de.pointer_button(true, false, 1_000);
    assert_eq!(de.take_launch(), None);
}

#[test]
fn selection_is_clamped_when_entries_shrink() {
    let mut de = desktop(1024, 768);
    de.open_start_menu();
    for _ in 0..3 {
        assert!(de.handle_key(Key::Down));
    }
    assert_eq!(de.start_menu_index(), 3);
    de.set_launchers(&APPS[..2]);
    assert_eq!(de.start_menu_index(), 1);
    de.set_launchers(&[]);
    assert_eq!(de.start_menu_index(), 0);
    de.close_start_menu();
    assert!(de.open_start_menu());
    // An empty menu can be opened and dismissed, but launches nothing.
    assert!(de.handle_key(Key::Enter));
    assert_eq!(de.take_launch(), None);
    assert!(!de.start_menu_open());
}

// ---------------------------------------------------------------------------
// Hover, rendering and independence from windows
// ---------------------------------------------------------------------------

#[test]
fn hover_highlights_the_row_and_updates_the_selection() {
    let mut de = desktop(1024, 768);
    let row = de.launchers()[2].rect;
    let mut off = Offscreen::new(1024, 768);

    // Closed: no menu pixels at all.
    de.render(&mut off.fb);
    let closed_frame = off.snapshot();

    de.open_start_menu();
    de.render(&mut off.fb);
    assert!(off.diff(&closed_frame) > 5_000, "the menu must be painted");

    // Row 0 is selected by default: highlighted row plus accent icon tile.
    let first = de.launchers()[0].rect;
    assert_eq!(
        off.pixel(first.x + 8, first.y + 2),
        Some(de.palette.menu_row(true))
    );
    assert_eq!(
        off.pixel(first.x + 16, first.y + 12),
        Some(de.palette.menu_icon_bg(true))
    );
    // The third row is still plain.
    assert_eq!(
        off.pixel(row.x + 8, row.y + 2),
        Some(de.palette.menu_row(false))
    );

    // Pointer over the third row highlights it and moves the keyboard index.
    assert!(de.set_cursor(row.x + row.w / 2, row.y + row.h / 2));
    assert_eq!(de.start_menu_index(), 2);
    de.render_with_cursor(&mut off.fb);
    assert_eq!(
        off.pixel(row.x + 8, row.y + 2),
        Some(de.palette.menu_row(true))
    );
    assert_eq!(
        off.pixel(row.x + 16, row.y + 12),
        Some(de.palette.menu_icon_bg(true))
    );
    // The first row is plain again.
    assert_eq!(
        off.pixel(first.x + 8, first.y + 2),
        Some(de.palette.menu_row(false))
    );
}

#[test]
fn menu_render_is_idempotent() {
    let mut de = desktop(1024, 768);
    open(&mut de, "terminal", (300, 200));
    de.open_start_menu();
    let mut off = Offscreen::new(1024, 768);

    de.render(&mut off.fb);
    let frame = off.snapshot();
    de.render(&mut off.fb);
    assert_eq!(off.diff(&frame), 0, "render is idempotent");

    de.set_cursor(300, 600);
    de.render_with_cursor(&mut off.fb);
    let pointer_frame = off.snapshot();
    de.render_with_cursor(&mut off.fb);
    assert_eq!(off.diff(&pointer_frame), 0);

    // Closing the menu and re-rendering gives the plain desktop again.
    de.close_start_menu();
    de.render(&mut off.fb);
    let closed = off.snapshot();
    de.open_start_menu();
    de.render(&mut off.fb);
    assert!(off.diff(&closed) > 5_000, "the open menu must be visible");
}

#[test]
fn start_button_highlights_and_menu_leaves_windows_alone() {
    let mut de = desktop(1024, 768);
    let a = open(&mut de, "a", (300, 200));
    let b = open(&mut de, "b", (300, 200));
    let start = de.taskbar_layout().start_button_rect();
    let mut off = Offscreen::new(1024, 768);

    de.render(&mut off.fb);
    assert_eq!(
        off.pixel(start.x + 4, start.y + 15),
        Some(de.palette.start_button_bg(false))
    );

    de.open_start_menu();
    de.render(&mut off.fb);
    assert_eq!(
        off.pixel(start.x + 4, start.y + 15),
        Some(de.palette.start_button_bg(true))
    );

    // Opening the menu does not change focus, stacking or window count.
    assert_eq!(de.focused_id(), Some(b));
    assert_eq!(de.windows.last().unwrap().id, b);
    assert_eq!(de.window_count(), 2);
    assert!(de.window(a).is_some());

    // Rows can be focused even with windows behind the panel.
    let row = de.launchers()[0].rect;
    assert!(de.click(row.x + 2, row.y + 2));
    assert_eq!(de.start_menu_index(), 0);
    assert_eq!(de.take_launch(), Some(1), "a menu click launches the entry");
    assert_eq!(de.window_count(), 2);
}

#[test]
fn set_screen_size_relayouts_the_menu_rows() {
    let mut de = desktop(1024, 768);
    let wide: Vec<Rect> = de.launchers().iter().map(|entry| entry.rect).collect();

    de.set_screen_size(320, 200);
    let narrow: Vec<Rect> = de.launchers().iter().map(|entry| entry.rect).collect();
    assert_ne!(wide, narrow, "screen-size change must re-layout the rows");
    assert_eq!(narrow[0].y, de.start_menu_rect().y + 6 + MENU_HEADER_H);
    for rect in &narrow {
        assert!(rect.right() <= 320, "{rect:?} exceeds the screen");
        assert!(rect.bottom() <= 200);
    }

    // Installing after the resize yields the same rows.
    let mut fresh = Desktop::new();
    fresh.set_screen_size(320, 200);
    fresh.set_launchers(APPS);
    let installed: Vec<Rect> = fresh.launchers().iter().map(|entry| entry.rect).collect();
    assert_eq!(narrow, installed);

    // And back: all four rows are visible again on a big screen.
    de.set_screen_size(1024, 768);
    let wide_again: Vec<Rect> = de.launchers().iter().map(|entry| entry.rect).collect();
    assert_eq!(wide, wide_again);
}

#[test]
fn menu_is_visible_on_the_first_frame() {
    // With a real clock the panel fades in; even the first frame (fade step 0)
    // must be clearly visible, not blended into the desktop.
    let mut de = desktop(1024, 768);
    de.pointer_tick(1_000);
    assert!(de.open_start_menu());
    let mut off = Offscreen::new(1024, 768);
    de.render(&mut off.fb);

    let menu = de.start_menu_rect();
    let border = off.pixel(menu.x, menu.y + menu.h / 2);
    assert_ne!(border, Some(de.palette.desktop));
    assert_ne!(
        border,
        Some(de.palette.frame(true)),
        "fade is still running"
    );
    let header = off.pixel(menu.x + 100, menu.y + 20);
    assert_ne!(header, Some(de.palette.desktop));

    // A few ticks later the panel is fully opaque and idempotent.
    de.pointer_tick(1_200);
    de.render(&mut off.fb);
    assert_eq!(
        off.pixel(menu.x, menu.y + menu.h / 2),
        Some(de.palette.frame(true))
    );
    assert_eq!(
        off.pixel(menu.x + 100, menu.y + 20),
        Some(de.palette.panel_header())
    );
    let frame = off.snapshot();
    de.render(&mut off.fb);
    assert_eq!(off.diff(&frame), 0);
}

#[test]
fn pointer_press_on_the_logo_opens_the_menu() {
    // The kernel path: Move to the logo, press, release.
    let mut de = desktop(1024, 768);
    let logo = de.taskbar_layout().start_button_rect();
    let (x, y) = (logo.x + logo.w / 2, logo.y + logo.h / 2);
    assert!(de.set_cursor(x, y));
    assert!(de.pointer_button(true, true, 1_000));
    assert!(de.start_menu_open(), "logo press must open the menu");
    assert!(!de.pointer_button(true, false, 1_000));

    // A second press starts the highlighted entry.
    let row = de.launchers()[0].rect;
    assert!(de.set_cursor(row.x + row.w / 2, row.y + row.h / 2));
    assert!(de.pointer_button(true, true, 1_200));
    assert_eq!(de.take_launch(), Some(1), "menu click launches the app");
    assert_eq!(de.start_menu_index(), 0);
    assert!(!de.start_menu_open());
}
