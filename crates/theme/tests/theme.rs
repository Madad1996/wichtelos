//! Tests for the standalone theme crate: palettes, names, accent override and
//! the global runtime theme.

use std::sync::{Mutex, MutexGuard};

use rkos_config::ThemeName as ConfigThemeName;
use rkos_gfx::Color;
use rkos_theme::{
    current, global_generation, palette_for, set_theme, Palette, Rgb, Theme, ThemeName,
    DEFAULT_THEME, MENU_HEADER_H, METRICS, PANEL_RADIUS, TASKBAR_BUTTON_RADIUS, WINDOW_RADIUS,
};

/// The global theme is process state: tests in this file serialise.
static LOCK: Mutex<()> = Mutex::new(());

fn lock() -> MutexGuard<'static, ()> {
    let guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    set_theme(DEFAULT_THEME);
    guard
}

// ---------------------------------------------------------------------------
// Palettes
// ---------------------------------------------------------------------------

#[test]
fn palettes_have_the_documented_tokens() {
    let dark = Palette::orchis_dark();
    assert_eq!(dark.desktop, Color::hex(0x1a1b1e));
    assert_eq!(dark.window, Color::hex(0x212227));
    assert_eq!(dark.window_focused, Color::hex(0x26272c));
    assert_eq!(dark.text, Color::hex(0xe6e6e9));
    assert_eq!(dark.text_dim, Color::hex(0xa6a8b0));
    assert_eq!(dark.accent, Color::hex(0x7c6cf5));
    assert_eq!(dark.accent_hover, Color::hex(0x8f82ff));
    assert_eq!(dark.secondary, Color::hex(0x4f9cf9));
    assert_eq!(dark.success, Color::hex(0x4caf50));
    assert_eq!(dark.warn, Color::hex(0xffb74d));
    assert_eq!(dark.error, Color::hex(0xef5350));

    let light = Palette::orchis_light();
    assert_eq!(light.desktop, Color::hex(0xf5f5f7));
    assert_eq!(light.window, Color::hex(0xffffff));
    assert_eq!(light.window_focused, Color::hex(0xececf0));
    assert_eq!(light.text, Color::hex(0x1c1c1e));
    assert_eq!(light.text_dim, Color::hex(0x5c5c66));
    assert_eq!(light.accent, dark.accent);

    let classic = Palette::classic();
    assert_eq!(classic.accent, Color::hex(0x7ee787));
    assert_eq!(Palette::dark(), Palette::orchis_dark());
    assert_eq!(Palette::default(), Palette::orchis_dark());
}

#[test]
fn derived_colours_keep_their_contract() {
    let palette = Palette::orchis_dark();
    assert_eq!(palette.frame(true), palette.accent);
    assert_eq!(palette.frame(false), palette.border);
    assert_eq!(palette.titlebar_bg(false), palette.titlebar);
    assert_eq!(palette.window_bg(true), palette.window_focused);
    assert_eq!(palette.title_text(false), palette.text_dim);

    // Gradients run from the light top to the base colour.
    assert_eq!(
        palette.titlebar_row(true, 0, 24),
        palette.titlebar_top(true)
    );
    assert_eq!(
        palette.titlebar_row(true, 23, 24),
        palette.titlebar_bg(true)
    );
    assert_eq!(palette.taskbar_row(0, 30), palette.taskbar_top());
    assert_eq!(palette.taskbar_row(29, 30), palette.taskbar);
    assert_eq!(palette.taskbar_edge(), palette.taskbar_edge());
}

#[test]
fn with_accent_keeps_curated_hover_for_the_same_accent() {
    let palette = Palette::orchis_dark();
    let same = palette.with_accent(Rgb::from_color(palette.accent));
    assert_eq!(same.accent, palette.accent);
    assert_eq!(same.accent_hover, palette.accent_hover);

    let accent = Rgb::hex(0x00c853);
    let overridden = palette.with_accent(accent);
    assert_eq!(overridden.accent, Color::hex(0x00c853));
    assert_eq!(overridden.accent_hover, accent.lighten(12).to_color());
}

// ---------------------------------------------------------------------------
// Theme names
// ---------------------------------------------------------------------------

#[test]
fn theme_name_is_the_config_type() {
    // One enum, one serialisation format, one label: `rkos-theme` only
    // re-exports the type owned by `rkos-config`.
    let from_config: ConfigThemeName = ThemeName::OrchisLight;
    assert_eq!(from_config, ThemeName::OrchisLight);
    assert_eq!(ThemeName::ALL, ConfigThemeName::ALL);
    assert_eq!(
        ThemeName::OrchisDark.label(),
        ConfigThemeName::OrchisDark.label()
    );
}

