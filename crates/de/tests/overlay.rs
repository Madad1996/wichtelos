//! Host tests for the FPS/profiler overlay (F9).
//!
//! The overlay is a fixed-size statistics buffer plus a panel; these tests
//! drive it with a known frame-time sequence, draw it into an offscreen
//! framebuffer and check that it toggles globally (also in front of a modal
//! dialog and the start menu).

use rkos_de::overlay::{PerfOverlay, FRAME_SLOTS};
use rkos_de::theme::Palette;
use rkos_de::Desktop;
use rkos_gfx::{Color, Framebuffer, PixelFormat};
use rkos_terminal::Key;

struct Offscreen {
    backing: Vec<u32>,
    fb: Framebuffer,
}

impl Offscreen {
    fn new(width: usize, height: usize) -> Self {
        let mut backing = vec![0u32; width * height];
        let ptr = backing.as_mut_ptr() as *mut u8;
        // SAFETY: `backing` owns `width * height` u32s and outlives the view.
        let fb = unsafe { Framebuffer::new_ram(ptr, width, height, width, PixelFormat::Rgb32) }
            .expect("valid framebuffer geometry");
        Self { backing, fb }
    }

    fn pixel(&self, x: i32, y: i32) -> Option<Color> {
        self.fb.get_pixel(x, y)
    }
}

const BACKGROUND: Color = Color::rgb(0x1a, 0x1b, 0x1e);

fn clear(screen: &mut Offscreen) {
    screen.fb.clear(BACKGROUND);
}

#[test]
fn fps_and_frame_time_stats_from_known_sequence() {
    let mut overlay = PerfOverlay::new();
    overlay.set_visible(true);

    // 120 frames alternating 17/18 ms: 17.5 ms average, ~57 fps.
    let mut now = 0u64;
    for index in 0..=FRAME_SLOTS as u64 {
        let interval = if index % 2 == 0 { 17 } else { 18 };
        overlay.note_frame(now, now + 2, 4096, 5);
        now += interval;
    }

    assert_eq!(overlay.frames_recorded(), FRAME_SLOTS);
    let (min, avg, max) = overlay.frame_time();
    assert!((min - 17.0).abs() < 0.01, "min frame time {min}");
    assert!((max - 18.0).abs() < 0.01, "max frame time {max}");
    assert!((avg - 17.5).abs() < 0.2, "avg frame time {avg}");
    let fps = overlay.fps();
    assert!((fps - 57.0).abs() <= 2.0, "1 s FPS window: {fps}");

    // A single 43 ms hitch becomes max and shifts the average, not min.
    let hitch = now + 26; // 43 ms after the last frame start
    overlay.note_frame(hitch, hitch + 3, 8192, 12);
    let (min, avg, max) = overlay.frame_time();
    assert!((min - 17.0).abs() < 0.01, "min after hitch {min}");
    assert!((max - 43.0).abs() < 0.01, "max after hitch {max}");
    assert!(avg > 17.5 && avg < 18.5, "avg after hitch {avg}");
    assert_eq!(overlay.frame_bytes(), 8192);
    assert_eq!(overlay.dirty_pct(), 12);
}

#[test]
fn idle_gap_resets_the_window_instead_of_a_bogus_frame_time() {
    let mut overlay = PerfOverlay::new();
    overlay.set_visible(true);
    overlay.note_frame(0, 1, 0, 0);
    overlay.note_frame(16, 17, 0, 0);
    assert_eq!(overlay.frames_recorded(), 1);

    // More than IDLE_GAP_MS without a present: the window starts fresh.
    overlay.note_frame(1000, 1001, 0, 0);
    assert_eq!(overlay.frames_recorded(), 0);
    assert_eq!(overlay.fps(), 0.0);
    assert_eq!(overlay.frame_time(), (0.0, 0.0, 0.0));
}

