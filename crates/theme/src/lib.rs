//! The rkos desktop theme: palettes, radii, accent and theme names.
//!
//! This crate is intentionally standalone: it depends only on `rkos-gfx` for
//! [`Color`], needs neither `std` nor `alloc`, and knows nothing about the DE or
//! the kernel. Both the desktop environment and the apps use it to render and
//! to name a theme.
//!
//! # Palettes
//!
//! * [`Palette::orchis_dark`] - the default: a dark, Material-Design-flavoured
//!   look **inspired by** the Orchis GTK theme (indigo accent, soft surfaces,
//!   rounded shapes). No Orchis CSS or assets are used; only the general colour
//!   idea (surfaces/accents/radii) is mirrored, so the MIT licence of rkos is
//!   unaffected.
//! * [`Palette::classic`] - the previous rkos look (dark blue, green accent).
//! * [`Palette::orchis_light`] - a light variant of the Orchis look.
//! * [`Palette::system7`] - the 1-bit black-and-white Macintosh look.
//! * [`Palette::symptom7`] - the Macintosh System 7 look after the XFCE4/GTK3
//!   theme "Symptom 7" by Molten Software (off-white chrome, grey title
//!   stripes, no shadows).
//!
//! # Runtime theme
//!
//! The active look lives in a single global [`Theme`], set with [`set_theme`]
//! and read with [`current`]. [`Theme::from_name`] maps a config string
//! (`theme=orchis-dark`, `accent=#rrggbb`) to a theme, so the kernel only has to
//! transport strings and numbers instead of knowing any palette.
//!
//! # Storage
//!
//! The global theme is a seqlock over atomics: no allocation, no `std`, and
//! readers never block. Writers are serialised with one atomic flag; readers
//! detect a concurrent write through [`global_generation`] and retry.

#![no_std]

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use rkos_gfx::Color;

/// A palette for the desktop environment and the apps.
///
/// The field set is the stable part of the contract: apps receive the palette
/// through [`crate::app::App::draw`] and only read fields (and a few helper
/// methods). Extra look-and-feel helpers below derive shades from these fields,
/// so both palettes can share one renderer.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Palette {
    pub desktop: Color,
    pub window: Color,
    pub window_focused: Color,
    pub titlebar: Color,
    pub titlebar_focused: Color,
    pub border: Color,
    pub text: Color,
    pub text_dim: Color,
    pub accent: Color,
    pub warn: Color,
    pub taskbar: Color,
    /// Lighter accent used for hover states.
    pub accent_hover: Color,
    /// Secondary accent (links, small highlights).
    pub secondary: Color,
    /// Success/confirm colour.
    pub success: Color,
    /// Error/destructive colour (close button hover).
    pub error: Color,
    /// Base colour of the elevation shadows.
    pub shadow: Color,
    /// Surface of floating panels (start menu, help).
    pub menu: Color,
    /// Bottom colour of the desktop gradient.
    pub desktop_bottom: Color,
    /// Faint grid lines on the desktop.
    pub grid: Color,
    /// Whether this is the 1-bit "System 7" look.
    ///
    /// The flag is part of the palette contract so the DE and the apps can
    /// switch to square, black-and-white chrome without comparing every
    /// colour. It is `true` for [`Palette::system7`] and for the
    /// [`Palette::symptom7`] Macintosh chrome.
    pub system7: bool,
    /// Whether this is the pixel-accurate Symptom 7 look.
    ///
    /// `symptom7` shares the square Macintosh chrome switch (`system7`) with
    /// the 1-bit look, but keeps the off-white/lavender surfaces, grey title
    /// stripes and blue-grey close box edges of the original XFCE theme.
    pub symptom7: bool,
}

/// The palette the desktop actually uses.
///
/// Change this constant to [`Palette::classic`] for the previous look; no
/// runtime switch is needed.
pub const DEFAULT_PALETTE: Palette = Palette::orchis_dark();