#[test]
fn theme_names_roundtrip_and_have_labels() {
    assert_eq!(ThemeName::ALL.len(), 5);
    for name in ThemeName::ALL {
        assert_eq!(ThemeName::parse(name.as_str()), Some(name), "{name:?}");
        assert!(!name.label().is_empty());
        assert!(!name.as_str().is_empty());
    }
    assert_eq!(ThemeName::OrchisDark.as_str(), "orchis-dark");
    assert_eq!(ThemeName::Classic.as_str(), "classic");
    assert_eq!(ThemeName::OrchisLight.as_str(), "orchis-light");
    assert_eq!(ThemeName::OrchisDark.label(), "Orchis Dark");
    assert_eq!(ThemeName::Classic.label(), "Classic");
    assert_eq!(ThemeName::OrchisLight.label(), "Orchis Light");
    assert_eq!(ThemeName::System7.as_str(), "system7");
    assert_eq!(ThemeName::System7.label(), "System 7");
    assert_eq!(ThemeName::Symptom7.as_str(), "symptom7");
    assert_eq!(ThemeName::Symptom7.label(), "Symptom 7");
    // Palette per name.
    assert_eq!(palette_for(ThemeName::Classic), Palette::classic());
    assert_eq!(palette_for(ThemeName::OrchisLight), Palette::orchis_light());
    assert_eq!(palette_for(ThemeName::OrchisDark), Palette::orchis_dark());
    assert_eq!(palette_for(ThemeName::System7), Palette::system7());
    assert_eq!(palette_for(ThemeName::Symptom7), Palette::symptom7());
}

#[test]
fn symptom7_palette_uses_the_original_theme_colours() {
    let palette = Palette::symptom7();
    assert!(palette.system7, "Symptom 7 uses the square Macintosh chrome");
    assert!(palette.symptom7);
    assert!(!Palette::system7().symptom7);
    assert!(!Palette::orchis_dark().system7);

    // `gtk.css`: .background #efe8ef, .view #ffffff, borders/text #000000.
    assert_eq!(palette.desktop, Color::rgb(0xef, 0xe8, 0xef));
    assert_eq!(palette.window, Color::rgb(0xff, 0xff, 0xff));
    assert_eq!(palette.titlebar, Color::rgb(0xef, 0xe8, 0xef));
    assert_eq!(palette.taskbar, Color::rgb(0xef, 0xe8, 0xef));
    assert_eq!(palette.menu, Color::rgb(0xef, 0xe8, 0xef));
    assert_eq!(palette.border, Color::rgb(0x00, 0x00, 0x00));
    assert_eq!(palette.text, Color::rgb(0x00, 0x00, 0x00));
    // xfwm4 titlebar: highlight / stripe / bottom edge.
    assert_eq!(palette.grid, Color::rgb(0xcf, 0xc8, 0xff));
    assert_eq!(palette.text_dim, Color::rgb(0x70, 0x70, 0x70));
    assert_eq!(palette.secondary, Color::rgb(0xa0, 0xa0, 0xd0));
    // No elevation: the shadow colour is the desktop and the width is zero.
    assert_eq!(palette.shadow, palette.desktop);
    assert_eq!(Theme::from_name("symptom7", None, 10).shadow_width(), 0);
}

#[test]
fn symptom7_theme_ignores_accent_and_radius() {
    let theme = Theme::from_name("symptom7", Some(0x00_c8_53), 12);
    assert!(theme.is_system7());
    assert!(theme.is_symptom7());
    assert_eq!(theme.palette, Palette::symptom7());
    assert_eq!(theme.radius, 0);
    assert_eq!(theme.accent, Rgb::hex(0x00_00_00));
    assert_eq!(theme.window_radius(), 0);
}

#[test]
fn system7_palette_is_strictly_black_and_white() {
    let palette = Palette::system7();
    assert!(palette.system7);
    assert!(!Palette::orchis_dark().system7);
    assert!(!Palette::classic().system7);
    assert!(!Palette::orchis_light().system7);

    // Two colours only: the 1-bit look never mixes in a hue.
    for color in [
        palette.desktop,
        palette.window,
        palette.window_focused,
        palette.titlebar,
        palette.titlebar_focused,
        palette.taskbar,
        palette.menu,
        palette.desktop_bottom,
    ] {
        assert_eq!(color, Color::rgb(0xff, 0xff, 0xff), "{color:?}");
    }
    for color in [
        palette.border,
        palette.text,
        palette.text_dim,
        palette.accent,
        palette.warn,
        palette.secondary,
        palette.success,
        palette.error,
        palette.shadow,
        palette.grid,
    ] {
        assert_eq!(color, Color::rgb(0x00, 0x00, 0x00), "{color:?}");
    }
}

#[test]
fn symptom7_survives_the_global_theme_roundtrip() {
    let _guard = lock();
    let theme = Theme::from_name("symptom7", None, 10);
    set_theme(theme);
    let loaded = current();
    assert_eq!(loaded, theme);
    assert!(loaded.is_symptom7());
    assert_eq!(loaded.palette, Palette::symptom7());
    assert_eq!(loaded.palette.window, Color::rgb(0xff, 0xff, 0xff));
    assert_eq!(loaded.palette.desktop, Color::rgb(0xef, 0xe8, 0xef));
}

