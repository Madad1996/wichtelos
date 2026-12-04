//! Host tests for the desktop wallpaper: decode-free `Image` injection,
//! drawing below the windows, the `none` fallback and rescaling on a display
//! mode change.

use rkos_de::app::{App, Canvas, Rect};
use rkos_de::image::{Filter, Image};
use rkos_de::theme::{self, Palette, Theme};
use rkos_de::wm::{Desktop, WALLPAPER_FILTER};
use rkos_gfx::{Color, Framebuffer, PixelFormat};

/// Solid-colour test image.
fn solid(width: u32, height: u32, color: [u8; 4]) -> Image {
    let mut rgba = Vec::new();
    for _ in 0..width * height {
        rgba.extend_from_slice(&color);
    }
    Image::from_rgba(width, height, rgba).expect("valid test image")
}

/// Simple app that paints its client with the palette window colour.
struct MockApp;

impl App for MockApp {
    fn title(&self) -> &str {
        "wallpaper"
    }

    fn preferred_size(&self) -> (i32, i32) {
        (120, 80)
    }

    fn draw(&mut self, fb: &mut Framebuffer, rect: Rect, palette: &Palette) {
        Canvas::new(fb, rect).clear(palette.window);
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
        // SAFETY: the Vec owns the allocation and outlives the framebuffer.
        let fb = unsafe { Framebuffer::new_ram(ptr, width, height, width, PixelFormat::Rgb32) }
            .expect("valid framebuffer");
        Self { backing, fb }
    }

    fn pixel(&self, x: i32, y: i32) -> Color {
        self.fb.get_pixel(x, y).expect("inside framebuffer")
    }
}

/// Serialises the tests: the theme is process-global.
static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn lock() -> std::sync::MutexGuard<'static, ()> {
    let guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    theme::set_theme(Theme::default());
    guard
}

fn desktop(width: i32, height: i32) -> Desktop {
    let mut desktop = Desktop::new();
    desktop.set_screen_size(width, height);
    desktop
}

#[test]
fn wallpaper_is_drawn_below_windows() {
    let _guard = lock();
    let mut desktop = desktop(320, 200);
    let red = solid(320, 200, [220, 20, 20, 255]);
    assert!(desktop.set_wallpaper(red.clone()));
    assert!(desktop.has_wallpaper());
    assert_eq!(desktop.wallpaper().unwrap().placement().width, 320);
    assert_eq!(desktop.wallpaper().unwrap().placement().height, 200);
    assert_eq!(WALLPAPER_FILTER, Filter::Bilinear);

    let mut off = Offscreen::new(320, 200);
    desktop.render(&mut off.fb);
    assert_eq!(off.pixel(4, 4), Color::rgb(220, 20, 20));

    // A window covers the wallpaper with its own palette colour.
    desktop.open(MockApp);
    desktop.render(&mut off.fb);
    let window = desktop.windows[0].rect;
    assert_eq!(
        off.pixel(window.x + window.w / 2, window.y + window.h / 2),
        Palette::default().window
    );
    // Outside the window the wallpaper is still visible.
    assert_eq!(off.pixel(2, 2), Color::rgb(220, 20, 20));
}

#[test]
fn no_wallpaper_falls_back_to_the_theme_background() {
    let _guard = lock();
    let mut desktop = desktop(320, 200);
    let mut off = Offscreen::new(320, 200);
    desktop.render(&mut off.fb);
    let palette = Palette::default();
    // Orchis draws the gradient starting at `desktop`.
    assert_eq!(off.pixel(0, 0), palette.desktop);

    // Explicit `none` behaves like a fresh desktop.
    if desktop.set_wallpaper(solid(4, 4, [1, 2, 3, 255])) {
        assert!(desktop.clear_wallpaper());
    }
    desktop.render(&mut off.fb);
    assert_eq!(off.pixel(0, 0), palette.desktop);
    assert!(!desktop.has_wallpaper());
}

#[test]
fn system7_keeps_dither_until_a_wallpaper_is_set() {
    let _guard = lock();
    let mut desktop = desktop(320, 200);
    assert!(desktop.set_theme_name("system7", None));
    let mut off = Offscreen::new(320, 200);
    desktop.render(&mut off.fb);
    // Checkerboard: neighbouring pixels differ (below the 22px menu bar).
    assert_ne!(off.pixel(0, 30), off.pixel(1, 30));

    assert!(desktop.set_wallpaper(solid(320, 200, [10, 200, 30, 255])));
    desktop.render(&mut off.fb);
    assert_eq!(off.pixel(0, 30), Color::rgb(10, 200, 30));

    assert!(desktop.clear_wallpaper());
    desktop.render(&mut off.fb);
    assert_ne!(off.pixel(0, 30), off.pixel(1, 30));
}

#[test]
fn display_mode_change_rescales_from_the_source() {
    let _guard = lock();
    let mut desktop = desktop(320, 200);
    // A square image is letterboxed at 320x200 (200x200, x = 60)...
    assert!(desktop.set_wallpaper(solid(10, 10, [0, 0, 255, 255])));
    let mut off = Offscreen::new(320, 200);
    desktop.render(&mut off.fb);
    assert_eq!(off.pixel(0, 0), Palette::default().desktop);
    assert_eq!(off.pixel(60, 0), Color::rgb(0, 0, 255));
    assert_eq!(desktop.wallpaper().unwrap().placement().x, 60);

    // ...and at 200x320 the bars move to the top/bottom.
    desktop.set_screen_size(200, 320);
    let mut off = Offscreen::new(200, 320);
    desktop.render(&mut off.fb);
    assert_eq!(off.pixel(0, 0), Palette::default().desktop);
    assert_eq!(off.pixel(0, 60), Color::rgb(0, 0, 255));
    assert_eq!(desktop.wallpaper().unwrap().placement().y, 60);

    // The cached copy always matches the screen exactly.
    let wallpaper = desktop.wallpaper().unwrap();
    assert_eq!(wallpaper.pixels().len(), 200 * 320);
    assert_eq!(wallpaper.placement().width, 200);
    assert_eq!(wallpaper.placement().height, 200);
}

#[test]
fn wallpaper_letterbox_uses_the_theme_background() {
    let _guard = lock();
    let mut desktop = desktop(100, 100);
    // Wide image: 100x50, bars at the top and bottom.
    assert!(desktop.set_wallpaper(solid(4, 2, [255, 255, 255, 255])));
    let mut off = Offscreen::new(100, 100);
    desktop.render(&mut off.fb);
    assert_eq!(off.pixel(0, 0), Palette::default().desktop);
    assert_eq!(off.pixel(50, 50), Color::WHITE);

    // A light theme rescales the cached letterbox colour.
    assert!(desktop.set_theme_name("orchis-light", None));
    let light = Palette::orchis_light();
    assert_eq!(
        desktop.wallpaper().unwrap().pixels()[0],
        light.desktop.to_rgb32()
    );
    desktop.render(&mut off.fb);
    assert_eq!(off.pixel(0, 0), light.desktop);
}

#[test]
fn invalid_wallpaper_does_not_replace_the_active_one() {
    let _guard = lock();
    let mut desktop = desktop(64, 64);
    assert!(desktop.set_wallpaper(solid(8, 8, [7, 8, 9, 255])));
    // Wrong buffer size is rejected before touching the active wallpaper.
    assert!(!desktop.set_wallpaper_rgba(vec![0; 10], 4, 4));
    assert_eq!(
        desktop.wallpaper().unwrap().image().pixel(0, 0),
        Some([7, 8, 9, 255])
    );
}