impl Palette {
    /// Orchis-inspired dark Material palette (the default).
    pub const fn orchis_dark() -> Self {
        Self {
            desktop: Color::rgb(0x1a, 0x1b, 0x1e),
            window: Color::rgb(0x21, 0x22, 0x27),
            window_focused: Color::rgb(0x26, 0x27, 0x2c),
            titlebar: Color::rgb(0x21, 0x22, 0x27),
            titlebar_focused: Color::rgb(0x2a, 0x2b, 0x31),
            border: Color::rgb(0x34, 0x35, 0x3c),
            text: Color::rgb(0xe6, 0xe6, 0xe9),
            text_dim: Color::rgb(0xa6, 0xa8, 0xb0),
            accent: Color::rgb(0x7c, 0x6c, 0xf5),
            warn: Color::rgb(0xff, 0xb7, 0x4d),
            taskbar: Color::rgb(0x1c, 0x1d, 0x21),
            accent_hover: Color::rgb(0x8f, 0x82, 0xff),
            secondary: Color::rgb(0x4f, 0x9c, 0xf9),
            success: Color::rgb(0x4c, 0xaf, 0x50),
            error: Color::rgb(0xef, 0x53, 0x50),
            shadow: Color::rgb(0x0b, 0x0c, 0x0e),
            menu: Color::rgb(0x26, 0x27, 0x2c),
            desktop_bottom: Color::rgb(0x14, 0x15, 0x17),
            grid: Color::rgb(0x23, 0x24, 0x28),
            system7: false,
            symptom7: false,
        }
    }

    /// The previous rkos look: dark blue surfaces with a green accent.
    pub const fn classic() -> Self {
        Self {
            desktop: Color::rgb(0x0b, 0x0f, 0x14),
            window: Color::rgb(0x11, 0x18, 0x21),
            window_focused: Color::rgb(0x14, 0x1e, 0x2a),
            titlebar: Color::rgb(0x0d, 0x14, 0x1c),
            titlebar_focused: Color::rgb(0x1b, 0x33, 0x4a),
            border: Color::rgb(0x1f, 0x2b, 0x38),
            text: Color::rgb(0xd7, 0xe2, 0xee),
            text_dim: Color::rgb(0x7d, 0x8f, 0xa3),
            accent: Color::rgb(0x7e, 0xe7, 0x87),
            warn: Color::rgb(0xf0, 0xb7, 0x2f),
            taskbar: Color::rgb(0x0a, 0x10, 0x17),
            accent_hover: Color::rgb(0x9d, 0xf0, 0xa4),
            secondary: Color::rgb(0x7d, 0xd3, 0xfc),
            success: Color::rgb(0x7e, 0xe7, 0x87),
            error: Color::rgb(0xf0, 0x71, 0x6a),
            shadow: Color::rgb(0x04, 0x07, 0x0b),
            menu: Color::rgb(0x14, 0x1e, 0x2a),
            desktop_bottom: Color::rgb(0x05, 0x08, 0x0d),
            grid: Color::rgb(0x10, 0x17, 0x1f),
            system7: false,
            symptom7: false,
        }
    }

    /// Light variant of the Orchis-inspired look.
    pub const fn orchis_light() -> Self {
        Self {
            desktop: Color::rgb(0xf5, 0xf5, 0xf7),
            window: Color::rgb(0xff, 0xff, 0xff),
            window_focused: Color::rgb(0xec, 0xec, 0xf0),
            titlebar: Color::rgb(0xff, 0xff, 0xff),
            titlebar_focused: Color::rgb(0xf1, 0xf1, 0xf5),
            border: Color::rgb(0xc9, 0xc9, 0xd2),
            text: Color::rgb(0x1c, 0x1c, 0x1e),
            text_dim: Color::rgb(0x5c, 0x5c, 0x66),
            accent: Color::rgb(0x7c, 0x6c, 0xf5),
            warn: Color::rgb(0xff, 0xb7, 0x4d),
            taskbar: Color::rgb(0xec, 0xec, 0xf0),
            accent_hover: Color::rgb(0x8f, 0x82, 0xff),
            secondary: Color::rgb(0x4f, 0x9c, 0xf9),
            success: Color::rgb(0x4c, 0xaf, 0x50),
            error: Color::rgb(0xef, 0x53, 0x50),
            shadow: Color::rgb(0xb8, 0xb8, 0xc4),
            menu: Color::rgb(0xff, 0xff, 0xff),
            desktop_bottom: Color::rgb(0xec, 0xec, 0xf0),
            grid: Color::rgb(0xe1, 0xe1, 0xe8),
            system7: false,
            symptom7: false,
        }
    }

