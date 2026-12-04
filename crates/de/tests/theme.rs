//! Pixel tests for the Orchis-inspired (Material) look: palettes, rounded
//! corners, elevation shadows, the focus line, the taskbar gradient and the
//! start menu panel.
//!
//! Everything runs against an offscreen `XRGB8888` framebuffer, like the kernel
//! blitting the ramfb buffer. The theme is global process state, so the tests in
//! this file serialise on [`LOCK`] and reset to the default theme first.

use std::sync::{Mutex, MutexGuard};

use rkos_de::app::{App, Canvas, Rect};
use rkos_de::theme::{
    self, Palette, Rgb, Theme, DEFAULT_PALETTE, DEFAULT_THEME, METRICS, PANEL_RADIUS,
    TASKBAR_BUTTON_RADIUS, WINDOW_RADIUS,
};
use rkos_de::wm::Desktop;
use rkos_gfx::{Color, Framebuffer, PixelFormat};

/// Serialises the tests: the theme is process-global.
static LOCK: Mutex<()> = Mutex::new(());

/// Take the test lock and reset the global theme to the default.
fn lock() -> MutexGuard<'static, ()> {
    let guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    theme::set_theme(Theme::default());
    guard
}

/// A minimal app: fills its client with the plain window colour.
struct MockApp;

impl App for MockApp {
    fn title(&self) -> &str {
        "theme"
    }

