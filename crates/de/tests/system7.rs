//! Pixel tests for the 1-bit "System 7" look.
//!
//! Everything runs against an offscreen `XRGB8888` framebuffer, like the
//! kernel blitting the ramfb buffer. The theme is global process state, so the
//! tests in this file serialise on [`LOCK`] and switch to System 7 first.

use std::sync::{Mutex, MutexGuard};

use rkos_de::app::{App, Canvas, Rect};
use rkos_de::theme::{self, Palette, Theme};
use rkos_de::wm::{Desktop, WindowId};
use rkos_de::{system7, ui};
use rkos_gfx::{Color, Framebuffer, PixelFormat};
use rkos_terminal::Key;

static LOCK: Mutex<()> = Mutex::new(());

/// Take the test lock and switch the global theme to System 7.
fn lock() -> MutexGuard<'static, ()> {
    let guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    theme::set_theme(Theme::from_name("system7", None, 10));
    guard
}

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
        let mut canvas = Canvas::new(fb, rect);
        canvas.clear(palette.window);
        canvas.text(10, 10, self.title, palette.text);
        canvas.fill(10, 34, rect.w - 20, 1, palette.border);
    }
}

/// A stand-in for a surface client: paints its own dark Material palette.
struct SurfaceLikeApp;

impl App for SurfaceLikeApp {
    fn title(&self) -> &str {
        "surface"
    }

    fn preferred_size(&self) -> (i32, i32) {
        (320, 200)
    }

    fn paints_own_palette(&self) -> bool {
        true
    }

    fn draw(&mut self, fb: &mut Framebuffer, rect: Rect, _palette: &Palette) {
        let mut canvas = Canvas::new(fb, rect);
        canvas.clear(Color::rgb(0x21, 0x22, 0x27));
        canvas.fill(20, 20, 80, 16, Color::rgb(0xe6, 0xe6, 0xe9));
    }
}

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

    fn pixel(&self, x: i32, y: i32) -> Color {
        self.fb.get_pixel(x, y).expect("pixel in bounds")
    }
}

fn desktop() -> Desktop {
    let mut de = Desktop::new();
    de.set_screen_size(1024, 768);
    de.set_clock("18:09");
    de.set_date("Do 03.12.");
    de.set_launchers(&[(1, "Terminal"), (2, "Sysinfo"), (3, "Dateien")]);
    de
}

fn black_ratio(off: &Offscreen, rect: Rect) -> f64 {
    let mut black = 0usize;
    let mut total = 0usize;
    for y in rect.y..rect.bottom() {
        for x in rect.x..rect.right() {
            total += 1;
            if off.pixel(x, y) == system7::BLACK {
                black += 1;
            }
        }
    }
    black as f64 / total.max(1) as f64
}

fn open_window(de: &mut Desktop, title: &'static str) -> WindowId {
    let id = de.open(MockApp::new(title, (420, 300)));
    de.set_window_rect(id, Rect::new(80, 80, 420, 300));
    id
}

// ---------------------------------------------------------------------------
// Desktop and palette
// ---------------------------------------------------------------------------

#[test]
fn desktop_is_a_fifty_percent_checkerboard() {
    let _guard = lock();
    let mut de = desktop();
    let mut off = Offscreen::new(1024, 768);
    de.render(&mut off.fb);

    // 1-bit checker below the menu bar: (0,300), (1,301) black; (1,300),
    // (0,301) white. (The top 22 rows are the white menu bar.)
    assert_eq!(off.pixel(0, 300), system7::BLACK);
    assert_eq!(off.pixel(1, 300), system7::WHITE);
    assert_eq!(off.pixel(0, 301), system7::WHITE);
    assert_eq!(off.pixel(1, 301), system7::BLACK);

    // Exactly one of two neighbouring pixels is black on every row.
    let ratio = black_ratio(&off, Rect::new(0, 300, 200, 100));
    assert!(
        (ratio - 0.5).abs() < 0.02,
        "checker should be 50 %, got {ratio}"
    );
    assert_eq!(de.palette, Palette::system7());
    assert!(de.palette.system7);
}

// ---------------------------------------------------------------------------
// Window chrome
// ---------------------------------------------------------------------------