    /// The 1-bit "System 7" look: black and white only.
    ///
    /// All surfaces are white, all lines, text and shadows are black. The
    /// desktop is not a flat fill: [`crate::Palette`] consumers draw a 50 %
    /// checkerboard over [`Palette::desktop`], which is what
    /// `Palette::system7` advertises through [`Palette::system7`].
    pub const fn system7() -> Self {
        Self {
            desktop: Color::rgb(0xff, 0xff, 0xff),
            window: Color::rgb(0xff, 0xff, 0xff),
            window_focused: Color::rgb(0xff, 0xff, 0xff),
            titlebar: Color::rgb(0xff, 0xff, 0xff),
            titlebar_focused: Color::rgb(0xff, 0xff, 0xff),
            border: Color::rgb(0x00, 0x00, 0x00),
            text: Color::rgb(0x00, 0x00, 0x00),
            text_dim: Color::rgb(0x00, 0x00, 0x00),
            accent: Color::rgb(0x00, 0x00, 0x00),
            warn: Color::rgb(0x00, 0x00, 0x00),
            taskbar: Color::rgb(0xff, 0xff, 0xff),
            accent_hover: Color::rgb(0x00, 0x00, 0x00),
            secondary: Color::rgb(0x00, 0x00, 0x00),
            success: Color::rgb(0x00, 0x00, 0x00),
            error: Color::rgb(0x00, 0x00, 0x00),
            shadow: Color::rgb(0x00, 0x00, 0x00),
            menu: Color::rgb(0xff, 0xff, 0xff),
            desktop_bottom: Color::rgb(0xff, 0xff, 0xff),
            grid: Color::rgb(0x00, 0x00, 0x00),
            system7: true,
            symptom7: false,
        }
    }

    /// The Symptom 7 look: Macintosh System 7 chrome after the XFCE4/GTK3
    /// theme by Molten Software.
    ///
    /// Colours are taken from the original `gtk.css` and `xfwm4` assets:
    ///
    /// * chrome / desktop background `#efe8ef` (the GTK `.background`),
    /// * document interior `#ffffff` (the GTK `.view`),
    /// * 1 px black frame, separators and text,
    /// * title bar top highlight `#cfc8ff`, bottom edge `#a0a0d0`,
    /// * stripes `#707070` alternating with the chrome colour,
    /// * selection is black with white text (classic Mac highlight),
    /// * 13x13 close/zoom boxes with a 1 px black frame and white fill (the
    ///   original assets use `#333366` edges on a `#ccccff` fill).
    ///
    /// There is no drop shadow: [`Palette::shadow`] equals the desktop colour
    /// and [`crate::Theme::shadow_width`] returns 0.
    pub const fn symptom7() -> Self {
        Self {
            desktop: Color::rgb(0xef, 0xe8, 0xef),
            window: Color::rgb(0xff, 0xff, 0xff),
            window_focused: Color::rgb(0xff, 0xff, 0xff),
            titlebar: Color::rgb(0xef, 0xe8, 0xef),
            titlebar_focused: Color::rgb(0xef, 0xe8, 0xef),
            border: Color::rgb(0x00, 0x00, 0x00),
            text: Color::rgb(0x00, 0x00, 0x00),
            text_dim: Color::rgb(0x70, 0x70, 0x70),
            accent: Color::rgb(0x00, 0x00, 0x00),
            warn: Color::rgb(0x00, 0x00, 0x00),
            taskbar: Color::rgb(0xef, 0xe8, 0xef),
            accent_hover: Color::rgb(0x33, 0x33, 0x66),
            secondary: Color::rgb(0xa0, 0xa0, 0xd0),
            success: Color::rgb(0x00, 0x00, 0x00),
            error: Color::rgb(0x00, 0x00, 0x00),
            shadow: Color::rgb(0xef, 0xe8, 0xef),
            menu: Color::rgb(0xef, 0xe8, 0xef),
            desktop_bottom: Color::rgb(0xef, 0xe8, 0xef),
            grid: Color::rgb(0xcf, 0xc8, 0xff),
            system7: true,
            symptom7: true,
        }
    }

    /// This palette with a different accent.
    ///
    /// A *different* accent derives the hover shade by lightening it by 12 %;
    /// passing the palette's own accent keeps its curated hover colour.
    pub const fn with_accent(self, accent: Rgb) -> Self {
        // The 1-bit look has no accent colour: an override would only add a
        // foreign hue to a black-and-white desktop, so it is ignored.
        if self.system7 {
            return self;
        }
        let mut palette = self;
        let same =
            accent.r == self.accent.r && accent.g == self.accent.g && accent.b == self.accent.b;
        palette.accent = accent.to_color();
        if !same {
            palette.accent_hover = accent.lighten(12).to_color();
        }
        palette
    }

    /// Backwards-compatible alias for [`DEFAULT_PALETTE`].
    ///
    /// Existing apps and tests call `Palette::dark()`; it keeps returning the
    /// palette the desktop actually uses.
    pub const fn dark() -> Self {
        DEFAULT_PALETTE
    }

    // -- window chrome -----------------------------------------------------

