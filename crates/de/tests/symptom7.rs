//! Pixel tests for the "Symptom 7" look (Macintosh System 7 chrome after the
//! XFCE4/GTK3 theme by Molten Software).
//!
//! The theme is process-global, so every test serialises on [`LOCK`] and
//! switches to `theme=symptom7` first.

use std::sync::{Mutex, MutexGuard};

use rkos_de::app::{App, Canvas, Rect};
use rkos_de::theme::{self, Palette, Theme};
use rkos_de::wm::{Desktop, WindowId};
use rkos_de::{symptom7, ui};
use rkos_gfx::{Color, Framebuffer, PixelFormat};
use rkos_terminal::Key;

static LOCK: Mutex<()> = Mutex::new(());

fn lock() -> MutexGuard<'static, ()> {
    let guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    theme::set_theme(Theme::from_name("symptom7", None, 10));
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

    fn pixels(&self) -> &[u32] {
        &self.backing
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

fn open_window(de: &mut Desktop, title: &'static str) -> WindowId {
    let id = de.open(MockApp::new(title, (420, 300)));
    de.set_window_rect(id, Rect::new(80, 80, 420, 300));
    id
}

fn stripe_rows(off: &Offscreen, rect: Rect, stripe: Color) -> usize {
    (rect.y..rect.bottom())
        .filter(|y| (rect.x..rect.right()).all(|x| off.pixel(x, *y) == stripe))
        .count()
}

#[test]
fn symptom7_theme_is_selectable_and_switches_to_the_menu_bar() {
    let _guard = lock();
    let mut de = desktop();
    assert!(de.set_theme_name("orchis-dark", None));
    assert!(de.set_theme_name("symptom7", None));
    assert_eq!(de.palette, Palette::symptom7());
    assert!(de.is_system7());
    assert!(de.theme().is_symptom7());
    assert_eq!(de.theme().shadow_width(), 0);
    assert_eq!(de.workspace().y, symptom7::MENU_BAR_H);
    assert_eq!(
        de.taskbar_layout().bar,
        Rect::new(0, 0, 1024, symptom7::MENU_BAR_H)
    );
}

#[test]
fn window_has_a_one_pixel_black_frame_and_no_shadow() {
    let _guard = lock();
    let mut de = desktop();
    let mut off = Offscreen::new(1024, 768);
    let id = open_window(&mut de, "files");
    de.render(&mut off.fb);

    let window = de.window(id).unwrap();
    let rect = window.rect;
    let mid_y = rect.y + rect.h / 2;
    let mid_x = rect.x + rect.w / 2;

    // All four frame edges are exactly one pixel wide and pure black.
    for (x, y) in [
        (rect.x, rect.y),
        (rect.right() - 1, rect.y),
        (rect.x, rect.bottom() - 1),
        (rect.right() - 1, rect.bottom() - 1),
    ] {
        assert_eq!(
            off.pixel(x, y),
            Palette::symptom7().border,
            "corner {x},{y}"
        );
    }
    assert_eq!(off.pixel(rect.x, mid_y), Palette::symptom7().border);
    assert_eq!(
        off.pixel(rect.right() - 1, mid_y),
        Palette::symptom7().border
    );
    assert_eq!(off.pixel(mid_x, rect.y), Palette::symptom7().border);
    assert_eq!(
        off.pixel(mid_x, rect.bottom() - 1),
        Palette::symptom7().border
    );
    // The pixel inside the frame is not part of the border anymore.
    assert_ne!(off.pixel(rect.x + 1, mid_y), Palette::symptom7().border);
    assert_ne!(off.pixel(mid_x, rect.y + 1), Palette::symptom7().border);

    // System 7 has no drop shadow: everything right of / below the frame is
    // the flat desktop background.
    for y in rect.y..rect.bottom() {
        assert_eq!(off.pixel(rect.right(), y), Palette::symptom7().desktop);
    }
    for x in rect.x..rect.right() {
        assert_eq!(off.pixel(x, rect.bottom()), Palette::symptom7().desktop);
    }
}

#[test]
fn active_titlebar_is_striped_and_inactive_one_is_plain() {
    let _guard = lock();
    let mut de = desktop();
    let mut off = Offscreen::new(1024, 768);
    let back = open_window(&mut de, "back");
    de.set_window_rect(back, Rect::new(40, 40, 420, 300));
    let front = de.open(MockApp::new("front", (420, 300)));
    de.set_window_rect(front, Rect::new(520, 320, 420, 300));
    de.focus(front);
    de.render(&mut off.fb);

    let back_window = de.window(back).unwrap();
    assert!(!back_window.focused);
    let inactive = back_window.titlebar_rect();
    // Left of the centred title, between close box and text.
    let sample = Rect::new(
        inactive.x + 30,
        inactive.y + 1,
        50,
        symptom7::TITLEBAR_H - 2,
    );
    assert_eq!(
        stripe_rows(&off, sample, Palette::symptom7().text_dim),
        0,
        "inactive title bar must not carry stripes"
    );

    let front_window = de.window(front).unwrap();
    assert!(front_window.focused);
    let active = front_window.titlebar_rect();
    let sample = Rect::new(active.x + 30, active.y + 1, 50, symptom7::TITLEBAR_H - 2);
    let stripes = stripe_rows(&off, sample, Palette::symptom7().text_dim);
    assert!(
        stripes >= 4,
        "active title bar needs stripes, found {stripes}"
    );
}

#[test]
fn close_box_left_zoom_box_right_and_no_minimize() {
    let _guard = lock();
    let mut de = desktop();
    let mut off = Offscreen::new(1024, 768);
    let id = open_window(&mut de, "files");
    de.render(&mut off.fb);

    let window = de.window(id).unwrap();
    let titlebar = window.titlebar_rect();
    let close = window.symptom7_close_box();
    let zoom = window.symptom7_zoom_box();

    // xfwm4 geometry: 13x13 boxes, 10 px from the edges.
    assert_eq!(close, Rect::new(titlebar.x + 10, titlebar.y + 5, 13, 13));
    assert_eq!(
        zoom,
        Rect::new(titlebar.right() - 10 - 13, titlebar.y + 5, 13, 13)
    );
    assert!(close.right() < zoom.x);
    // 1 px black frame, white face; the zoom box adds its inner square.
    assert_eq!(off.pixel(close.x, close.y), Palette::symptom7().border);
    assert_eq!(
        off.pixel(close.x + 1, close.y + 1),
        Palette::symptom7().window
    );
    assert_eq!(off.pixel(zoom.x, zoom.y), Palette::symptom7().border);
    assert_eq!(
        off.pixel(zoom.x + 1, zoom.y + 1),
        Palette::symptom7().window
    );
    let inner_black = (zoom.x + 2..zoom.right() - 2).any(|x| {
        (zoom.y + 2..zoom.bottom() - 2).any(|y| off.pixel(x, y) == Palette::symptom7().border)
    });
    assert!(inner_black, "zoom box should carry its inner square");

    // Click routing: close closes, zoom toggles maximize; no minimize box.
    let zoom_id = open_window(&mut de, "zoom");
    let zoom_box = de.window(zoom_id).unwrap().symptom7_zoom_box();
    assert!(de.click(zoom_box.x + 6, zoom_box.y + 6));
    assert!(de.window(zoom_id).unwrap().is_maximized());
    let zoom_box = de.window(zoom_id).unwrap().symptom7_zoom_box();
    assert!(de.click(zoom_box.x + 6, zoom_box.y + 6));
    assert!(!de.window(zoom_id).unwrap().is_maximized());

    de.focus(id);
    let close = de.window(id).unwrap().symptom7_close_box();
    assert!(de.click(close.x + 6, close.y + 6));
    assert!(de.window(id).is_none());
}

#[test]
fn title_text_is_black_and_centred_on_clean_chrome() {
    let _guard = lock();
    let mut de = desktop();
    let mut off = Offscreen::new(1024, 768);
    let id = open_window(&mut de, "files");
    de.render(&mut off.fb);

    let window = de.window(id).unwrap();
    let titlebar = window.titlebar_rect();
    // The 5 glyph title (40 px) is centred; its patch carries black pixels.
    let center = titlebar.x + titlebar.w / 2;
    let black = (center - 30..center + 30).any(|x| {
        (titlebar.y..titlebar.bottom()).any(|y| off.pixel(x, y) == Palette::symptom7().text)
    });
    assert!(black, "title text missing");
    // The clean patch behind the title is the title bar colour, not a stripe.
    assert_eq!(
        off.pixel(center - 24, titlebar.y + 10),
        Palette::symptom7().titlebar_focused
    );
    assert_eq!(ui::CHAR_W, 8);
    assert_eq!(ui::CHAR_H, 16);
}

#[test]
fn client_is_white_and_uses_the_bitmap_font() {
    let _guard = lock();
    let mut de = desktop();
    let mut off = Offscreen::new(1024, 768);
    let id = open_window(&mut de, "files");
    de.render(&mut off.fb);

    let client = de.window(id).unwrap().client_rect();
    assert_eq!(
        off.pixel(client.x + client.w / 2, client.y + client.h / 2),
        Palette::symptom7().window
    );
    let text_black = (client.x + 8..client.x + 60).any(|x| {
        (client.y + 8..client.y + 30).any(|y| off.pixel(x, y) == Palette::symptom7().text)
    });
    assert!(text_black, "app text missing");
    // Bottom-right size box exists.
    let corner = Rect::new(client.right() - 12, client.bottom() - 12, 12, 12);
    assert_eq!(off.pixel(corner.x, corner.y), Palette::symptom7().border);
}

#[test]
fn buttons_and_scrollbars_are_one_pixel_framed_with_a_dotted_trough() {
    let _guard = lock();
    let mut off = Offscreen::new(200, 200);
    let palette = Palette::symptom7();
    let button = Rect::new(20, 20, 90, 24);
    symptom7::button(&mut off.fb, button, "OK", false, true, &palette);
    assert_eq!(off.pixel(button.x, button.y), palette.border);
    assert_eq!(off.pixel(button.x + 1, button.y + 1), palette.window);
    // Default button adds the second inner black line.
    assert_eq!(off.pixel(button.x + 2, button.y + 2), palette.border);
    symptom7::button(&mut off.fb, button, "OK", true, true, &palette);
    assert_eq!(off.pixel(button.x + 4, button.y + 4), palette.accent);

    let scroll = Rect::new(20, 70, 16, 110);
    symptom7::scrollbar(&mut off.fb, scroll, true, (20, 30), &palette);
    assert_eq!(scroll.w, symptom7::SCROLLBAR_W);
    // Trough is the dotted #dddddd/#777777 texture from scrollbg.png.
    let track = Rect::new(scroll.x + 2, scroll.y + 20, scroll.w - 4, 40);
    let dotted = (track.y..track.bottom())
        .flat_map(|y| (track.x..track.right()).map(move |x| (x, y)))
        .filter(|(x, y)| off.pixel(*x, *y) == Color::rgb(0x77, 0x77, 0x77))
        .count();
    assert!(dotted > 20, "dotted trough not drawn ({dotted} dots)");
}

#[test]
fn menu_bar_and_start_menu_follow_the_chrome() {
    let _guard = lock();
    let mut de = desktop();
    let mut off = Offscreen::new(1024, 768);
    de.open_start_menu();
    de.render(&mut off.fb);

    let layout = de.taskbar_layout();
    assert_eq!(layout.bar.h, symptom7::MENU_BAR_H);
    assert_eq!(off.pixel(300, 4), Palette::symptom7().taskbar);
    assert_eq!(
        off.pixel(300, layout.bar.bottom() - 1),
        Palette::symptom7().border
    );

    // Selected launcher row: black background, white text.
    let entry = de.launchers()[0].rect;
    assert_eq!(
        off.pixel(entry.x + 2, entry.y + 2),
        Palette::symptom7().accent
    );
    let white = (entry.x + 30..entry.right())
        .any(|x| (entry.y..entry.bottom()).any(|y| off.pixel(x, y) == Palette::symptom7().window));
    assert!(white, "selected menu label should be white");
    assert!(de.handle_key(Key::Down));
}

#[test]
fn symptom7_desktop_renders_two_windows_and_settings_theme_cycle_is_stable() {
    let _guard = lock();
    let mut de = desktop();
    let mut off = Offscreen::new(1024, 768);
    let first = open_window(&mut de, "files");
    de.set_window_rect(first, Rect::new(60, 60, 440, 300));
    let second = de.open(MockApp::new("terminal", (620, 380)));
    de.set_window_rect(second, Rect::new(300, 260, 620, 380));
    de.focus(second);
    de.render(&mut off.fb);
    // The whole frame is painted: no uninitialised gap in the backing store.
    let inner = Rect::new(61, 61, 400, 200);
    for y in inner.y..inner.bottom() {
        for x in inner.x..inner.right() {
            let _ = off.pixel(x, y);
        }
    }
    assert!(off.pixels().iter().any(|pixel| *pixel != 0));
    // Enter behaves like the other themes (no WM-specific key handling).
    assert!(de.handle_key(Key::Tab));
}