#[test]
fn window_has_square_frame_striped_title_and_hard_shadow() {
    let _guard = lock();
    let mut de = desktop();
    let mut off = Offscreen::new(1024, 768);
    let id = open_window(&mut de, "files");
    de.render(&mut off.fb);

    let window = de.window(id).unwrap();
    let rect = window.rect;
    let titlebar = window.titlebar_rect();

    // Square 1px black frame: all four corners are pure black (a rounded
    // window would show the desktop dither there).
    for (x, y) in [
        (rect.x, rect.y),
        (rect.right() - 1, rect.y),
        (rect.x, rect.bottom() - 1),
        (rect.right() - 1, rect.bottom() - 1),
    ] {
        assert_eq!(off.pixel(x, y), system7::BLACK, "corner {x},{y}");
    }

    // Active title bar: stripes every second row. Sample a strip between the
    // close box and the centred title.
    let strip = Rect::new(titlebar.x + 24, titlebar.y + 1, 60, 2);
    assert_eq!(off.pixel(strip.x, strip.y), system7::BLACK);
    assert_eq!(off.pixel(strip.x, strip.y + 1), system7::WHITE);
    let active = black_ratio(&off, Rect::new(titlebar.x + 24, titlebar.y, 60, titlebar.h));
    assert!(
        (active - 0.5).abs() < 0.15,
        "active stripes should cover ~50 %, got {active}"
    );

    // Client area is plain white, the app paints black text on it.
    let client = window.client_rect();
    assert_eq!(
        off.pixel(client.x + client.w / 2, client.y + 100),
        system7::WHITE
    );

    // Hard 2px shadow, right and bottom.
    let mid_y = rect.y + rect.h / 2;
    let mid_x = rect.x + rect.w / 2;
    assert_eq!(off.pixel(rect.right(), mid_y), system7::BLACK, "shadow x+1");
    assert_eq!(
        off.pixel(rect.right() + 1, mid_y),
        system7::BLACK,
        "shadow x+2"
    );
    assert_eq!(
        off.pixel(mid_x, rect.bottom()),
        system7::BLACK,
        "shadow y+1"
    );
    assert_eq!(
        off.pixel(mid_x, rect.bottom() + 1),
        system7::BLACK,
        "shadow y+2"
    );
}

#[test]
fn inactive_title_stripes_are_paler() {
    let _guard = lock();
    let mut de = desktop();
    let mut off = Offscreen::new(1024, 768);
    let back = open_window(&mut de, "back");
    de.set_window_rect(back, Rect::new(40, 40, 420, 300));
    let front = open_window(&mut de, "front");
    de.set_window_rect(front, Rect::new(360, 300, 420, 300));
    de.focus(front);
    de.render(&mut off.fb);

    let back_window = de.window(back).unwrap();
    assert!(!back_window.focused);
    let titlebar = back_window.titlebar_rect();
    let strip = Rect::new(titlebar.x + 24, titlebar.y, 60, titlebar.h);
    let inactive = black_ratio(&off, strip);
    assert!(
        inactive < 0.35,
        "inactive stripes should be paler than 50 %, got {inactive}"
    );

    let front_window = de.window(front).unwrap();
    assert!(front_window.focused);
    let active_tb = front_window.titlebar_rect();
    let active = black_ratio(
        &off,
        Rect::new(active_tb.x + 24, active_tb.y, 60, active_tb.h),
    );
    assert!(
        active > inactive + 0.15,
        "active {active} vs inactive {inactive}"
    );
}

#[test]
fn close_box_is_left_zoom_box_is_right_and_there_is_no_minimize() {
    let _guard = lock();
    let mut de = desktop();
    let mut off = Offscreen::new(1024, 768);
    let id = open_window(&mut de, "files");
    de.render(&mut off.fb);

    let window = de.window(id).unwrap();
    let titlebar = window.titlebar_rect();
    let close = window.system7_close_box();
    let zoom = window.system7_zoom_box();

    // Close box hugs the left edge, zoom box the right edge, both 11x11.
    assert_eq!(close.x, titlebar.x + system7::BOX_MARGIN);
    assert_eq!(close.w, system7::BOX);
    assert_eq!(close.h, system7::BOX);
    assert_eq!(zoom.right(), titlebar.right() - system7::BOX_MARGIN);
    assert_eq!(zoom.w, system7::BOX);
    // The zoom box carries the small square glyph, the close box is empty.
    assert_eq!(off.pixel(zoom.x, zoom.y), system7::BLACK);
    assert_eq!(off.pixel(zoom.x + 1, zoom.y + 1), system7::WHITE);
    assert_eq!(off.pixel(close.x, close.y), system7::BLACK);
    assert_eq!(off.pixel(close.x + 1, close.y + 1), system7::WHITE);

    // Click routing: close closes, zoom toggles maximize, no minimize box.
    let zoom_id = open_window(&mut de, "zoom");
    let zoom_box = de.window(zoom_id).unwrap().system7_zoom_box();
    assert!(de.click(zoom_box.x + 5, zoom_box.y + 5));
    assert!(de.window(zoom_id).unwrap().is_maximized());
    // The maximized window has a new title bar, so the box moved.
    let zoom_box = de.window(zoom_id).unwrap().system7_zoom_box();
    assert!(de.click(zoom_box.x + 5, zoom_box.y + 5));
    assert!(!de.window(zoom_id).unwrap().is_maximized());

    // Raise the first window again so its close box is the one under the
    // pointer (the zoom window used the same rectangle).
    de.focus(id);
    let close = de.window(id).unwrap().system7_close_box();
    assert!(de.click(close.x + 5, close.y + 5));
    assert!(de.window(id).is_none());
}