    /// Frame colour of a window (accent when focused, dim border otherwise).
    pub const fn frame(self, focused: bool) -> Color {
        if focused {
            self.accent
        } else {
            self.border
        }
    }

    /// Title bar base background for a focus state.
    pub const fn titlebar_bg(self, focused: bool) -> Color {
        if focused {
            self.titlebar_focused
        } else {
            self.titlebar
        }
    }

    /// Top colour of the title bar's vertical gradient (slightly lifted).
    pub const fn titlebar_top(self, focused: bool) -> Color {
        lerp_color(self.titlebar_bg(focused), self.text, 10)
    }

    /// Colour of one title bar gradient row (`row` in `0..height`).
    pub const fn titlebar_row(self, focused: bool, row: i32, height: i32) -> Color {
        gradient_row(
            self.titlebar_top(focused),
            self.titlebar_bg(focused),
            row,
            height,
        )
    }

    /// Window body (client background) for a focus state.
    pub const fn window_bg(self, focused: bool) -> Color {
        if focused {
            self.window_focused
        } else {
            self.window
        }
    }

    /// Title text colour for a focus state.
    pub const fn title_text(self, focused: bool) -> Color {
        if focused {
            self.text
        } else {
            self.text_dim
        }
    }

    /// Background of a round title bar button.
    pub const fn title_button_bg(self, hovered: bool, close: bool) -> Color {
        if close && hovered {
            self.error
        } else if hovered {
            lerp_color(self.titlebar_bg(false), self.accent, 70)
        } else {
            lerp_color(self.titlebar_bg(false), self.text, 6)
        }
    }

    /// Glyph colour of a round title bar button.
    pub const fn title_button_glyph(self, hovered: bool, close: bool) -> Color {
        if close && hovered {
            Color::rgb(0xff, 0xff, 0xff)
        } else if hovered {
            self.text
        } else {
            self.text_dim
        }
    }

    // -- taskbar -----------------------------------------------------------

    /// Top colour of the taskbar gradient.
    pub const fn taskbar_top(self) -> Color {
        lerp_color(self.taskbar, self.menu, 90)
    }

    /// Colour of one taskbar gradient row (`row` in `0..height`).
    pub const fn taskbar_row(self, row: i32, height: i32) -> Color {
        gradient_row(self.taskbar_top(), self.taskbar, row, height)
    }

    /// Thin accent edge on top of the taskbar (dimmed so it stays subtle).
    pub const fn taskbar_edge(self) -> Color {
        lerp_color(self.taskbar, self.accent, 130)
    }

    /// Background of a taskbar window button.
    pub const fn taskbar_button_bg(self, focused: bool) -> Color {
        if focused {
            lerp_color(self.menu, self.accent, 46)
        } else {
            self.menu
        }
    }

    /// Background of a taskbar window button, brightened while hovered.
    pub const fn taskbar_button_bg_hovered(self, focused: bool, hovered: bool) -> Color {
        if hovered {
            lerp_color(self.menu, self.accent_hover, if focused { 80 } else { 50 })
        } else {
            self.taskbar_button_bg(focused)
        }
    }

    /// Contour of a taskbar window button.
    pub const fn taskbar_button_border(self, focused: bool, hovered: bool) -> Color {
        if focused || hovered {
            self.accent
        } else {
            lerp_color(self.menu, self.text, 22)
        }
    }

    /// Label colour of a taskbar window button.
    pub const fn taskbar_button_text(self, focused: bool, minimized: bool) -> Color {
        if minimized {
            self.text_dim
        } else if focused {
            self.text
        } else {
            self.text_dim
        }
    }

    /// Accent underline under the focused taskbar button.
    pub const fn taskbar_underline(self) -> Color {
        self.accent
    }

    /// Background of the `[F1] Hilfe` pill (and the `rkos` start button when
    /// active).
    pub const fn pill_bg(self, hovered: bool) -> Color {
        if hovered {
            lerp_color(self.taskbar, self.accent, 70)
        } else {
            lerp_color(self.taskbar, self.menu, 120)
        }
    }

    /// Contour of a pill button.
    pub const fn pill_border(self, hovered: bool) -> Color {
        if hovered {
            self.accent_hover
        } else {
            lerp_color(self.border, self.accent, 70)
        }
    }

    /// Background of the `rkos` start button in the taskbar.
    pub const fn start_button_bg(self, active: bool) -> Color {
        if active {
            lerp_color(self.taskbar, self.accent, 70)
        } else {
            lerp_color(self.taskbar, self.menu, 110)
        }
    }

    // -- floating panels (start menu, help) --------------------------------