#[test]
fn system7_theme_ignores_accent_and_radius() {
    let theme = Theme::from_name("system7", Some(0x00_c8_53), 12);
    assert!(theme.is_system7());
    assert_eq!(theme.palette, Palette::system7());
    assert_eq!(theme.palette.accent, Color::rgb(0x00, 0x00, 0x00));
    assert_eq!(theme.radius, 0);
    assert_eq!(theme.accent, Rgb::hex(0x00_00_00));
    assert_eq!(theme.window_radius(), 0);
}

#[test]
fn theme_name_parse_is_lenient() {
    // `rkos-config` owns the parser: case-insensitive, `-`/`_` ignored.
    for text in [
        "orchis-dark",
        "ORCHIS-DARK",
        "Orchis_Dark",
        "orchis_dark",
        "OrchisDark",
    ] {
        assert_eq!(
            ThemeName::parse(text),
            Some(ThemeName::OrchisDark),
            "{text:?}"
        );
    }
    assert_eq!(ThemeName::parse("CLASSIC"), Some(ThemeName::Classic));
    assert_eq!(
        ThemeName::parse("Orchis_Light"),
        Some(ThemeName::OrchisLight)
    );
    assert_eq!(ThemeName::parse("nope"), None);
    assert_eq!(ThemeName::parse(""), None);
}

// ---------------------------------------------------------------------------
// Theme::from_name
// ---------------------------------------------------------------------------

#[test]
fn unknown_names_fall_back_to_orchis_dark() {
    let theme = Theme::from_name("does-not-exist", None, 10);
    assert_eq!(theme.palette, Palette::orchis_dark());
    assert_eq!(theme.accent, Rgb::from_color(Palette::orchis_dark().accent));
    let empty = Theme::from_name("", None, 10);
    assert_eq!(empty, theme);
}

#[test]
fn from_name_applies_name_accent_and_radius() {
    let classic = Theme::from_name("classic", None, 8);
    assert_eq!(classic.palette, Palette::classic());
    assert_eq!(classic.radius, 8);
    assert_eq!(classic.palette.accent, Palette::classic().accent);
    assert_eq!(
        classic.palette.accent_hover,
        Palette::classic().accent_hover
    );

    let accent = 0x00c853;
    let custom = Theme::from_name("orchis_light", Some(accent), 12);
    assert_eq!(custom.palette.window, Palette::orchis_light().window);
    assert_eq!(custom.accent, Rgb::hex(accent));
    assert_eq!(custom.palette.accent, Color::hex(accent));
    assert_eq!(
        custom.palette.accent_hover,
        Rgb::hex(accent).lighten(12).to_color()
    );
    assert_eq!(custom.radius, 12);
    assert_eq!(custom.window_radius(), 12);
    assert_eq!(custom.panel_radius(), 14);
    assert_eq!(custom.taskbar_button_radius(), 10);
}

// ---------------------------------------------------------------------------
// Global theme
// ---------------------------------------------------------------------------

#[test]
fn system7_survives_the_global_theme_roundtrip() {
    let _guard = lock();
    let theme = Theme::from_name("system7", None, 10);
    set_theme(theme);
    let current = current();
    assert!(current.is_system7());
    assert_eq!(current, theme);
    assert_eq!(current.palette.window, Color::rgb(0xff, 0xff, 0xff));
    assert_eq!(current.palette.border, Color::rgb(0x00, 0x00, 0x00));
}

#[test]
fn global_theme_can_be_replaced_at_runtime() {
    let _guard = lock();
    assert_eq!(current(), DEFAULT_THEME);
    let generation = global_generation();

    let next = Theme::from_name("classic", Some(0x123456), 6);
    set_theme(next);
    assert_eq!(current(), next);
    assert_eq!(current().radius, 6);
    assert!(global_generation() > generation, "generation rises");

    // Setting the same theme again is a no-op.
    let generation = global_generation();
    set_theme(next);
    assert_eq!(global_generation(), generation);

    // A different theme bumps it again.
    set_theme(Theme::from_name("orchis-light", None, 10));
    assert!(global_generation() > generation);
    assert_eq!(current().palette, Palette::orchis_light());
}

#[test]
fn metrics_are_material() {
    assert_eq!(METRICS.titlebar_h, 24);
    assert_eq!(METRICS.border, 1);
    assert_eq!(METRICS.taskbar_h, 30);
    assert_eq!(WINDOW_RADIUS, 10);
    assert_eq!(PANEL_RADIUS, 12);
    assert_eq!(TASKBAR_BUTTON_RADIUS, 8);
    assert_eq!(MENU_HEADER_H, 26);
    // Radii clamp on tiny values.
    let theme = Theme::new(Palette::orchis_dark(), 0, Rgb::hex(0x7c6cf5));
    assert_eq!(theme.window_radius(), 0);
    assert_eq!(theme.panel_radius(), 2);
    assert_eq!(theme.taskbar_button_radius(), 2);
    let huge = Theme::new(Palette::orchis_dark(), 200, Rgb::hex(0x7c6cf5));
    assert_eq!(huge.window_radius(), 32);
    assert_eq!(huge.panel_radius(), 32);
}