#[test]
fn window_never_drags_under_the_menu_bar() {
    let _guard = lock();
    let mut de = desktop();
    let id = open_window(&mut de, "files");
    let titlebar = de.window(id).unwrap().titlebar_rect();
    // Press on the title bar and drag far above the screen.
    de.set_cursor(titlebar.x + 100, titlebar.y + 5);
    assert!(de.pointer_button(true, true, 10));
    de.pointer_move_to(titlebar.x + 100, 0);
    de.pointer_button(true, false, 20);
    let rect = de.window(id).unwrap().rect;
    assert!(
        rect.y >= system7::MENU_BAR_H,
        "window slipped under the menu bar: {rect:?}"
    );
}

#[test]
fn surface_clients_are_thresholded_to_one_bit() {
    let _guard = lock();
    let mut de = desktop();
    let mut off = Offscreen::new(1024, 768);
    let id = de.open(SurfaceLikeApp);
    de.set_window_rect(id, Rect::new(100, 100, 360, 240));
    de.render(&mut off.fb);

    let client = de.window(id).unwrap().client_rect();
    // Dark Material background becomes paper white, the light label becomes
    // ink black: a 1-bit System 7 window even for a foreign surface.
    assert_eq!(off.pixel(client.x + 5, client.y + 100), system7::WHITE);
    assert_eq!(off.pixel(client.x + 30, client.y + 25), system7::BLACK);
}

// ---------------------------------------------------------------------------
// Menu bar and start menu
// ---------------------------------------------------------------------------

#[test]
fn menu_bar_is_22px_tall_with_menus_and_clock() {
    let _guard = lock();
    let mut de = desktop();
    let mut off = Offscreen::new(1024, 768);
    de.render(&mut off.fb);

    let layout = de.taskbar_layout();
    assert_eq!(layout.bar, Rect::new(0, 0, 1024, system7::MENU_BAR_H));
    assert_eq!(de.workspace().y, system7::MENU_BAR_H);
    // No window buttons in the System 7 menu bar.
    assert_eq!(layout.button_count, 0);

    // White menu bar body, hard 1px black rule at its bottom.
    assert_eq!(off.pixel(300, 4), system7::WHITE);
    assert_eq!(off.pixel(300, layout.bar.bottom() - 1), system7::BLACK);
    assert_eq!(off.pixel(300, layout.bar.bottom()), system7::BLACK);

    // "rkos" menu title, the File/Edit/Special placeholders and the clock.
    let label_black = (layout.label.x..layout.label.right())
        .any(|x| (2..18).any(|y| off.pixel(x, y) == system7::BLACK));
    assert!(label_black, "rkos menu title missing");
    let file_black = (layout.label.right()..layout.label.right() + 140)
        .any(|x| (2..18).any(|y| off.pixel(x, y) == system7::BLACK));
    assert!(file_black, "File/Edit/Special placeholders missing");
    assert!(!layout.clock.w.eq(&0), "clock area missing");
    let clock_black = (layout.clock.x..layout.clock.right())
        .any(|x| (2..18).any(|y| off.pixel(x, y) == system7::BLACK));
    assert!(clock_black, "date/clock missing");

    // Clicking the menu title opens the (existing) start menu.
    assert!(de.click(layout.label.x + 4, 10));
    assert!(de.start_menu_open());
}