    fn preferred_size(&self) -> (i32, i32) {
        (400, 300)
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

    fn diff(&self, other: &[u32]) -> usize {
        self.backing
            .iter()
            .zip(other.iter())
            .filter(|(a, b)| a != b)
            .count()
    }
}

fn desktop() -> Desktop {
    let mut de = Desktop::new();
    de.set_screen_size(1024, 768);
    de
}

// ---------------------------------------------------------------------------
// Palettes and metrics
// ---------------------------------------------------------------------------

#[test]
fn orchis_palette_is_the_default() {
    let _guard = lock();
    let orchis = Palette::orchis_dark();
    assert_eq!(Palette::dark(), orchis, "dark() is the compatibility alias");
    assert_eq!(Palette::default(), orchis);
    assert_eq!(DEFAULT_PALETTE, orchis);
    assert_eq!(Desktop::new().palette, orchis);
    assert_eq!(theme::current(), DEFAULT_THEME);
    assert_eq!(theme::current().palette, orchis);
    assert_eq!(theme::current().radius, WINDOW_RADIUS as u8);
    assert_eq!(theme::current().accent, Rgb::from_color(orchis.accent));

    // The documented Orchis-inspired tokens.
    assert_eq!(orchis.desktop, Color::hex(0x1a1b1e));
    assert_eq!(orchis.window, Color::hex(0x212227));
    assert_eq!(orchis.window_focused, Color::hex(0x26272c));
    assert_eq!(orchis.text, Color::hex(0xe6e6e9));
    assert_eq!(orchis.text_dim, Color::hex(0xa6a8b0));
    assert_eq!(orchis.accent, Color::hex(0x7c6cf5));
    assert_eq!(orchis.accent_hover, Color::hex(0x8f82ff));
    assert_eq!(orchis.secondary, Color::hex(0x4f9cf9));
    assert_eq!(orchis.success, Color::hex(0x4caf50));
    assert_eq!(orchis.warn, Color::hex(0xffb74d));
    assert_eq!(orchis.error, Color::hex(0xef5350));
}

#[test]
fn classic_palette_stays_available_and_metrics_are_material() {
    let _guard = lock();
    let classic = Palette::classic();
    assert_eq!(classic.accent, Color::hex(0x7ee787));
    assert_ne!(classic.desktop, Palette::orchis_dark().desktop);

    // Material metrics: 24px title bar, 1px contour, rounded shapes.
    assert_eq!(METRICS.titlebar_h, 24);
    assert_eq!(METRICS.border, 1);
    assert_eq!(WINDOW_RADIUS, 10);
    assert_eq!(PANEL_RADIUS, 12);
    assert_eq!(TASKBAR_BUTTON_RADIUS, 8);
}

// ---------------------------------------------------------------------------
// Window shapes and elevation
// ---------------------------------------------------------------------------

#[test]
fn window_corners_are_rounded_and_the_centre_is_filled() {
    let _guard = lock();
    let mut de = desktop();
    let mut off = Offscreen::new(1024, 768);
    // Baseline without any window: the rounded corners must show it again.
    de.render(&mut off.fb);

    let id = de.open(MockApp);
    de.set_window_rect(id, Rect::new(100, 100, 400, 300));
    let rect = de.window(id).unwrap().rect;
    de.render(&mut off.fb);

    // The four outer corners are cut: they show the shadow/desktop instead of
    // the frame or the client colour. A square window would paint the frame
    // accent there.
    let luma = |color: Color| color.r as i32 + color.g as i32 + color.b as i32;
    let top_left = off.pixel(rect.x, rect.y).expect("corner pixel");
    assert_ne!(Some(top_left), Some(de.palette.accent));
    assert_ne!(Some(top_left), Some(de.palette.window));
    assert!(
        luma(top_left) < luma(de.palette.window),
        "corner must be dark"
    );
    assert!(luma(top_left) < luma(de.palette.accent));
    // The top-right corner is cut as well (a square window would show client
    // colour below the title bar).
    assert_ne!(
        off.pixel(rect.right() - 1, rect.y + rect.h - 1),
        Some(de.palette.window)
    );
    // The straight edges are *not* cut: the middle of the bottom edge is the
    // 1px contour, one row above it the client area.
    assert_eq!(
        off.pixel(rect.x + rect.w / 2, rect.bottom() - 1),
        Some(de.palette.accent)
    );
    assert_eq!(
        off.pixel(rect.x + rect.w / 2, rect.bottom() - 2),
        Some(de.palette.window)
    );

    // Rounded top-left arc: a few pixels inside the corner the title bar
    // gradient is visible, while the outermost pixel is cut away.
    assert_eq!(
        off.pixel(rect.x + 6, rect.y + 6),
        Some(
            de.palette
                .titlebar_row(true, 6 - METRICS.border, METRICS.titlebar_h,)
        ),
        "corner arc should be cut"
    );

    // The centre is the client area, the left edge the 1px accent contour.
    assert_eq!(
        off.pixel(rect.x + rect.w / 2, rect.y + rect.h / 2),
        Some(de.palette.window)
    );
    assert_eq!(
        off.pixel(rect.x, rect.y + rect.h / 2),
        Some(de.palette.accent)
    );
}

#[test]
fn window_elevation_shadow_is_visible() {
    let _guard = lock();
    let mut de = desktop();
    let mut off = Offscreen::new(1024, 768);
    de.render(&mut off.fb);
    let baseline = off.backing.clone();

    let id = de.open(MockApp);
    de.set_window_rect(id, Rect::new(100, 100, 400, 300));
    let rect = de.window(id).unwrap().rect;
    de.render(&mut off.fb);

    // Directly below the window the innermost (darkest) shadow layer lies.
    let below = off.pixel(rect.x + rect.w / 2, rect.bottom() + 1);
    assert_eq!(below, Some(de.palette.shadow));
    assert_ne!(below, Some(Color::from_rgb32(baseline[101 * 1024 + 300])));

    // To the right of the frame the lighter outer layers fade towards the
    // desktop.
    let side = off.pixel(rect.right() + 1, rect.y + rect.h / 2);
    assert_ne!(side, Some(Color::from_rgb32(baseline[250 * 1024 + 501])));
}

#[test]
fn focused_window_has_an_accent_line_under_the_titlebar() {
    let _guard = lock();
    let mut de = desktop();
    let a = de.open(MockApp);
    let b = de.open(MockApp);
    de.set_window_rect(a, Rect::new(40, 40, 400, 300));
    de.set_window_rect(b, Rect::new(500, 300, 400, 300));
    let mut off = Offscreen::new(1024, 768);
    de.render(&mut off.fb);

    // b is focused: accent line at the bottom of its title bar.
    let front = de.window(b).unwrap().titlebar_rect();
    assert_eq!(
        off.pixel(front.x + 30, front.bottom() - 1),
        Some(de.palette.accent)
    );
    assert_eq!(
        off.pixel(front.x + 30, front.bottom() - 2),
        Some(de.palette.accent)
    );
    // a is not focused but visible left of b.
    let back = de.window(a).unwrap().titlebar_rect();
    assert_ne!(
        off.pixel(back.x + 30, back.bottom() - 1),
        Some(de.palette.accent)
    );
}

// ---------------------------------------------------------------------------
// Taskbar and start menu
// ---------------------------------------------------------------------------

#[test]
fn taskbar_has_a_gradient_and_a_thin_accent_edge() {
    let _guard = lock();
    let mut de = desktop();
    de.set_clock("20:15");
    let mut off = Offscreen::new(1024, 768);
    de.render(&mut off.fb);

    let bar = de.taskbar_layout().bar;
    assert_eq!(off.pixel(1, bar.y), Some(de.palette.taskbar_edge()));
    assert_eq!(
        off.pixel(1, bar.y + 2),
        Some(de.palette.taskbar_row(2, bar.h)),
        "gradient row 2"
    );
    assert_eq!(
        off.pixel(1, bar.bottom() - 1),
        Some(de.palette.taskbar_row(bar.h - 1, bar.h))
    );
    assert_ne!(
        off.pixel(1, bar.y + 1),
        off.pixel(1, bar.bottom() - 1),
        "the taskbar must not be a flat colour"
    );
    // The `[F1]` hint is a pill: its border is not the flat taskbar colour.
    let help = de.taskbar_layout().help;
    assert_eq!(
        off.pixel(help.x + 2, bar.y + 15),
        Some(de.palette.pill_border(false))
    );
}

#[test]
fn start_menu_panel_is_rounded_and_fades_in() {
    let _guard = lock();
    let mut de = desktop();
    de.set_launchers(&[(1, "Terminal"), (2, "Sysinfo")]);
    let mut off = Offscreen::new(1024, 768);

    // Drive the fade with an explicit clock: the first frame is blended.
    de.pointer_tick(1_000);
    de.open_start_menu();
    de.render(&mut off.fb);
    let menu = de.start_menu_rect();
    let first_frame = off.snapshot();
    // The very corner is cut, the middle of the header is the panel header.
    assert_ne!(off.pixel(menu.x, menu.y), Some(de.palette.panel_bg()));
    assert_ne!(off.pixel(menu.x, menu.y), Some(de.palette.frame(true)));

    // Each animation step changes the pixels and asks for another frame.
    assert!(de.pointer_tick(1_050), "fading keeps the loop redrawing");
    de.render(&mut off.fb);
    assert!(
        off.diff(&first_frame) > 0,
        "the fade-in must change the panel colours"
    );

    // The fully faded panel is opaque and stays that way.
    assert!(!de.pointer_tick(1_200), "fade finished");
    de.render(&mut off.fb);
    assert_eq!(
        off.pixel(menu.x + 100, menu.y + 20),
        Some(de.palette.panel_header())
    );
    assert_eq!(
        off.pixel(menu.x, menu.y + menu.h / 2),
        Some(de.palette.frame(true)),
        "1px accent contour on the left edge"
    );

    let frame = off.snapshot();
    de.render(&mut off.fb);
    assert_eq!(off.diff(&frame), 0, "render stays idempotent");
    assert!(!de.pointer_tick(2_000), "fade finished, nothing to animate");
}

#[test]
fn classic_and_light_use_the_global_theme_and_keep_the_shapes() {
    let _guard = lock();
    for palette in [Palette::classic(), Palette::orchis_light()] {
        let mut de = desktop();
        assert!(de.set_theme(Theme::from_palette(palette)));
        let id = de.open(MockApp);
        de.set_window_rect(id, Rect::new(100, 100, 400, 300));
        let mut off = Offscreen::new(1024, 768);
        de.render(&mut off.fb);
        assert_eq!(de.palette, palette, "render picks up the global theme");

        let rect = de.window(id).unwrap().rect;
        let titlebar = de.window(id).unwrap().titlebar_rect();
        // Same rounded shapes, only the colours changed.
        assert_ne!(
            off.pixel(rect.x, rect.y),
            Some(palette.accent),
            "corner is still cut"
        );
        assert_eq!(off.pixel(rect.x, rect.y + rect.h / 2), Some(palette.accent));
        assert_eq!(
            off.pixel(rect.x + rect.w / 2, rect.y + rect.h / 2),
            Some(palette.window)
        );
        assert_eq!(
            off.pixel(titlebar.x + 30, titlebar.bottom() - 1),
            Some(palette.accent),
            "focus line follows the palette accent"
        );
    }
}

// ---------------------------------------------------------------------------
// Runtime theme switching
// ---------------------------------------------------------------------------

#[test]
fn set_theme_changes_the_rendered_window_colour() {
    let _guard = lock();
    let mut de = desktop();
    let id = de.open(MockApp);
    de.set_window_rect(id, Rect::new(100, 100, 400, 300));
    let mut off = Offscreen::new(1024, 768);
    let rect = de.window(id).unwrap().rect;
    let center = (rect.x + rect.w / 2, rect.y + rect.h / 2);

    de.render(&mut off.fb);
    assert_eq!(
        off.pixel(center.0, center.1),
        Some(Palette::orchis_dark().window)
    );

    let generation = theme::global_generation();
    assert!(de.set_theme(Theme::from_palette(Palette::classic())));
    assert!(theme::global_generation() > generation, "generation rises");
    assert_eq!(de.theme_generation(), theme::global_generation());
    de.render(&mut off.fb);
    assert_eq!(
        off.pixel(center.0, center.1),
        Some(Palette::classic().window)
    );
}

#[test]
fn set_theme_is_idempotent_and_keeps_the_generation() {
    let _guard = lock();
    let mut de = desktop();
    let theme = Theme::from_palette(Palette::classic());
    assert!(de.set_theme(theme));
    let generation = theme::global_generation();
    assert!(!de.set_theme(theme), "equal theme is a no-op");
    assert_eq!(theme::global_generation(), generation);

    // And the rendered frame stays identical.
    let id = de.open(MockApp);
    de.set_window_rect(id, Rect::new(100, 100, 400, 300));
    let mut off = Offscreen::new(1024, 768);
    de.render(&mut off.fb);
    let frame = off.snapshot();
    de.render(&mut off.fb);
    assert_eq!(off.diff(&frame), 0);
}

#[test]
fn accent_override_recolours_frame_and_focus_line() {
    let _guard = lock();
    let accent = Rgb::hex(0xff8800);
    let mut de = desktop();
    assert!(de.set_theme(Theme::default().with_accent(accent)));
    assert_eq!(de.palette.accent, Color::hex(0xff8800));
    assert_eq!(
        de.palette.accent_hover,
        accent.lighten(12).to_color(),
        "hover is derived from the override"
    );

    let id = de.open(MockApp);
    de.set_window_rect(id, Rect::new(100, 100, 400, 300));
    let rect = de.window(id).unwrap().rect;
    let titlebar = de.window(id).unwrap().titlebar_rect();
    let mut off = Offscreen::new(1024, 768);
    de.render(&mut off.fb);
    assert_eq!(
        off.pixel(rect.x, rect.y + rect.h / 2),
        Some(Color::hex(0xff8800))
    );
    assert_eq!(
        off.pixel(titlebar.x + 30, titlebar.bottom() - 1),
        Some(Color::hex(0xff8800))
    );
}

#[test]
fn theme_radius_controls_the_window_corners() {
    let _guard = lock();
    let mut de = desktop();
    assert!(de.set_theme(Theme::default().with_radius(0)));
    let id = de.open(MockApp);
    de.set_window_rect(id, Rect::new(100, 100, 400, 300));
    let rect = de.window(id).unwrap().rect;
    let mut off = Offscreen::new(1024, 768);
    de.render(&mut off.fb);
    // Radius 0: the corner is the frame itself.
    assert_eq!(off.pixel(rect.x, rect.y), Some(de.palette.accent));
    assert_eq!(off.pixel(rect.right() - 1, rect.y), Some(de.palette.accent));

    // Back to the default radius: the corner is cut again.
    assert!(de.set_theme(Theme::default()));
    de.render(&mut off.fb);
    assert_ne!(off.pixel(rect.x, rect.y), Some(de.palette.accent));
}

#[test]
fn light_palette_has_the_documented_tokens() {
    let _guard = lock();
    let light = Palette::orchis_light();
    assert_eq!(light.desktop, Color::hex(0xf5f5f7));
    assert_eq!(light.window, Color::hex(0xffffff));
    assert_eq!(light.window_focused, Color::hex(0xececf0));
    assert_eq!(light.text, Color::hex(0x1c1c1e));
    assert_eq!(light.text_dim, Color::hex(0x5c5c66));
    assert_eq!(light.accent, Palette::orchis_dark().accent);
}

#[test]
fn set_theme_survives_reads_from_the_renderer() {
    let _guard = lock();
    // A renderer snapshot must equal what set_theme installed, also for radii.
    let theme = Theme::new(Palette::classic(), 4, Rgb::hex(0x00c853));
    theme::set_theme(theme);
    assert_eq!(theme::current(), theme);
    assert_eq!(theme::current().window_radius(), 4);
    assert_eq!(theme::current().panel_radius(), 6);
    assert_eq!(theme::current().taskbar_button_radius(), 2);
    assert_eq!(theme::current().palette.accent, Color::hex(0x00c853));
}

#[test]
fn desktop_selects_named_themes_from_config_strings() {
    let _guard = lock();
    let mut de = desktop();

    // Name only: the palette's own accent is kept.
    assert!(de.set_theme_name("classic", None));
    assert_eq!(de.palette, Palette::classic());
    assert_eq!(de.theme().palette, Palette::classic());

    // Unknown names fall back to the default look (and do change here).
    assert!(de.set_theme_name("nope", None));
    assert_eq!(de.palette, Palette::orchis_dark());

    // Light palette with an accent override, radius preserved.
    let radius = de.theme().radius;
    assert!(de.set_theme_name("orchis_light", Some(0x00c853)));
    assert_eq!(de.palette.window, Palette::orchis_light().window);
    assert_eq!(de.palette.accent, Color::hex(0x00c853));
    assert_eq!(
        de.palette.accent_hover,
        Rgb::hex(0x00c853).lighten(12).to_color()
    );
    assert_eq!(de.theme().radius, radius);

    // Re-applying the same name is a no-op and does not bump the generation.
    let generation = theme::global_generation();
    assert!(!de.set_theme_name("orchis_light", Some(0x00c853)));
    assert_eq!(theme::global_generation(), generation);
}

#[test]
fn theme_name_re_export_matches_the_config_type() {
    let _guard = lock();
    // `rkos_de::theme::ThemeName` is the one enum from `rkos-config`.
    type Name = rkos_de::theme::ThemeName;
    assert!(Name::ALL.len() >= 3);
    assert_eq!(Name::parse("ORCHIS_LIGHT"), Some(Name::OrchisLight));
    assert_eq!(Name::OrchisDark.as_str(), "orchis-dark");
    assert_eq!(Name::Classic.label(), "Classic");
    assert_eq!(
        rkos_de::theme::palette_for(Name::OrchisLight),
        Palette::orchis_light()
    );
    assert_eq!(
        rkos_de::theme::palette_for(Name::System7),
        Palette::system7()
    );
}

#[test]
fn switching_to_system7_changes_workspace_and_clears_minimize() {
    let _guard = lock();
    let mut de = desktop();
    let id = de.open(MockApp);
    de.minimize(id);
    assert!(de.window(id).unwrap().minimized);

    assert!(de.set_theme_name("system7", Some(0x00c853)));
    assert!(de.is_system7());
    assert!(!de.window(id).unwrap().minimized, "no minimize in System 7");
    // Square chrome, menu bar instead of a bottom taskbar.
    assert_eq!(de.theme().radius, 0);
    assert_eq!(de.workspace().y, rkos_de::system7::MENU_BAR_H);
    assert_eq!(de.taskbar_layout().bar.y, 0);
    assert_eq!(de.taskbar_layout().bar.h, rkos_de::system7::MENU_BAR_H);
    assert_eq!(de.taskbar_layout().button_count, 0);
    // The accent override cannot introduce a colour into the 1-bit palette.
    assert_eq!(de.palette.accent, Color::rgb(0, 0, 0));

    // Back to a Material theme restores the bottom taskbar.
    assert!(de.set_theme_name("orchis-dark", None));
    assert!(!de.is_system7());
    assert_eq!(de.workspace().y, 0);
    assert_eq!(de.taskbar_layout().bar.h, METRICS.taskbar_h);
}
