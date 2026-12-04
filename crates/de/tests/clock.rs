//! Taskbar clock tests: fixed 24-byte buffer, rendering, visibility and
//! truncation on small screens.

use rkos_de::app::{App, Canvas, Rect};
use rkos_de::theme::Palette;
use rkos_de::wm::Desktop;
use rkos_gfx::{Color, Framebuffer, PixelFormat};

/// A minimal app: fills its client with the plain window colour.
struct MockApp;

impl App for MockApp {
    fn title(&self) -> &str {
        "clock"
    }

    fn preferred_size(&self) -> (i32, i32) {
        (200, 120)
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
}

fn desktop(width: i32, height: i32) -> Desktop {
    let mut de = Desktop::new();
    de.set_screen_size(width, height);
    de
}

/// Count pixels of `color` inside `rect`.
fn count_color(off: &Offscreen, rect: Rect, color: Color) -> usize {
    let mut count = 0;
    for y in rect.y..rect.bottom() {
        for x in rect.x..rect.right() {
            if off.pixel(x, y) == Some(color) {
                count += 1;
            }
        }
    }
    count
}

// ---------------------------------------------------------------------------
// Buffer and API
// ---------------------------------------------------------------------------

#[test]
fn clock_text_lives_in_a_fixed_buffer() {
    let mut de = Desktop::new();
    assert_eq!(de.clock(), "");
    assert!(de.set_clock("20:15"));
    assert_eq!(de.clock(), "20:15");
    assert!(!de.set_clock("20:15"), "same text is not a change");
    assert!(de.set_clock("20:16"));

    // Overlong input is truncated to the 24-byte buffer.
    assert!(de.set_clock("0123456789abcdefghijklmnopqrstuvwxyz"));
    assert!(de.clock().len() <= 24);
    assert!(de.clock().starts_with("0123456789abcdefghijklmn"));

    // UTF-8 text is copied without splitting a character, even at the cap.
    assert!(de.set_clock("12:34 \u{00b0}C"));
    assert_eq!(de.clock(), "12:34 \u{00b0}C");
    assert!(de.set_clock("\u{00e4}\u{00f6}\u{00fc}".repeat(16)));
    assert!(de.clock().len() <= 24);
    assert!(de
        .clock()
        .chars()
        .all(|ch| ch == '\u{00e4}' || ch == '\u{00f6}' || ch == '\u{00fc}'));
}

#[test]
fn clock_idempotent_set_keeps_the_frame_identical() {
    let mut de = desktop(1024, 768);
    let mut off = Offscreen::new(1024, 768);
    assert!(de.set_clock("20:15"));
    de.render(&mut off.fb);
    let frame = off.backing.clone();
    assert!(!de.set_clock("20:15"));
    de.render(&mut off.fb);
    assert_eq!(
        off.backing
            .iter()
            .zip(frame.iter())
            .filter(|(a, b)| a != b)
            .count(),
        0
    );
    assert!(de.set_clock("20:16"));
    de.render(&mut off.fb);
    assert_ne!(off.backing, frame);
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

#[test]
fn clock_is_drawn_right_of_the_window_buttons() {
    let mut de = desktop(1024, 768);
    de.set_clock("20:15");
    let mut off = Offscreen::new(1024, 768);
    de.render(&mut off.fb);

    let layout = de.taskbar_layout();
    assert_eq!(layout.clock.w, 5 * 8, "five glyphs for 20:15");
    assert!(layout.clock.right() <= layout.help.x);
    assert!(layout.clock.x > layout.buttons_left);
    let glyphs = count_color(&off, layout.clock, de.palette.text_dim);
    assert!(glyphs > 10, "clock glyphs missing: {glyphs}");

    // Without a clock the slot disappears entirely.
    de.set_clock("");
    de.render(&mut off.fb);
    assert_eq!(de.taskbar_layout().clock.w, 0);
}

#[test]
fn empty_clock_renders_nothing() {
    let mut de = desktop(1024, 768);
    let mut off = Offscreen::new(1024, 768);
    de.render(&mut off.fb);

    let layout = de.taskbar_layout();
    assert_eq!(layout.clock.w, 0, "no space is reserved for an empty clock");
    // Between the start pill and the help hint the bar is pure gradient.
    let y = layout.bar.y + 15;
    for x in (layout.start_button_rect().right() + 2)..layout.help.x - 4 {
        assert_eq!(
            off.pixel(x, y),
            Some(de.palette.taskbar_row(y - layout.bar.y, layout.bar.h)),
            "unexpected pixel at ({x},{y}) without a clock"
        );
    }
}

#[test]
fn clock_and_help_pill_do_not_collide_at_320x200() {
    let mut de = desktop(320, 200);
    de.set_clock("20:15:42");
    let layout = de.taskbar_layout();
    assert!(layout.clock.right() <= layout.help.x, "{:?}", layout.clock);
    assert!(layout.clock.x >= layout.label.right());
    let mut off = Offscreen::new(320, 200);
    de.render(&mut off.fb);
    // The pill border survives: the clock never paints over it.
    assert_eq!(
        off.pixel(layout.help.x + 2, layout.bar.y + 15),
        Some(de.palette.pill_border(false))
    );
    assert!(count_color(&off, layout.clock, de.palette.text_dim) > 5);
}

#[test]
fn long_clock_is_shortened_on_small_screens() {
    let mut de = desktop(320, 200);
    let long = "2026-12-03 20:15:42 CET";
    assert!(de.set_clock(long));
    let layout = de.taskbar_layout();
    let max_width = layout.help.x - 8 - (layout.label.right() + 8);
    assert!(layout.clock.w <= max_width);
    assert_eq!(layout.clock.w % 8, 0, "whole glyphs only");
    assert!(layout.clock.right() <= layout.help.x);
    // The full text is kept; only the rendering is shortened.
    assert_eq!(de.clock(), long);
    let mut off = Offscreen::new(320, 200);
    de.render(&mut off.fb);
}

#[test]
fn clock_visibility_can_be_toggled() {
    let mut de = desktop(1024, 768);
    de.set_clock("20:15");
    assert!(de.clock_visible());
    assert_eq!(de.taskbar_layout().clock.w, 40);

    assert!(de.set_clock_visible(false));
    assert!(!de.clock_visible());
    assert_eq!(de.taskbar_layout().clock.w, 0);
    let mut off = Offscreen::new(1024, 768);
    de.render(&mut off.fb);
    let layout = de.taskbar_layout();
    assert_eq!(count_color(&off, layout.clock, de.palette.text_dim), 0);

    assert!(!de.set_clock_visible(false), "already hidden");
    assert!(de.set_clock_visible(true));
    assert_eq!(de.taskbar_layout().clock.w, 40);
}

#[test]
fn clock_and_window_buttons_share_the_taskbar() {
    let mut de = desktop(1024, 768);
    de.set_clock("20:15:42");
    de.open(MockApp);
    de.open(MockApp);
    let layout = de.taskbar_layout();
    assert_eq!(layout.button_count, 2);
    for index in 0..layout.button_count {
        let button = layout.button_rect(index).expect("window button");
        assert!(
            button.right() <= layout.clock.x,
            "buttons overlap the clock"
        );
    }
    let mut off = Offscreen::new(1024, 768);
    de.render(&mut off.fb);
    assert!(count_color(&off, layout.clock, de.palette.text_dim) > 5);
}