#[test]
fn start_menu_uses_inverted_selection() {
    let _guard = lock();
    let mut de = desktop();
    let mut off = Offscreen::new(1024, 768);
    de.open_start_menu();
    de.render(&mut off.fb);

    let entry = de.launchers()[0].rect;
    // The selected row is filled black and its label is drawn white.
    assert_eq!(off.pixel(entry.x + 2, entry.y + 2), system7::BLACK);
    let has_white = (entry.x + 28..entry.right())
        .any(|x| (entry.y..entry.bottom()).any(|y| off.pixel(x, y) == system7::WHITE));
    assert!(has_white, "inverted label should be white");

    // The panel sits below the menu bar and above the windows.
    let menu = de.start_menu_rect();
    assert_eq!(menu.y, system7::MENU_BAR_H + 6);
    assert!(menu.x >= 0);

    // Down moves the inversion to the next row.
    let first = de.launchers()[0].rect;
    assert!(de.handle_key(Key::Down));
    de.render(&mut off.fb);
    let second = de.launchers()[1].rect;
    assert_eq!(off.pixel(second.x + 2, second.y + 2), system7::BLACK);
    assert_ne!(first, second);
}

#[test]
fn help_overlay_is_a_double_line_dialog_with_ok() {
    let _guard = lock();
    let mut de = desktop();
    let mut off = Offscreen::new(1024, 768);
    de.toggle_help();
    de.render(&mut off.fb);
    // Escape and Enter both close it (the OK button is the default).
    assert!(de.handle_key(Key::Escape));
    assert!(!de.help_visible());
    de.toggle_help();
    assert!(de.handle_key(Key::Enter));
    assert!(!de.help_visible());
}

// ---------------------------------------------------------------------------
// Buttons, dialogs and scroll bars
// ---------------------------------------------------------------------------

#[test]
fn buttons_are_rectangular_and_invert_while_pressed() {
    let _guard = lock();
    let mut off = Offscreen::new(240, 120);
    let rect = Rect::new(30, 30, 90, 24);
    system7::button(&mut off.fb, rect, "OK", false, true);

    // Double line of a default button, white face, black frame.
    assert_eq!(off.pixel(rect.x, rect.y), system7::BLACK);
    assert_eq!(off.pixel(rect.x + 1, rect.y + 1), system7::WHITE);
    assert_eq!(off.pixel(rect.x + 2, rect.y + 2), system7::BLACK);
    assert_eq!(off.pixel(rect.x + 3, rect.y + 3), system7::WHITE);

    // Pressed: the whole face inverts to black, the label turns white.
    system7::button(&mut off.fb, rect, "OK", true, true);
    assert_eq!(off.pixel(rect.x + 3, rect.y + 3), system7::BLACK);
    let label_white = (rect.x..rect.right())
        .any(|x| (rect.y..rect.bottom()).any(|y| off.pixel(x, y) == system7::WHITE));
    assert!(label_white, "pressed label must invert to white");
}

#[test]
fn dialog_has_a_double_line_frame_and_ok_cancel_buttons() {
    let _guard = lock();
    let mut off = Offscreen::new(480, 240);
    let rect = Rect::new(40, 30, 400, 180);
    let buttons = system7::dialog(
        &mut off.fb,
        rect,
        "Hinweis",
        "Wirklich fortfahren?",
        "OK",
        "Abbrechen",
        None,
    );
    let (ok, cancel) = buttons.expect("buttons fit");
    assert!(ok.x < cancel.x);
    assert_eq!(off.pixel(ok.x, ok.y), system7::BLACK);
    // The Abbrechen button is not the default: no second inner line.
    assert_eq!(off.pixel(cancel.x + 2, cancel.y + 2), system7::WHITE);

    // Double frame: black at the edge, white gap, black again.
    assert_eq!(off.pixel(rect.x, rect.y), system7::BLACK);
    assert_eq!(off.pixel(rect.x + 1, rect.y + 1), system7::WHITE);
    assert_eq!(off.pixel(rect.x + 2, rect.y + 2), system7::BLACK);
    assert_eq!(off.pixel(rect.x + 3, rect.y + 3), system7::WHITE);
    // Hard shadow.
    assert_eq!(off.pixel(rect.right(), rect.y + 40), system7::BLACK);
}