#[test]
fn draw_without_frames_is_a_visible_panel_and_does_not_panic() {
    let palette = Palette::orchis_dark();
    let mut screen = Offscreen::new(640, 400);

    let mut overlay = PerfOverlay::new();
    clear(&mut screen);
    overlay.draw(&mut screen.fb, &palette);
    assert_eq!(
        screen.pixel(20, 20),
        Some(BACKGROUND),
        "hidden overlay must not paint"
    );

    overlay.set_visible(true);
    overlay.draw(&mut screen.fb, &palette);
    assert_ne!(screen.pixel(20, 20), Some(BACKGROUND), "panel body missing");
    // Accent edge on the left of the panel.
    assert_eq!(screen.pixel(12, 30), Some(palette.accent));
    // The panel is translucent: the dark background stays visible underneath,
    // but is darkened by the source-over blend.
    assert_ne!(
        screen.pixel(20, 20),
        Some(Color::rgba(0x0d, 0x0f, 0x13, 0xd8))
    );
}

#[test]
fn sparkline_and_client_rows_are_drawn() {
    let palette = Palette::orchis_dark();
    let mut screen = Offscreen::new(640, 400);
    clear(&mut screen);

    let mut overlay = PerfOverlay::new();
    overlay.set_visible(true);
    for index in 0..60u64 {
        overlay.note_frame(index * 16, index * 16 + 2, 4096, 4);
    }
    overlay.set_heap(9 * 1024 * 1024, 32 * 1024 * 1024);
    overlay.set_scene(4, 3);
    overlay.push_client(3, 58.2, "gb");
    overlay.push_client(1, 60.0, "terminal");
    overlay.draw(&mut screen.fb, &palette);

    // Sparkline bar near the bottom edge of the spark area (x=24, y=51).
    assert_eq!(screen.pixel(24, 51), Some(palette.accent));
    // The panel grew for the two client rows.
    assert_ne!(screen.pixel(20, 160), Some(BACKGROUND));
    assert_eq!(overlay.client_count(), 2);
    assert_eq!(overlay.client(0).map(|row| row.name()), Some("gb"));
    assert_eq!(overlay.client(1).map(|row| row.name()), Some("terminal"));
}

#[test]
fn system7_theme_draws_black_and_white() {
    let palette = Palette::system7();
    let mut screen = Offscreen::new(640, 400);
    clear(&mut screen);
    let mut overlay = PerfOverlay::new();
    overlay.set_visible(true);
    overlay.note_frame(0, 1, 0, 0);
    overlay.note_frame(16, 17, 0, 0);
    overlay.draw(&mut screen.fb, &palette);
    assert_eq!(screen.pixel(13, 20), Some(Color::rgb(0, 0, 0)));
    assert_eq!(screen.pixel(16, 20), Some(Color::rgb(255, 255, 255)));
}

#[test]
fn f9_toggles_the_overlay_globally() {
    let mut desktop = Desktop::new();
    assert!(!desktop.perf_overlay().visible());
    assert!(desktop.handle_key(Key::F(9)));
    assert!(desktop.perf_overlay().visible());

    // Modal dialog in front: F9 still toggles.
    assert!(desktop.show_dialog("Test", "Dialog"));
    assert!(desktop.handle_key(Key::F(9)));
    assert!(!desktop.perf_overlay().visible());

    // Start menu open: F9 still toggles and the menu stays open.
    desktop.toggle_start_menu();
    assert!(desktop.handle_key(Key::F(9)));
    assert!(desktop.perf_overlay().visible());
    assert!(desktop.start_menu_open());
}

#[test]
fn fps_is_the_inverse_of_the_mean_frame_time() {
    let mut overlay = PerfOverlay::new();
    overlay.set_visible(true);
    // 60 frames at exactly 17 ms: 1000 / 17 = 58.8 fps, not the raw frame
    // count of the last second.
    let mut now = 0u64;
    for _ in 0..60 {
        overlay.note_frame(now, now + 2, 0, 0);
        now += 17;
    }
    let (_, avg, _) = overlay.frame_time();
    assert!((avg - 17.0).abs() < 0.01, "avg frame time {avg}");
    let fps = overlay.fps();
    assert!((58.0..=59.5).contains(&fps), "fps must be 1000/avg: {fps}");
    assert!((1000.0 / avg - fps).abs() <= 1.0, "fps {fps} vs 1000/avg");
}