    /// Panel surface.
    pub const fn panel_bg(self) -> Color {
        self.menu
    }

    /// Header strip of a panel.
    pub const fn panel_header(self) -> Color {
        lerp_color(self.menu, self.accent, 26)
    }

    /// One start menu row: highlighted when selected or hovered.
    pub const fn menu_row(self, active: bool) -> Color {
        if active {
            lerp_color(self.menu, self.accent, 62)
        } else {
            self.menu
        }
    }

    /// Label colour of a start menu row.
    pub const fn menu_row_text(self, active: bool) -> Color {
        if active {
            self.text
        } else {
            self.text_dim
        }
    }

    /// Background of the 16x16 icon tile in front of a menu entry.
    pub const fn menu_icon_bg(self, active: bool) -> Color {
        if active {
            self.accent
        } else {
            lerp_color(self.menu, self.text, 12)
        }
    }

    /// Glyph colour inside a menu icon tile.
    pub const fn menu_icon_glyph(self, active: bool) -> Color {
        if active {
            Color::rgb(0xff, 0xff, 0xff)
        } else {
            self.text_dim
        }
    }

    /// Separator line between menu entries.
    pub const fn menu_separator(self) -> Color {
        lerp_color(self.menu, self.text, 22)
    }
}

impl Default for Palette {
    fn default() -> Self {
        DEFAULT_PALETTE
    }
}

/// Interpolate between `top` and `bottom` for row `row` of `height` rows.
pub const fn gradient_row(top: Color, bottom: Color, row: i32, height: i32) -> Color {
    if height <= 1 || row <= 0 {
        return top;
    }
    if row >= height - 1 {
        return bottom;
    }
    let t = ((row as i64 * 255) / (height as i64 - 1)) as u8;
    lerp_color(top, bottom, t)
}

// ---------------------------------------------------------------------------
// Metrics
// ---------------------------------------------------------------------------

/// Standard window chrome metrics (pixels).
pub struct Metrics {
    pub titlebar_h: i32,
    pub border: i32,
    pub taskbar_h: i32,
    pub padding: i32,
}

/// Material-flavoured chrome: 24px title bar, 1px contour.
pub const METRICS: Metrics = Metrics {
    titlebar_h: 24,
    border: 1,
    taskbar_h: 30,
    padding: 8,
};

/// Corner radius of a window.
pub const WINDOW_RADIUS: i32 = 10;
/// Corner radius of the start menu and the help overlay.
pub const PANEL_RADIUS: i32 = 12;
/// Corner radius of taskbar buttons.
pub const TASKBAR_BUTTON_RADIUS: i32 = 8;
/// Header height of the start menu.
pub const MENU_HEADER_H: i32 = 26;

/// Size of one round title bar button.
pub const TITLE_BUTTON_W: i32 = 16;
/// Size of one round title bar button.
pub const TITLE_BUTTON_H: i32 = 16;
/// Horizontal gap between two title bar buttons.
pub const TITLE_BUTTON_GAP: i32 = 6;
/// Right margin between the last title bar button and the window edge.
pub const TITLE_BUTTON_MARGIN: i32 = 5;

/// Minimum client width enforced by `Desktop::resize_focused` (legacy floor).
pub const MIN_CLIENT_W: i32 = 200;
/// Minimum client height enforced by `Desktop::resize_focused` (legacy floor).
pub const MIN_CLIENT_H: i32 = 120;

/// Hard floor for interactive window resizing (client size).
pub const MIN_RESIZE_W: i32 = 320;
/// Hard floor for interactive window resizing (client size).
pub const MIN_RESIZE_H: i32 = 200;

/// Width of the help overlay in pixels.
pub const HELP_W: i32 = 520;
/// Height of the help overlay in pixels.
///
/// Tall enough for every [`HELP_LINES`](crate::help_lines) entry (21 rows plus
/// two group gaps) without clipping the mouse section on a 768 px screen.
pub const HELP_H: i32 = 450;

/// Pixel offset between two cascaded windows.
pub const CASCADE: i32 = 28;
/// Cascade steps before the placement wraps back to the top-left corner.
pub const CASCADE_STEPS: i32 = 8;
/// Margin kept free around a freshly opened window.
pub const SCREEN_MARGIN: i32 = 16;

/// Linear blend from `a` (t = 0) to `b` (t = 255).
///
/// Used by the WM for gradients, elevation and hover shades; integer only.
pub const fn lerp_color(a: Color, b: Color, t: u8) -> Color {
    Color::rgb(
        mix_u8(a.r, b.r, t),
        mix_u8(a.g, b.g, t),
        mix_u8(a.b, b.b, t),
    )
}