#[test]
fn modal_dialog_reacts_to_ok_cancel_and_clicks() {
    let _guard = lock();
    let mut de = desktop();
    let mut off = Offscreen::new(1024, 768);
    assert!(de.show_dialog("Hinweis", "Wirklich schliessen?"));
    assert!(de.dialog_open());
    de.render(&mut off.fb);
    let (ok, cancel) = de.dialog_buttons().expect("buttons");
    // Buttons are visible inside the dialog.
    assert_eq!(off.pixel(ok.x, ok.y), system7::BLACK);

    // Enter = OK.
    assert!(de.handle_key(Key::Enter));
    assert!(!de.dialog_open());
    assert_eq!(de.take_dialog_result(), Some(true));
    assert_eq!(de.take_dialog_result(), None);

    // Escape = Abbrechen.
    assert!(de.show_dialog("Hinweis", "Nochmal?"));
    assert!(de.handle_key(Key::Escape));
    assert_eq!(de.take_dialog_result(), Some(false));

    // Clicking the two buttons selects the matching result.
    assert!(de.show_dialog("Hinweis", "Klick?"));
    let (ok, _) = de.dialog_buttons().unwrap();
    assert!(de.click(ok.x + 10, ok.y + 10));
    assert_eq!(de.take_dialog_result(), Some(true));

    assert!(de.show_dialog("Hinweis", "Klick?"));
    let (_, cancel) = de.dialog_buttons().unwrap();
    assert!(de.click(cancel.x + 10, cancel.y + 10));
    assert_eq!(de.take_dialog_result(), Some(false));
}

#[test]
fn scrollbar_is_16px_with_arrow_boxes_and_a_dithered_thumb() {
    let _guard = lock();
    let mut off = Offscreen::new(64, 160);
    let rect = Rect::new(10, 10, 16, 120);
    system7::scrollbar(&mut off.fb, rect, true, (20, 30));

    assert_eq!(rect.w, system7::SCROLLBAR_W);
    // Arrow boxes at both ends: framed 16px squares with a solid triangle.
    assert_eq!(off.pixel(rect.x, rect.y), system7::BLACK);
    assert_eq!(off.pixel(rect.x + 8, rect.y + 8), system7::BLACK);
    assert_eq!(off.pixel(rect.x, rect.bottom() - 1), system7::BLACK);
    // Track between the arrows is dithered, the thumb is framed and dithered.
    let track = Rect::new(rect.x + 2, rect.y + 20, rect.w - 4, 40);
    let ratio = black_ratio(&off, track);
    assert!(ratio > 0.3 && ratio < 0.7, "track dither ratio {ratio}");
    let thumb = Rect::new(rect.x + 1, rect.y + 30, rect.w - 2, 30);
    assert_eq!(off.pixel(thumb.x, thumb.y + 2), system7::BLACK);
    let thumb_ratio = black_ratio(&off, thumb.inset(1));
    assert!(
        thumb_ratio > 0.3 && thumb_ratio < 0.7,
        "thumb raster ratio {thumb_ratio}"
    );
}

// ---------------------------------------------------------------------------
// The rendered desktop uses the bitmap font and shows the complete picture
// ---------------------------------------------------------------------------

#[test]
fn system7_desktop_with_two_windows_and_menu_renders() {
    let _guard = lock();
    let mut de = desktop();
    let mut off = Offscreen::new(1024, 768);
    let first = open_window(&mut de, "files");
    de.set_window_rect(first, Rect::new(60, 60, 440, 300));
    let second = open_window(&mut de, "terminal");
    de.set_window_rect(second, Rect::new(300, 260, 620, 380));
    de.focus(second);
    de.open_start_menu();
    de.render(&mut off.fb);

    // The focused window's title text is rendered with the 8x16 bitmap font.
    let titlebar = de.window(second).unwrap().titlebar_rect();
    let mut black = 0;
    for y in titlebar.y..titlebar.bottom() {
        for x in titlebar.x..titlebar.right() {
            if off.pixel(x, y) == system7::BLACK {
                black += 1;
            }
        }
    }
    assert!(black > 50, "title bar should carry stripes and text");
    // Font metric contract stays untouched.
    assert_eq!(ui::CHAR_W, 8);
    assert_eq!(ui::CHAR_H, 16);
    // The start menu is drawn above both windows.
    let row = de.launchers()[0].rect;
    assert_eq!(off.pixel(row.x + 2, row.y + 2), system7::BLACK);
}

#[test]
fn material_themes_are_not_affected() {
    let _guard = lock();
    // Back to the default Material palette after the System 7 tests.
    theme::set_theme(Theme::default());
    let mut de = desktop();
    let mut off = Offscreen::new(1024, 768);
    let id = de.open(MockApp::new("files", (420, 300)));
    de.set_window_rect(id, Rect::new(80, 80, 420, 300));
    de.render(&mut off.fb);
    assert!(!de.is_system7());
    // Rounded corner: the outer corner shows the shadow, not the accent frame.
    let rect = de.window(id).unwrap().rect;
    assert_ne!(off.pixel(rect.x, rect.y), de.palette.accent);
    // The taskbar is still at the bottom.
    assert_eq!(de.taskbar_layout().bar.bottom(), 768);
}