/// Blend two channel values, `t = 0` -> `a`, `t = 255` -> `b`.
const fn mix_u8(a: u8, b: u8, t: u8) -> u8 {
    let t = t as i32;
    let inv = 255 - t;
    ((a as i32 * inv + b as i32 * t) / 255) as u8
}

// ---------------------------------------------------------------------------
// Theme: palette + corner radius + accent override
// ---------------------------------------------------------------------------

/// An opaque RGB colour as used by the theme config (`accent=#rrggbb`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    /// Build a colour from its channels.
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    /// Build a colour from a `0xRRGGBB` literal.
    pub const fn hex(rgb: u32) -> Self {
        Self::new(
            ((rgb >> 16) & 0xff) as u8,
            ((rgb >> 8) & 0xff) as u8,
            (rgb & 0xff) as u8,
        )
    }

    /// Take the RGB channels of a [`Color`] (alpha is dropped).
    pub const fn from_color(color: Color) -> Self {
        Self::new(color.r, color.g, color.b)
    }

    /// Convert to an opaque [`Color`].
    pub const fn to_color(self) -> Color {
        Color::rgb(self.r, self.g, self.b)
    }

    /// Packed `0x00RRGGBB`, for the atomics below.
    pub const fn to_word(self) -> u32 {
        ((self.r as u32) << 16) | ((self.g as u32) << 8) | (self.b as u32)
    }

    /// Unpack from `0x00RRGGBB`.
    pub const fn from_word(word: u32) -> Self {
        Self::hex(word)
    }

    /// The `0xRRGGBB` literal of this colour.
    pub const fn to_hex(self) -> u32 {
        self.to_word()
    }

    /// Blend `percent` (0..=100) of white into the colour.
    pub const fn lighten(self, percent: u8) -> Self {
        let percent = if percent > 100 { 100 } else { percent } as i32;
        Self::new(
            lighten_channel(self.r, percent),
            lighten_channel(self.g, percent),
            lighten_channel(self.b, percent),
        )
    }
}

/// One channel of [`Rgb::lighten`]; a closure is not `const`-callable.
const fn lighten_channel(channel: u8, percent: i32) -> u8 {
    (channel as i32 + (255 - channel as i32) * percent / 100) as u8
}

/// Palette, corner radius and accent override: everything the renderer needs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Theme {
    /// Palette for all surfaces, text and accents (accent already overridden).
    pub palette: Palette,
    /// Base corner radius in pixels (windows use it directly, panels +2).
    pub radius: u8,
    /// Accent override from the config (`#rrggbb`).
    pub accent: Rgb,
}

impl Theme {
    /// Build a theme, applying `accent` to the palette.
    pub const fn new(palette: Palette, radius: u8, accent: Rgb) -> Self {
        let radius = if radius > 32 { 32 } else { radius };
        Self {
            palette: palette.with_accent(accent),
            radius,
            accent,
        }
    }

    /// The theme for a palette, using the default radius and palette accent.
    pub const fn from_palette(palette: Palette) -> Self {
        Self::new(palette, 10, Rgb::from_color(palette.accent))
    }

    /// Same theme with a different corner radius.
    pub const fn with_radius(self, radius: u8) -> Self {
        Self::new(self.palette, radius, self.accent)
    }

    /// Same theme with a different accent.
    pub const fn with_accent(self, accent: Rgb) -> Self {
        Self::new(self.palette, self.radius, accent)
    }

    /// Whether this theme uses the Macintosh System 7 chrome (1-bit or
    /// Symptom 7).
    pub const fn is_system7(self) -> bool {
        self.palette.system7
    }

    /// Whether this theme uses the pixel-accurate Symptom 7 look.
    pub const fn is_symptom7(self) -> bool {
        self.palette.symptom7
    }

    /// Drop-shadow width in pixels. System 7 (both variants) has none.
    pub const fn shadow_width(self) -> i32 {
        if self.palette.system7 { 0 } else { 3 }
    }

    /// Radius used for windows (always 0 in the System 7 look).
    pub const fn window_radius(self) -> i32 {
        self.radius as i32
    }

    /// Radius used for floating panels (start menu, help overlay).
    pub const fn panel_radius(self) -> i32 {
        let radius = self.radius as i32 + 2;
        if radius > 32 {
            32
        } else {
            radius
        }
    }

    /// Radius used for taskbar buttons.
    pub const fn taskbar_button_radius(self) -> i32 {
        let radius = self.radius as i32 - 2;
        if radius < 2 {
            2
        } else if radius > 12 {
            12
        } else {
            radius
        }
    }
}

impl Default for Theme {
    fn default() -> Self {
        DEFAULT_THEME
    }
}

/// The theme before any `set_theme` call: Orchis dark, radius 10.
pub const DEFAULT_THEME: Theme = Theme::from_palette(Palette::orchis_dark());

// ---------------------------------------------------------------------------
// Global theme storage (seqlock over atomics, no allocation)
// ---------------------------------------------------------------------------

/// Number of palette words stored in the global theme.
const PALETTE_WORDS: usize = 21;

/// Palette as packed `0x00RRGGBB` words (order must match `palette_from_words`).
const fn palette_words(palette: Palette) -> [u32; PALETTE_WORDS] {
    [
        palette.desktop.to_rgb32(),
        palette.window.to_rgb32(),
        palette.window_focused.to_rgb32(),
        palette.titlebar.to_rgb32(),
        palette.titlebar_focused.to_rgb32(),
        palette.border.to_rgb32(),
        palette.text.to_rgb32(),
        palette.text_dim.to_rgb32(),
        palette.accent.to_rgb32(),
        palette.warn.to_rgb32(),
        palette.taskbar.to_rgb32(),
        palette.accent_hover.to_rgb32(),
        palette.secondary.to_rgb32(),
        palette.success.to_rgb32(),
        palette.error.to_rgb32(),
        palette.shadow.to_rgb32(),
        palette.menu.to_rgb32(),
        palette.desktop_bottom.to_rgb32(),
        palette.grid.to_rgb32(),
        palette.system7 as u32,
        palette.symptom7 as u32,
    ]
}

/// Inverse of [`palette_words`].
const fn palette_from_words(words: &[u32; PALETTE_WORDS]) -> Palette {
    Palette {
        desktop: Color::from_rgb32(words[0]),
        window: Color::from_rgb32(words[1]),
        window_focused: Color::from_rgb32(words[2]),
        titlebar: Color::from_rgb32(words[3]),
        titlebar_focused: Color::from_rgb32(words[4]),
        border: Color::from_rgb32(words[5]),
        text: Color::from_rgb32(words[6]),
        text_dim: Color::from_rgb32(words[7]),
        accent: Color::from_rgb32(words[8]),
        warn: Color::from_rgb32(words[9]),
        taskbar: Color::from_rgb32(words[10]),
        accent_hover: Color::from_rgb32(words[11]),
        secondary: Color::from_rgb32(words[12]),
        success: Color::from_rgb32(words[13]),
        error: Color::from_rgb32(words[14]),
        shadow: Color::from_rgb32(words[15]),
        menu: Color::from_rgb32(words[16]),
        desktop_bottom: Color::from_rgb32(words[17]),
        grid: Color::from_rgb32(words[18]),
        system7: words[19] != 0,
        symptom7: words[20] != 0,
    }
}

const DEFAULT_WORDS: [u32; PALETTE_WORDS] = palette_words(DEFAULT_THEME.palette);

static THEME_WORDS: [AtomicU32; PALETTE_WORDS] = [
    AtomicU32::new(DEFAULT_WORDS[0]),
    AtomicU32::new(DEFAULT_WORDS[1]),
    AtomicU32::new(DEFAULT_WORDS[2]),
    AtomicU32::new(DEFAULT_WORDS[3]),
    AtomicU32::new(DEFAULT_WORDS[4]),
    AtomicU32::new(DEFAULT_WORDS[5]),
    AtomicU32::new(DEFAULT_WORDS[6]),
    AtomicU32::new(DEFAULT_WORDS[7]),
    AtomicU32::new(DEFAULT_WORDS[8]),
    AtomicU32::new(DEFAULT_WORDS[9]),
    AtomicU32::new(DEFAULT_WORDS[10]),
    AtomicU32::new(DEFAULT_WORDS[11]),
    AtomicU32::new(DEFAULT_WORDS[12]),
    AtomicU32::new(DEFAULT_WORDS[13]),
    AtomicU32::new(DEFAULT_WORDS[14]),
    AtomicU32::new(DEFAULT_WORDS[15]),
    AtomicU32::new(DEFAULT_WORDS[16]),
    AtomicU32::new(DEFAULT_WORDS[17]),
    AtomicU32::new(DEFAULT_WORDS[18]),
    AtomicU32::new(DEFAULT_WORDS[19]),
    AtomicU32::new(DEFAULT_WORDS[20]),
];
static THEME_RADIUS: AtomicU32 = AtomicU32::new(DEFAULT_THEME.radius as u32);
static THEME_ACCENT: AtomicU32 = AtomicU32::new(DEFAULT_THEME.accent.to_word());
/// Even = stable, odd = a writer is active; grows by two per `set_theme`.
static THEME_GENERATION: AtomicU64 = AtomicU64::new(2);
static THEME_WRITER: AtomicBool = AtomicBool::new(false);

/// Read the global theme.
///
/// Never blocks on a writer: if a writer is active the read is retried, so the
/// returned value is always a consistent snapshot. After 64 tries the default
/// theme is returned (a writer loops forever only on a broken core).
pub fn current() -> Theme {
    for _ in 0..64 {
        let before = THEME_GENERATION.load(Ordering::Acquire);
        if before & 1 == 0 {
            let mut words = [0u32; PALETTE_WORDS];
            for (slot, word) in words.iter_mut().zip(THEME_WORDS.iter()) {
                *slot = word.load(Ordering::Relaxed);
            }
            let radius = THEME_RADIUS.load(Ordering::Relaxed) as u8;
            let accent = Rgb::from_word(THEME_ACCENT.load(Ordering::Relaxed));
            if THEME_GENERATION.load(Ordering::Acquire) == before {
                let palette = palette_from_words(&words);
                return Theme {
                    palette,
                    radius,
                    accent,
                };
            }
        }
        core::hint::spin_loop();
    }
    DEFAULT_THEME
}

/// Replace the global theme; readers see either the old or the new theme.
///
/// Setting an equal theme is a no-op and does not bump [`global_generation`].
pub fn set_theme(theme: Theme) {
    while THEME_WRITER.swap(true, Ordering::Acquire) {
        core::hint::spin_loop();
    }
    if theme == current() {
        THEME_WRITER.store(false, Ordering::Release);
        return;
    }
    let generation = THEME_GENERATION.load(Ordering::Relaxed);
    // Odd marker while the words below are being replaced.
    THEME_GENERATION.store(generation | 1, Ordering::Relaxed);
    let words = palette_words(theme.palette);
    for (slot, word) in THEME_WORDS.iter().zip(words.iter()) {
        slot.store(*word, Ordering::Relaxed);
    }
    THEME_RADIUS.store(theme.radius as u32, Ordering::Relaxed);
    THEME_ACCENT.store(theme.accent.to_word(), Ordering::Relaxed);
    // Even again: the new snapshot is published.
    THEME_GENERATION.store(generation.wrapping_add(2), Ordering::Release);
    THEME_WRITER.store(false, Ordering::Release);
}

/// Version of the global theme; rises when [`set_theme`] changes something.
///
/// The kernel compares this with its last rendered value to know when a
/// repaint is needed.
pub fn global_generation() -> u64 {
    THEME_GENERATION.load(Ordering::Acquire) & !1
}

// ---------------------------------------------------------------------------
// Theme names (owned by rkos-config)
// ---------------------------------------------------------------------------

// Serialisation, parsing and labels are a single source of truth in
// `rkos-config`; the theme crate only adds the palette mapping.
pub use rkos_config::ThemeName;

/// Palette of a named look (without an accent override).
pub const fn palette_for(name: ThemeName) -> Palette {
    match name {
        ThemeName::OrchisDark => Palette::orchis_dark(),
        ThemeName::Classic => Palette::classic(),
        ThemeName::OrchisLight => Palette::orchis_light(),
        ThemeName::System7 => Palette::system7(),
        ThemeName::Symptom7 => Palette::symptom7(),
    }
}

impl Theme {
    /// Build a theme from a config name and optional accent.
    ///
    /// * `name` - see [`ThemeName`]; unknown names fall back to
    ///   [`ThemeName::OrchisDark`].
    /// * `accent` - `Some(0xRRGGBB)` overrides the palette accent (hover is
    ///   derived), `None` keeps the palette's own accent.
    /// * `radius` - base corner radius in pixels.
    pub fn from_name(name: &str, accent: Option<u32>, radius: u8) -> Theme {
        let name = ThemeName::parse(name).unwrap_or(ThemeName::OrchisDark);
        let palette = palette_for(name);
        // The 1-bit look is square and ignores accent/radius overrides: its
        // chrome is defined by hard 1px black lines, not by rounded shapes.
        if palette.system7 {
            return Theme::new(palette, 0, Rgb::from_color(palette.accent));
        }
        let accent = match accent {
            Some(rgb) => Rgb::hex(rgb),
            None => Rgb::from_color(palette.accent),
        };
        Theme::new(palette, radius, accent)
    }
}

pub mod logo;
