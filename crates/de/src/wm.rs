//! A deliberately small window manager: window chrome, z-order, focus,
//! keyboard routing, a taskbar and a help overlay.
//!
//! # Look
//!
//! The desktop is drawn in an Orchis-inspired Material style: rounded windows
//! with a 1px contour, a 24px gradient title bar with round buttons, layered
//! elevation shadows, a gradient taskbar and a rounded start menu panel. Only
//! the general look is mirrored - no Orchis CSS, assets or GPL code are used.
//! Both looks come from [`Palette`]: [`Palette::orchis_dark`] (default) and
//! [`Palette::classic`].
//!
//! # Model
//!
//! * [`Desktop::windows`] is the stacking order, bottom to top: the last entry
//!   is the topmost window and is painted last.
//! * Exactly one window is focused at a time (or none on an empty desktop).
//! * Every key goes to the focused app first; the WM only acts on
//!   [`KeyOutcome::Ignored`]. That is what keeps `Ctrl+C` inside the terminal
//!   instead of closing the window.
//! * [`Desktop::render`] always repaints the whole screen and is idempotent, so
//!   the kernel can simply call it after [`Desktop::handle_key`] returned
//!   `true` and blit the framebuffer out.
//!
//! # Function keys and the start menu
//!
//! [`Key::F`] carries the function keys: `Key::F(1)` toggles the help overlay
//! and `Key::F(12)` toggles the start menu. F2..F4/F6 open apps, but the DE has
//! no app registry, so the kernel handles those and owns the app list; the help
//! overlay lists them anyway. [`Key::Unknown`] keeps working as the help key for
//! backends without function keys, and [`Desktop::toggle_help`] /
//! [`Desktop::toggle_start_menu`] are public for a backend that wants its own
//! binding.
//!
//! The start menu entries are installed by the kernel via
//! [`Desktop::set_launchers`]. The `rkos` logo in the taskbar opens the menu;
//! selecting a row only records the request inside the WM, and the kernel polls
//! [`Desktop::take_launch`] and opens the matching app.
//!
//! # Buttons and pointer
//!
//! The title bar carries three buttons: `<` minimizes, `>` toggles maximize and
//! `x` closes the window. The taskbar buttons focus/restore their window, the
//! `[F1] Hilfe` hint toggles the help overlay and the `rkos` logo opens the
//! start menu.
//!
//! A pointer device feeds the WM through a small, additive API:
//!
//! * [`Desktop::set_cursor`] moves the pointer without gesture handling.
//! * [`Desktop::pointer_move_to`] moves to an absolute position and runs an
//!   active drag/resize gesture plus the start menu hover (absolute devices).
//! * [`Desktop::pointer_move`] does the same with a relative delta.
//! * [`Desktop::pointer_button`] presses and releases the left button, starts
//!   title bar drags and detects double clicks.
//! * [`Desktop::render_with_cursor`] paints the same frame as
//!   [`Desktop::render`] plus hover highlights and the pointer overlay.
//! * [`Desktop::pointer_tick`] supplies the current uptime so the click ring
//!   expires after [`crate::cursor::CLICK_RING_MS`] milliseconds.
//!
//! [`Desktop::render`] stays pointer-free: it is deterministic, idempotent and
//! keeps the keyboard-only tests and backends working unchanged.
//!
//! # Resizing
//!
//! Windows carry three resize handles: the right edge (width), the bottom edge
//! (height) and the bottom-right corner (both). Their hit zone is
//! [`RESIZE_GRIP`] pixels wide (larger than the visible grip) and wins over the
//! client area, but not over the title bar buttons. Pressing a handle starts a
//! resize gesture ([`Desktop::resizing`]); moving updates the rectangle live,
//! and releasing re-lays out the app exactly once via [`App::resize`]. During
//! the gesture the pointer keeps its resize shape and the active edge is drawn
//! in the accent colour.
//!
//! The minimum client size is the app's [`App::preferred_size`], but never
//! below [`MIN_RESIZE_W`] x [`MIN_RESIZE_H`]; sizes are clamped to the
//! workspace (screen minus taskbar) so nothing can become negative or cover the
//! taskbar. [`Desktop::resize_window`] exposes the same clamps to a keyboard or
//! test backend, and [`Desktop::resize_focused`] remains the keyboard
//! alternative.
//!
//! The `>` title button toggles maximize, and a double click on the title bar
//! does the same. While maximized the button shows two overlapping squares
//! (restore), and restoring returns the exact previous rectangle.
//!
//! # Kernel usage
//!
//! ```text
//! let mut desktop = Desktop::new();
//! let terminal = desktop.open_boxed(Box::new(TerminalApp::new()));
//! desktop.maximize(terminal);
//! desktop.set_clock("20:15");           // fixed buffer, no allocation
//! desktop.set_theme(Theme::from_palette(Palette::orchis_light()));
//! desktop.set_launchers(&[(1, "terminal"), (2, "sysinfo"), (3, "files"), (4, "GameBoy")]);
//! desktop.set_cursor_visible(true);
//!
//! loop {
//!     let now = timer::uptime_ms();
//!     desktop.pointer_tick(now);
//!
//!     // The kernel owns app creation: a start menu selection lands here.
//!     if let Some(which) = desktop.take_launch() {
//!         open_launcher(which, &mut desktop);   // kernel-side app registry
//!         redraw = true;
//!     }
//!
//!     match input.poll_event() {
//!         Some(PointerEvent::Move { x, y }) => {
//!             if desktop.set_cursor(x, y) { redraw = true; }
//!         }
//!         Some(PointerEvent::Button { left, pressed }) => {
//!             if desktop.pointer_button(left, pressed, now) { redraw = true; }
//!         }
//!         _ => {}
//!     }
//!     if let Some(key) = keyboard.poll_key() {
//!         if desktop.handle_key(key) { redraw = true; }
//!     }
//!     if redraw {
//!         desktop.render_with_cursor(&mut framebuffer);
//!         ramfb::flush();
//!     }
//! }
//! ```
//!
//! `render`/`render_with_cursor` repaint the whole screen into the given
//! framebuffer. [`Desktop::render_present`] adds double buffering: it composes
//! into a lazy backbuffer and copies only the changed rows to the frontbuffer,
//! so the kernel only has to call it and flush the cache.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use rkos_compositor::Compositor;
use rkos_gfx::shader::PostShader;
use rkos_gfx::{Color, Framebuffer, PixelFormat};
use rkos_image::{Filter, Image, Placement};
use rkos_terminal::Key;

use crate::app::{App, Canvas, DirectSurface, KeyOutcome, Rect};
use crate::cursor;
use crate::overlay::PerfOverlay;
use crate::symptom7;
use crate::system7;
use crate::wobble::Wobble;
use crate::theme::logo::{self, LOGO_SMALL, LOGO_SMALL_SIZE};
use crate::theme::{
    self, gradient_row, lerp_color, Palette, Theme, CASCADE, CASCADE_STEPS, HELP_H, HELP_W,
    MENU_HEADER_H, METRICS, MIN_CLIENT_H, MIN_CLIENT_W, MIN_RESIZE_H, MIN_RESIZE_W, SCREEN_MARGIN,
    TITLE_BUTTON_GAP, TITLE_BUTTON_H, TITLE_BUTTON_MARGIN, TITLE_BUTTON_W,
};

/// Horizontal gap between two taskbar window buttons.
const TASKBAR_GAP: i32 = 4;
/// Minimum width of a taskbar window button.
const TASKBAR_BUTTON_MIN: i32 = 40;
/// Maximum width of a taskbar window button.
const TASKBAR_BUTTON_MAX: i32 = 160;
/// Inset of the taskbar content from the bar edges.
const TASKBAR_INSET: i32 = 4;
/// Label shown on the left of the taskbar.
const TASKBAR_LABEL: &str = "rkos";
/// Keyboard hint shown on the right of the taskbar.
const TASKBAR_HELP: &str = "[F1] Hilfe";
/// Margin between a maximized window and the workspace edges.
const MAXIMIZE_MARGIN: i32 = 4;
/// Capacity of the taskbar clock buffer (no allocation for the clock).
const CLOCK_CAP: usize = 24;
/// Capacity of the menu bar date buffer (no allocation).
const DATE_CAP: usize = 24;
/// Pointer hit zone of a window resize handle, in pixels (bigger than it looks).
pub const RESIZE_GRIP: i32 = 10;

/// Width of the start menu panel.
const START_MENU_W: i32 = 200;
/// Height of one start menu row.
const START_MENU_ROW_H: i32 = 24;
/// Inner padding of the start menu.
const START_MENU_PAD: i32 = 6;
/// Distance between the start menu and the taskbar.
const START_MENU_GAP: i32 = 6;
/// Duration of one fade-in step of the start menu, in milliseconds.
const START_MENU_FADE_MS: u64 = 45;
/// Maximum delay between the two presses of a double click, in milliseconds.
pub const DOUBLE_CLICK_MS: u64 = 400;
/// Maximum distance between the two presses of a double click, in pixels.
pub const DOUBLE_CLICK_SLOP: i32 = 6;

/// Identifier of a managed window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WindowId(pub u32);

/// One managed window.
pub struct Window {
    /// Identifier handed out by [`Desktop::open`].
    pub id: WindowId,
    /// The application that paints the client area and receives keys.
    pub app: Box<dyn App>,
    /// Full window rectangle, title bar and border included.
    pub rect: Rect,
    /// Whether this window currently owns the keyboard focus.
    pub focused: bool,
    /// Minimized windows are only represented by their taskbar button.
    pub minimized: bool,
    /// Geometry to restore when leaving the maximized state.
    pub restore_rect: Option<Rect>,
    /// Jelly-wobble springs fed by title bar drags (see [`crate::wobble`]).
    pub wobble: Wobble,
}

impl Window {
    /// Title bar rectangle (inside the border).
    pub fn titlebar_rect(&self) -> Rect {
        let border = METRICS.border;
        let inner_w = (self.rect.w - 2 * border).max(0);
        let inner_h = (self.rect.h - 2 * border).max(0);
        Rect::new(
            self.rect.x + border,
            self.rect.y + border,
            inner_w,
            METRICS.titlebar_h.min(inner_h),
        )
    }

    /// Client area: inside the border and below the title bar.
    pub fn client_rect(&self) -> Rect {
        client_rect_of(self.rect)
    }

    /// Whether the window currently fills the workspace.
    pub fn is_maximized(&self) -> bool {
        self.restore_rect.is_some()
    }

    /// Rectangles of the `<`, `>` and `x` title bar buttons, left to right.
    pub fn title_buttons(&self) -> (Rect, Rect, Rect) {
        let tb = self.titlebar_rect();
        let y = tb.y + ((tb.h - TITLE_BUTTON_H) / 2).max(0);
        let close_x = tb.right() - TITLE_BUTTON_MARGIN - TITLE_BUTTON_W;
        let max_x = close_x - TITLE_BUTTON_GAP - TITLE_BUTTON_W;
        let min_x = max_x - TITLE_BUTTON_GAP - TITLE_BUTTON_W;
        (
            Rect::new(min_x, y, TITLE_BUTTON_W, TITLE_BUTTON_H),
            Rect::new(max_x, y, TITLE_BUTTON_W, TITLE_BUTTON_H),
            Rect::new(close_x, y, TITLE_BUTTON_W, TITLE_BUTTON_H),
        )
    }

    /// The `<` (minimize) button.
    pub fn minimize_button_rect(&self) -> Rect {
        self.title_buttons().0
    }

    /// The `>` (maximize/restore) button.
    pub fn maximize_button_rect(&self) -> Rect {
        self.title_buttons().1
    }

    /// The `x` (close) button.
    pub fn close_button_rect(&self) -> Rect {
        self.title_buttons().2
    }

    /// Left close box of the System 7 title bar.
    pub fn system7_close_box(&self) -> Rect {
        system7::close_box_rect(self.titlebar_rect())
    }

    /// Right zoom box of the System 7 title bar.
    pub fn system7_zoom_box(&self) -> Rect {
        system7::zoom_box_rect(self.titlebar_rect())
    }

    /// Left close box of the Symptom 7 title bar (13x13 at x+10).
    pub fn symptom7_close_box(&self) -> Rect {
        symptom7::close_box_rect(self.titlebar_rect())
    }

    /// Right zoom box of the Symptom 7 title bar (13x13 at the right edge).
    pub fn symptom7_zoom_box(&self) -> Rect {
        symptom7::zoom_box_rect(self.titlebar_rect())
    }

    /// Minimum client size while resizing.
    ///
    /// The app's preferred size is the minimum, but never below
    /// [`MIN_RESIZE_W`] x [`MIN_RESIZE_H`]; callers clamp it to the workspace.
    pub fn min_client_size(&self) -> (i32, i32) {
        let (width, height) = self.app.preferred_size();
        (width.max(MIN_RESIZE_W), height.max(MIN_RESIZE_H))
    }

    /// Resize handle under `(x, y)`, if any.
    ///
    /// The title bar is excluded (buttons and dragging win there); the hit zone
    /// is [`RESIZE_GRIP`] pixels wide, so it is larger than the visible grip.
    pub fn resize_edge_at(&self, x: i32, y: i32) -> Option<ResizeEdge> {
        if self.minimized || !self.rect.contains(x, y) {
            return None;
        }
        let titlebar = self.titlebar_rect();
        if y < titlebar.bottom() {
            return None;
        }
        let right = x >= self.rect.right() - RESIZE_GRIP;
        let bottom = y >= self.rect.bottom() - RESIZE_GRIP;
        match (right, bottom) {
            (true, true) => Some(ResizeEdge::BottomRight),
            (true, false) => Some(ResizeEdge::Right),
            (false, true) => Some(ResizeEdge::Bottom),
            (false, false) => None,
        }
    }
}

/// Edge grabbed for interactive resizing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResizeEdge {
    /// Right edge: changes the width.
    Right,
    /// Bottom edge: changes the height.
    Bottom,
    /// Bottom-right corner: changes both.
    BottomRight,
}

impl ResizeEdge {
    /// Whether this edge changes the width.
    pub const fn horizontal(self) -> bool {
        matches!(self, ResizeEdge::Right | ResizeEdge::BottomRight)
    }

    /// Whether this edge changes the height.
    pub const fn vertical(self) -> bool {
        matches!(self, ResizeEdge::Bottom | ResizeEdge::BottomRight)
    }

    /// Pointer shape that advertises this edge.
    pub const fn cursor_shape(self) -> cursor::Shape {
        match self {
            ResizeEdge::Right => cursor::Shape::ResizeH,
            ResizeEdge::Bottom => cursor::Shape::ResizeV,
            ResizeEdge::BottomRight => cursor::Shape::ResizeDiag,
        }
    }
}

/// Client area for a frame rectangle: inside the border, below the title bar.
pub fn client_rect_of(rect: Rect) -> Rect {
    let border = METRICS.border;
    Rect::new(
        rect.x + border,
        rect.y + border + METRICS.titlebar_h,
        (rect.w - 2 * border).max(0),
        (rect.h - 2 * border - METRICS.titlebar_h).max(0),
    )
}

/// Precomputed taskbar geometry for the current screen size.
///
/// All values are absolute screen coordinates. `button_count` is the number of
/// window buttons that fit; button `i` belongs to `Desktop::windows[i]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TaskbarLayout {
    /// The whole taskbar rectangle.
    pub bar: Rect,
    /// The `rkos` label on the left.
    pub label: Rect,
    /// The clock on the right.
    pub clock: Rect,
    /// The `[F1] Hilfe` hint on the far right (clickable).
    pub help: Rect,
    /// Left edge of the first window button.
    pub buttons_left: i32,
    /// Right edge available for window buttons.
    pub buttons_right: i32,
    /// Width of one window button (0 when none fit).
    pub button_w: i32,
    /// Number of window buttons that fit on screen.
    pub button_count: usize,
    /// Gap between two window buttons.
    pub gap: i32,
}

impl TaskbarLayout {
    /// The clickable `rkos` start button (logo + a little padding) that opens
    /// the start menu.
    pub fn start_button_rect(&self) -> Rect {
        Rect::new(self.label.x - 4, self.bar.y, self.label.w + 8, self.bar.h)
    }

    /// Rectangle of the `index`-th window button, if it is shown.
    pub fn button_rect(&self, index: usize) -> Option<Rect> {
        if index >= self.button_count || self.button_w <= 0 {
            return None;
        }
        let x = self.buttons_left + index as i32 * (self.button_w + self.gap);
        let h = (self.bar.h - 2 * TASKBAR_INSET).max(0);
        Some(Rect::new(x, self.bar.y + TASKBAR_INSET, self.button_w, h))
    }
}

/// A title bar drag in progress.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DragState {
    /// Window that is being moved.
    id: WindowId,
    /// Distance from the window origin to the pointer when the drag started.
    grab_x: i32,
    grab_y: i32,
    /// Last vertical overrun past the workspace (taskbar), so a collision
    /// only fires when the penetration changes.
    last_overrun: i32,
}

/// A window resize gesture in progress.
#[derive(Clone, Copy, Debug)]
struct ResizeState {
    /// Window being resized.
    id: WindowId,
    /// Grabbed edge.
    edge: ResizeEdge,
    /// Pointer position when the press happened.
    start_pointer: (i32, i32),
    /// Window rectangle when the press happened.
    start_rect: Rect,
}

/// The last left button press, used for double click detection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PressState {
    at_ms: u64,
    x: i32,
    y: i32,
    window: Option<WindowId>,
    titlebar: bool,
}

/// What a pointer press at a coordinate would hit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PressTarget {
    /// A modal dialog swallows the press (its buttons react).
    Dialog,
    /// The help overlay is modal and swallows the press.
    HelpOverlay,
    /// The start menu is open: it swallows the press (select or dismiss).
    StartMenu,
    /// A window resize handle was grabbed.
    Resize(WindowId, ResizeEdge),
    /// The taskbar (window button, help hint or empty bar area).
    Taskbar,
    /// A title bar outside the three buttons: starts a drag.
    Title(WindowId),
    /// One of the `<`, `>` or `x` buttons.
    TitleButton(WindowId),
    /// The client area of a window.
    Client(WindowId),
    /// Empty desktop background.
    Empty,
}

/// One entry of the start menu (installed by the kernel).
#[derive(Clone, Debug)]
pub struct Launcher {
    /// Application id the kernel understands (1 = terminal, 2 = sysinfo,
    /// 3 = files, 4 = GameBoy).
    pub id: u8,
    /// Menu label (ASCII, owned so it can come from `launcher.conf`).
    pub label: String,
    /// Screen rectangle of the menu row (empty while no layout was computed).
    pub rect: Rect,
}

/// A modal dialog with the two classic buttons.
///
/// The System 7 look draws it as a double-line dialog; other themes get a
/// palette-coloured panel. While a dialog is open it is modal: keys and clicks
/// go to its buttons first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dialog {
    /// Dialog title (drawn in the striped title strip).
    pub title: String,
    /// Message body; `\n` starts a new line.
    pub message: String,
    /// Label of the default (left) button.
    pub ok: String,
    /// Label of the right button.
    pub cancel: String,
}

impl Dialog {
    /// A dialog with the default `OK`/`Abbrechen` buttons.
    pub fn new(title: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            message: message.into(),
            ok: String::from("OK"),
            cancel: String::from("Abbrechen"),
        }
    }
}

/// Scaling filter used for wallpapers: decoded once, then cached.
///
/// Bilinear is smooth for upscaled photos and costs nothing per frame (only
/// when the wallpaper or the screen size changes).
pub const WALLPAPER_FILTER: Filter = Filter::Bilinear;

/// A decoded wallpaper plus its cached, screen-sized RGB32 copy.
///
/// The source image is kept so a display-mode change can rescale without
/// touching the decoder or the file again (see [`Desktop::set_screen_size`]).
/// `scaled` always contains a full screen (`screen_w * screen_h`) with the
/// letterbox area already filled with the theme background.
#[derive(Clone, Debug)]
pub struct Wallpaper {
    image: Image,
    scaled: Vec<u32>,
    placement: Placement,
    filter: Filter,
}

impl Wallpaper {
    /// The decoded source image (RGBA8).
    pub fn image(&self) -> &Image {
        &self.image
    }

    /// Screen-sized `0x00RRGGBB` pixels (letterbox filled).
    pub fn pixels(&self) -> &[u32] {
        &self.scaled
    }

    /// Where the aspect-preserving image sits inside the screen.
    pub fn placement(&self) -> Placement {
        self.placement
    }

    /// Filter used for the cached scale.
    pub fn filter(&self) -> Filter {
        self.filter
    }
}

/// The desktop: windows, focus, taskbar, start menu, pointer and input routing.
pub struct Desktop {
    /// Windows in stacking order, bottom to top.
    pub windows: Vec<Window>,
    /// Snapshot of the global theme palette.
    ///
    /// [`Desktop::render`] refreshes it from [`crate::theme::current`] and hands
    /// it to the apps; [`Desktop::set_theme`] updates it immediately. The global
    /// theme (not this field) is the source of truth.
    pub palette: Palette,
    /// Per-desktop theme snapshot (palette + radius + accent). The global
    /// `rkos-theme` instance is kept in sync for apps, but rendering and
    /// resizing use this snapshot so several desktops stay independent.
    theme: Theme,
    /// Taskbar clock text in a fixed buffer (set by the kernel).
    clock: [u8; CLOCK_CAP],
    clock_len: u8,
    /// Date shown next to the clock in the System 7 menu bar.
    date: [u8; DATE_CAP],
    date_len: u8,
    clock_visible: bool,
    next_id: u32,
    help_visible: bool,
    screen: (i32, i32),
    cursor: (i32, i32),
    cursor_visible: bool,
    drag: Option<DragState>,
    resize: Option<ResizeState>,
    last_press: Option<PressState>,
    now_ms: u64,
    click_ring_until_ms: Option<u64>,
    launchers: Vec<Launcher>,
    start_menu_open: bool,
    start_menu_index: usize,
    start_menu_opened_ms: Option<u64>,
    pending_launch: Option<u8>,
    /// Set by F5/Ctrl+R: the process owner should restart the userland.
    restart_request: Option<&'static str>,
    /// Modal dialog, if one is open.
    dialog: Option<Dialog>,
    /// Last dialog result: `Some(true)` = OK, `Some(false)` = Abbrechen.
    dialog_result: Option<bool>,
    /// Whether the left pointer button is currently held down.
    pointer_down: bool,
    /// Lazy double buffer used by [`Desktop::render_present`].
    ///
    /// `None` until the first present (or after a fallback); only allocated
    /// for 32-bit `XRGB8888` surfaces, because [`Compositor`] speaks that
    /// layout.
    compositor: Option<Compositor>,
    /// Size the compositor was last created (or last failed) for.
    compositor_size: (usize, usize),
    /// The next present must copy the whole backbuffer (first frame, a new
    /// target surface, or a new compositor).
    first_present: bool,
    /// Frontbuffer pointer the backbuffer was last presented to.
    present_target: usize,
    /// A direct (non-compositor) path already logged its first frame.
    direct_frame_presented: bool,
    /// The current direct fallback reason was already logged once.
    direct_mode_logged: bool,
    /// Decoded wallpaper plus its cached screen-sized pixels, if explicit.
    wallpaper: Option<Wallpaper>,
    /// FPS/profiler overlay (F9), fed by the process owner.
    perf: PerfOverlay,
    /// Dirty area of the last present in percent (for the overlay).
    last_dirty_pct: u8,
    /// Client pixels of a surface window that the compositor presents
    /// directly (bypassing the backbuffer), if this frame allows it.
    direct_surface: Option<DirectSurface>,
    /// Window that owns `direct_surface` (refreshed on animation-only frames).
    direct_window: Option<WindowId>,
    /// Whole-frame post-processing effect (F7/F8, persisted as `shader=`).
    shader: PostShader,
    /// Impulse/amplitude scale of the jelly-wobble springs (`0.0` = off,
    /// persisted as `wobble=` in the settings).
    wobble_strength: f32,
    /// Reused offscreen buffer for the window body of a wobbling window
    /// (`screen_w * screen_h` pixels, allocated lazily on the first wobble).
    /// The body is rendered here and then blitted row-wise with the shift, so
    /// the backdrop stays untouched in the vacated columns.
    wobble_scratch: Vec<u32>,
    /// Set when the offscreen buffer could not be allocated; the wobble is
    /// disabled instead of panicking.
    wobble_scratch_failed: bool,
}

/// Byte size of one full frame, saturated to the `u32` return type.
fn full_frame_bytes(fb: &Framebuffer) -> u32 {
    let bytes = fb
        .width()
        .saturating_mul(fb.height())
        .saturating_mul(fb.bytes_per_pixel());
    bytes.min(u32::MAX as usize) as u32
}

/// Whether two rectangles share at least one pixel.
fn intersects(a: Rect, b: Rect) -> bool {
    let clipped = a.clip(&b);
    clipped.w > 0 && clipped.h > 0
}

/// Dirty part of the screen in percent, from the compositor's copy rectangle.
fn dirty_percent(rect: rkos_compositor::Rect, fb: &Framebuffer) -> u8 {
    let screen = fb.width().saturating_mul(fb.height()).max(1);
    let area = rect.area();
    area.saturating_mul(100)
        .checked_div(screen)
        .unwrap_or(0)
        .min(100) as u8
}

impl Desktop {
    /// A new, empty desktop for a 1024x768 screen.
    ///
    /// [`Desktop::render`] updates the cached screen size from the framebuffer,
    /// so the kernel only has to call `set_screen_size` when it opens windows
    /// before the first frame.
    pub fn new() -> Self {
        Self {
            windows: Vec::new(),
            palette: theme::current().palette,
            theme: theme::current(),
            clock: [0u8; CLOCK_CAP],
            clock_len: 0,
            date: [0u8; DATE_CAP],
            date_len: 0,
            clock_visible: true,
            next_id: 1,
            help_visible: false,
            screen: (1024, 768),
            cursor: (0, 0),
            // `render_with_cursor` is expected to show the pointer; a backend
            // without a mouse can call `set_cursor_visible(false)` once.
            cursor_visible: true,
            drag: None,
            resize: None,
            last_press: None,
            now_ms: 0,
            click_ring_until_ms: None,
            launchers: Vec::new(),
            start_menu_open: false,
            start_menu_index: 0,
            start_menu_opened_ms: None,
            pending_launch: None,
            restart_request: None,
            dialog: None,
            dialog_result: None,
            pointer_down: false,
            compositor: None,
            compositor_size: (0, 0),
            first_present: true,
            present_target: 0,
            direct_frame_presented: false,
            direct_mode_logged: false,
            wallpaper: None,
            perf: PerfOverlay::new(),
            last_dirty_pct: 0,
            direct_surface: None,
            direct_window: None,
            shader: PostShader::None,
            wobble_strength: 1.5,
            wobble_scratch: Vec::new(),
            wobble_scratch_failed: false,
        }
    }

    // -- screen ------------------------------------------------------------

    /// Cached screen size `(width, height)` in pixels.
    pub fn screen_size(&self) -> (i32, i32) {
        self.screen
    }

    // -- perf overlay ------------------------------------------------------

    /// The FPS/profiler overlay (F9). The process owner feeds the data.
    pub fn perf_overlay(&self) -> &PerfOverlay {
        &self.perf
    }

    /// Mutable overlay access for the process owner (counters, heap, clients).
    pub fn perf_overlay_mut(&mut self) -> &mut PerfOverlay {
        &mut self.perf
    }

    /// Toggle the overlay (same as F9); returns the new visibility.
    pub fn toggle_perf_overlay(&mut self) -> bool {
        self.perf.toggle()
    }

    /// Feed one presented frame.
    ///
    /// `start_ms`/`end_ms` bracket [`Desktop::render_present`]; the dirty area
    /// is the one the last present actually copied.
    pub fn perf_note_frame(&mut self, start_ms: u64, end_ms: u64, present_bytes: u32) {
        self.perf
            .note_frame(start_ms, end_ms, present_bytes, self.last_dirty_pct);
    }

    /// Update the cached screen size and keep every window on screen.
    pub fn set_screen_size(&mut self, width: i32, height: i32) {
        self.screen = (width.max(1), height.max(1));
        self.clamp_cursor();
        self.clamp_all_windows();
        // Maximized windows are anchored to the workspace, so a display-mode
        // change must re-anchor them; their `restore_rect` stays untouched.
        let work = self.workspace();
        let w = (work.w - 2 * MAXIMIZE_MARGIN).max(1);
        let h = (work.h - 2 * MAXIMIZE_MARGIN).max(1);
        let x = work.x + MAXIMIZE_MARGIN.min((work.w - w).max(0));
        let y = work.y + MAXIMIZE_MARGIN.min((work.h - h).max(0));
        for index in 0..self.windows.len() {
            if !self.windows[index].is_maximized() {
                continue;
            }
            let rect = Rect::new(x, y, w, h);
            if self.windows[index].rect != rect {
                self.windows[index].rect = rect;
                self.resize_app(index);
            }
        }
        // The start menu rows are anchored above the taskbar, so they have to
        // follow an early screen-size change as well.
        self.relayout_launchers();
        // A display-mode change must rescale the cached wallpaper from the
        // original pixels instead of stretching the old screen copy.
        self.rescale_wallpaper();
    }

    /// Set the whole-frame post-processing shader.
    ///
    /// The compositor applies it to the freshly drawn backbuffer before the
    /// diff; `None` is an exact no-op. A direct-surface overlay is only used
    /// while no shader is active, because client pixels bypass the backbuffer.
    pub fn set_shader(&mut self, shader: PostShader) {
        if self.shader == shader {
            return;
        }
        self.shader = shader;
        if let Some(compositor) = self.compositor.as_mut() {
            compositor.set_shader(shader);
        }
        // The next frame must paint the client area into the backbuffer so the
        // shader can process it.
        self.direct_surface = None;
    }

    /// Set the jelly-wobble strength (`0.0` = off, `1.5` = normal, `3.0` =
    /// strong, up to `11.0`).
    ///
    /// Applies live to every window, including running springs. Turning the
    /// effect off stops them immediately, so the next frame is the plain
    /// (unshifted) window. Returns `true` when the setting changed.
    pub fn set_wobble_strength(&mut self, scale: f32) -> bool {
        let scale = if scale.is_finite() {
            scale.clamp(0.0, 11.0)
        } else {
            0.0
        };
        if (self.wobble_strength - scale).abs() < 0.001 {
            return false;
        }
        self.wobble_strength = scale;
        for window in &mut self.windows {
            window.wobble.set_strength(scale);
        }
        true
    }

    /// Make sure the reusable offscreen window buffer exists.
    ///
    /// Allocated once (screen-sized) on the first wobbling frame. On failure
    /// the wobble is disabled and logged instead of panicking.
    fn ensure_wobble_scratch(&mut self) -> bool {
        if self.wobble_scratch_failed {
            return false;
        }
        let margin = WOBBLE_SHADOW_MARGIN.max(0) as usize;
        let need = (self.screen.0.max(1) as usize + 2 * margin)
            .saturating_mul(self.screen.1.max(1) as usize + 2 * margin);
        if need == 0 {
            return false;
        }
        if self.wobble_scratch.len() < need {
            let additional = need - self.wobble_scratch.len();
            if self.wobble_scratch.try_reserve_exact(additional).is_err() {
                self.wobble_scratch_failed = true;
                self.wobble_strength = 0.0;
                rkos_log::logln!(
                    "de: wobble offscreen buffer {} px not allocatable, wobble disabled",
                    need
                );
                return false;
            }
            self.wobble_scratch.resize(need, 0);
        }
        true
    }

    /// Current jelly-wobble strength scale (`0.0` = off).
    pub fn wobble_strength(&self) -> f32 {
        self.wobble_strength
    }

    /// Whether the jelly-wobble animation is enabled.
    pub fn wobble_enabled(&self) -> bool {
        self.wobble_strength > 0.0
    }

    /// Current post-processing shader.
    pub const fn shader(&self) -> PostShader {
        self.shader
    }

    /// Cycle the shader (F7 forward, F8 backward) and return the new one.
    pub fn cycle_shader(&mut self, forward: bool) -> PostShader {
        let next = if forward {
            self.shader.next()
        } else {
            self.shader.previous()
        };
        self.set_shader(next);
        next
    }

    // -- wallpaper ---------------------------------------------------------

    /// Set the desktop wallpaper from a decoded image.
    ///
    /// The image is scaled to the current screen once (aspect ratio kept,
    /// letterbox filled with the palette's desktop colour) and the source is
    /// kept for later display-mode changes. Returns `false` when the screen
    /// size is invalid or the scale buffer could not be allocated, in which
    /// case any previous wallpaper is left untouched.
    pub fn set_wallpaper(&mut self, image: Image) -> bool {
        let Some((scaled, placement)) = scaled_wallpaper(
            &image,
            self.screen,
            self.palette.desktop.to_rgb32(),
            WALLPAPER_FILTER,
        ) else {
            return false;
        };
        self.wallpaper = Some(Wallpaper {
            image,
            scaled,
            placement,
            filter: WALLPAPER_FILTER,
        });
        true
    }

    /// Convenience wrapper: set a wallpaper from RGBA8 bytes.
    pub fn set_wallpaper_rgba(&mut self, rgba: Vec<u8>, width: u32, height: u32) -> bool {
        match Image::from_rgba(width, height, rgba) {
            Ok(image) => self.set_wallpaper(image),
            Err(_) => false,
        }
    }

    /// Remove the wallpaper and return to the theme background.
    ///
    /// Returns `true` when a wallpaper was active.
    pub fn clear_wallpaper(&mut self) -> bool {
        self.wallpaper.take().is_some()
    }

    /// The active wallpaper, if one is set explicitly.
    pub fn wallpaper(&self) -> Option<&Wallpaper> {
        self.wallpaper.as_ref()
    }

    /// Whether a wallpaper is currently drawn instead of the theme background.
    pub fn has_wallpaper(&self) -> bool {
        self.wallpaper.is_some()
    }

    /// Rebuild the cached screen-sized copy from the source image.
    ///
    /// Called by [`Desktop::set_screen_size`] and [`Desktop::set_theme`] (the
    /// letterbox colour follows the palette). A scaling failure drops the
    /// cache but keeps the source so a later resize can retry.
    fn rescale_wallpaper(&mut self) -> bool {
        let Some(mut wallpaper) = self.wallpaper.take() else {
            return false;
        };
        let scaled = scaled_wallpaper(
            &wallpaper.image,
            self.screen,
            self.palette.desktop.to_rgb32(),
            wallpaper.filter,
        );
        let ok = match scaled {
            Some((pixels, placement)) => {
                wallpaper.scaled = pixels;
                wallpaper.placement = placement;
                true
            }
            None => false,
        };
        self.wallpaper = Some(wallpaper);
        ok
    }

    /// Area windows live in.
    ///
    /// Material themes keep the whole screen minus the bottom taskbar; the
    /// System 7 look uses the screen below its 22px top menu bar instead.
    pub fn workspace(&self) -> Rect {
        let (width, height) = self.screen;
        if self.is_system7() {
            return Rect::new(
                0,
                system7::MENU_BAR_H,
                width,
                (height - system7::MENU_BAR_H).max(0),
            );
        }
        Rect::new(0, 0, width, (height - METRICS.taskbar_h).max(0))
    }

    /// Whether the active theme uses the 1-bit System 7 chrome.
    pub fn is_system7(&self) -> bool {
        self.theme.is_system7()
    }

    /// Set the taskbar clock text (e.g. `20:15`).
    ///
    /// The text is copied into a fixed 24-byte buffer: no allocation, and the
    /// kernel can keep passing the `String` it builds with `write!`. Returns
    /// `true` when the text changed, so callers can skip a redraw.
    pub fn set_clock(&mut self, text: impl AsRef<str>) -> bool {
        let text = text.as_ref();
        let mut bytes = [0u8; CLOCK_CAP];
        let mut len = 0usize;
        for ch in text.chars() {
            let size = ch.len_utf8();
            if len + size > CLOCK_CAP {
                break;
            }
            let mut encoded = [0u8; 4];
            let slice = ch.encode_utf8(&mut encoded).as_bytes();
            bytes[len..len + size].copy_from_slice(slice);
            len += size;
        }
        if bytes[..len] == self.clock[..self.clock_len as usize] {
            return false;
        }
        self.clock = bytes;
        self.clock_len = len as u8;
        true
    }

    /// The taskbar clock text as last set (empty when unset).
    pub fn clock(&self) -> &str {
        core::str::from_utf8(&self.clock[..self.clock_len as usize]).unwrap_or("")
    }

    /// Set the date line shown next to the clock in the System 7 menu bar.
    ///
    /// Copied into a fixed buffer; the Material taskbars ignore it.
    pub fn set_date(&mut self, text: impl AsRef<str>) -> bool {
        let text = text.as_ref();
        let mut bytes = [0u8; DATE_CAP];
        let mut len = 0usize;
        for ch in text.chars() {
            let size = ch.len_utf8();
            if len + size > DATE_CAP {
                break;
            }
            let mut encoded = [0u8; 4];
            let slice = ch.encode_utf8(&mut encoded).as_bytes();
            bytes[len..len + size].copy_from_slice(slice);
            len += size;
        }
        if bytes[..len] == self.date[..self.date_len as usize] {
            return false;
        }
        self.date = bytes;
        self.date_len = len as u8;
        true
    }

    /// The menu bar date as last set (empty when unset).
    pub fn date(&self) -> &str {
        core::str::from_utf8(&self.date[..self.date_len as usize]).unwrap_or("")
    }

    /// Show or hide the taskbar clock (default: shown).
    ///
    /// Returns `true` when the visibility changed.
    pub fn set_clock_visible(&mut self, visible: bool) -> bool {
        let changed = self.clock_visible != visible;
        self.clock_visible = visible;
        changed
    }

    /// Whether the taskbar clock is shown.
    pub fn clock_visible(&self) -> bool {
        self.clock_visible
    }

    /// Replace the global theme used by the desktop and the apps.
    ///
    /// The theme becomes visible on the next frame; [`Desktop::theme_generation`]
    /// reports the change so the kernel can react. Returns `true` when the
    /// theme actually changed (an equal theme is a no-op).
    pub fn set_theme(&mut self, theme: Theme) -> bool {
        let changed = self.theme != theme;
        self.theme = theme;
        self.palette = theme.palette;
        // The System 7 look has neither a taskbar window list nor a minimize
        // box, so a minimized window would become unreachable. Restore them
        // when switching into that theme.
        if theme.is_system7() {
            for window in &mut self.windows {
                window.minimized = false;
            }
            if let Some(index) = self.focused_index() {
                self.resize_app(index);
            }
        }
        theme::set_theme(theme);
        if changed && self.wallpaper.is_some() {
            // The letterbox colour (and the compositing background of
            // transparent pixels) is the palette's desktop colour.
            self.rescale_wallpaper();
        }
        changed
    }

    /// The global theme's version; it rises whenever [`Desktop::set_theme`]
    /// changed something.
    pub fn theme_generation(&self) -> u64 {
        theme::global_generation()
    }

    /// The global theme (palette + radii + accent).
    pub fn theme(&self) -> Theme {
        self.theme
    }

    /// Select a named theme, e.g. `"orchis-light"`, optionally with an accent
    /// override (`Some(0xRRGGBB)`).
    ///
    /// The current corner radius is kept; unknown names fall back to
    /// `orchis-dark`. Returns `true` when the theme changed (a no-op otherwise),
    /// so the caller can skip a redraw.
    pub fn set_theme_name(&mut self, name: &str, accent: Option<u32>) -> bool {
        let radius = self.theme.radius;
        self.set_theme(Theme::from_name(name, accent, radius))
    }

    // -- pointer -----------------------------------------------------------

    /// Current pointer position as the hotspot `(x, y)` in screen pixels.
    pub fn cursor_position(&self) -> (i32, i32) {
        self.cursor
    }

    /// Whether [`Desktop::render_with_cursor`] paints the pointer.
    pub fn cursor_visible(&self) -> bool {
        self.cursor_visible
    }

    /// Show or hide the pointer. Hiding it also disables hover highlights.
    pub fn set_cursor_visible(&mut self, visible: bool) {
        self.cursor_visible = visible;
    }

    /// Move the pointer to an absolute position, clamped to the screen.
    ///
    /// Returns `true` when the position changed and a redraw is needed. The
    /// pointer hotspot may sit on the last pixel; the bitmap itself is clipped
    /// at the framebuffer edges.
    pub fn set_cursor(&mut self, x: i32, y: i32) -> bool {
        let (max_x, max_y) = ((self.screen.0 - 1).max(0), (self.screen.1 - 1).max(0));
        let next = (x.clamp(0, max_x), y.clamp(0, max_y));
        if next == self.cursor {
            return false;
        }
        self.cursor = next;
        self.sync_start_menu_hover();
        true
    }

    /// Move the pointer by a relative delta (for a virtio mouse).
    ///
    /// While a title bar drag is active this also moves the dragged window,
    /// clamped to the workspace above the taskbar. Returns `true` when the
    /// pointer or the window changed.
    /// Move the pointer to an absolute position and run drag/resize gestures.
    ///
    /// Absolute devices (tablet, USB mouse reporting absolute coordinates) call
    /// this instead of computing deltas in the kernel. It behaves exactly like
    /// [`Desktop::pointer_move`]: the position is clamped to the screen, an
    /// active resize/move gesture follows the pointer and the start menu hover
    /// updates.
    pub fn pointer_move_to(&mut self, x: i32, y: i32) -> bool {
        let (cx, cy) = self.cursor;
        self.pointer_move(x.saturating_sub(cx), y.saturating_sub(cy))
    }

    pub fn pointer_move(&mut self, dx: i32, dy: i32) -> bool {
        let (x, y) = self.cursor;
        let changed = self.set_cursor(x.saturating_add(dx), y.saturating_add(dy));

        if let Some(state) = self.resize {
            return self.update_resize(state, changed);
        }

        let Some(drag) = self.drag else {
            return changed;
        };
        let Some(index) = self.windows.iter().position(|w| w.id == drag.id) else {
            self.drag = None;
            return changed;
        };
        let rect = self.windows[index].rect;
        let work = self.workspace();
        let max_x = (work.w - rect.w).max(0);
        let max_y = (work.h - rect.h).max(0);
        let (nx, ny) = self.cursor;
        let x = nx.saturating_sub(drag.grab_x).clamp(work.x, work.x + max_x);
        let y = ny.saturating_sub(drag.grab_y).clamp(work.y, work.y + max_y);
        // Pressing the window against the taskbar: the rect is clamped, so the
        // pointer keeps travelling past the workspace edge. Only a *changed*
        // overrun fires, otherwise a held drag would hammer the spring.
        let desired_bottom = ny.saturating_sub(drag.grab_y).saturating_add(rect.h);
        let overrun = (desired_bottom - (work.y + work.h)).clamp(0, 120);
        if overrun != drag.last_overrun {
            if self.wobble_strength > 0.0 && overrun > 0 {
                self.windows[index].wobble.collide(overrun as f32);
            }
            if let Some(state) = self.drag.as_mut() {
                state.last_overrun = overrun;
            }
        }
        if (x, y) == (rect.x, rect.y) {
            return changed;
        }
        let dx = x - rect.x;
        self.windows[index].rect = Rect::new(x, y, rect.w, rect.h);
        self.windows[index].restore_rect = None;
        if self.wobble_strength > 0.0 {
            // The lower springs carry more weight, so the bottom edge lags.
            self.windows[index].wobble.impulse(dx as f32);
        }
        true
    }

    /// Apply the pointer position to the active resize gesture.
    fn update_resize(&mut self, state: ResizeState, cursor_moved: bool) -> bool {
        let Some(index) = self.windows.iter().position(|w| w.id == state.id) else {
            self.resize = None;
            return cursor_moved;
        };
        let work = self.workspace();
        let (min_client_w, min_client_h) = self.windows[index].min_client_size();
        let border = 2 * METRICS.border;
        let max_w = (work.w - state.start_rect.x).max(1);
        let max_h = (work.h - state.start_rect.y).max(1);
        let min_w = (min_client_w + border).min(max_w).max(1);
        let min_h = (min_client_h + border + METRICS.titlebar_h)
            .min(max_h)
            .max(1);

        let (pointer_x, pointer_y) = self.cursor;
        let mut width = state.start_rect.w;
        let mut height = state.start_rect.h;
        if state.edge.horizontal() {
            width = state
                .start_rect
                .w
                .saturating_add(pointer_x.saturating_sub(state.start_pointer.0));
        }
        if state.edge.vertical() {
            height = state
                .start_rect
                .h
                .saturating_add(pointer_y.saturating_sub(state.start_pointer.1));
        }
        let width = width.clamp(min_w, max_w);
        let height = height.clamp(min_h, max_h);

        let rect = self.windows[index].rect;
        if (width, height) == (rect.w, rect.h) {
            return cursor_moved;
        }
        self.windows[index].rect = Rect::new(rect.x, rect.y, width, height);
        self.windows[index].restore_rect = None;
        true
    }

    /// Re-layout the app after a completed resize gesture (exactly once).
    fn notify_resize(&mut self, id: WindowId) {
        if let Some(index) = self.windows.iter().position(|w| w.id == id) {
            self.resize_app(index);
        }
    }

    /// Window currently being resized, if any.
    pub fn resizing(&self) -> Option<WindowId> {
        self.resize.map(|state| state.id)
    }

    /// Pointer shape for the current position and gesture state.
    pub fn cursor_shape(&self) -> cursor::Shape {
        if let Some(state) = self.resize {
            return state.edge.cursor_shape();
        }
        let (x, y) = self.cursor;
        let Some(id) = self.window_at(x, y) else {
            return cursor::Shape::Arrow;
        };
        self.window(id)
            .and_then(|window| window.resize_edge_at(x, y))
            .map(ResizeEdge::cursor_shape)
            .unwrap_or(cursor::Shape::Arrow)
    }

    /// Press or release the left pointer button at the current cursor.
    ///
    /// * A press on a title bar starts a drag (unless it hits a button).
    /// * Two presses on the same title bar within [`DOUBLE_CLICK_MS`] toggle
    ///   maximize/restore.
    /// * Every press arms the click ring until `now_ms + CLICK_RING_MS`.
    ///
    /// `now_ms` is the caller's monotonic uptime in milliseconds. Returns
    /// `true` when the screen has to be repainted.
    pub fn pointer_button(&mut self, left: bool, pressed: bool, now_ms: u64) -> bool {
        if !left {
            return false;
        }
        self.now_ms = now_ms;
        self.pointer_down = pressed;
        if !pressed {
            // A resize gesture re-lays out the app exactly once, when it ends.
            if let Some(state) = self.resize.take() {
                self.notify_resize(state.id);
                return true;
            }
            return self.drag.take().is_some();
        }

        let (x, y) = self.cursor;
        let target = self.press_target(x, y);
        self.click_ring_until_ms = Some(now_ms.saturating_add(cursor::CLICK_RING_MS));

        let titlebar_id = match target {
            PressTarget::Title(id) => Some(id),
            _ => None,
        };
        let double_click = titlebar_id.is_some_and(|id| {
            self.last_press.is_some_and(|prev| {
                prev.window == Some(id)
                    && prev.titlebar
                    && now_ms >= prev.at_ms
                    && now_ms - prev.at_ms < DOUBLE_CLICK_MS
                    && (x - prev.x).abs() <= DOUBLE_CLICK_SLOP
                    && (y - prev.y).abs() <= DOUBLE_CLICK_SLOP
            })
        });

        let changed;
        if double_click {
            self.last_press = None;
            self.drag = None;
            self.resize = None;
            changed = self.click_internal(x, y, true);
        } else {
            self.last_press = Some(PressState {
                at_ms: now_ms,
                x,
                y,
                window: match target {
                    PressTarget::Title(id)
                    | PressTarget::TitleButton(id)
                    | PressTarget::Client(id) => Some(id),
                    _ => None,
                },
                titlebar: titlebar_id.is_some(),
            });
            changed = self.click_internal(x, y, false);
            match target {
                PressTarget::Title(id) => {
                    self.resize = None;
                    if let Some(window) = self.window(id) {
                        let rect = window.rect;
                        self.drag = Some(DragState {
                            id,
                            grab_x: x - rect.x,
                            grab_y: y - rect.y,
                            last_overrun: 0,
                        });
                    } else {
                        self.drag = None;
                    }
                }
                PressTarget::Resize(id, edge) => {
                    self.drag = None;
                    self.resize = self.window(id).map(|window| ResizeState {
                        id,
                        edge,
                        start_pointer: (x, y),
                        start_rect: window.rect,
                    });
                    self.focus(id);
                }
                _ => {
                    self.drag = None;
                    self.resize = None;
                }
            }
        }
        changed || self.cursor_visible
    }

    /// Supply the current time so the click ring can expire.
    ///
    /// Returns `true` when the ring was visible before and is gone now, i.e.
    /// when the screen has to be repainted once more.
    pub fn pointer_tick(&mut self, now_ms: u64) -> bool {
        let was_active = self.click_ring_active();
        self.now_ms = now_ms;
        let ring_expired = was_active && !self.click_ring_active();
        // Keep the kernel redrawing while the start menu fades in.
        let fading = self.start_menu_open && self.start_menu_fade() < 3;
        ring_expired || fading
    }

    /// Advance the jelly-wobble springs of every window by `dt_ms`.
    ///
    /// Returns `true` while at least one window was still wobbling before the
    /// update, so the caller keeps presenting frames until the springs rest.
    /// The extra frame after the last movement paints the plain window again.
    pub fn update_wobble(&mut self, dt_ms: u32) -> bool {
        if !self.wobble_enabled() {
            return false;
        }
        // Springs are tuned in seconds; clamp the step so a stalled frame does
        // not explode the integration.
        let dt = dt_ms.clamp(1, 50) as f32 / 1000.0;
        let mut was_active = false;
        for window in &mut self.windows {
            if window.wobble.is_resting() {
                continue;
            }
            was_active = true;
            window.wobble.update(dt);
        }
        was_active
    }

    /// Whether any window still wobbles (needs a repaint per frame).
    pub fn wobble_active(&self) -> bool {
        self.wobble_enabled() && self.windows.iter().any(|w| !w.wobble.is_resting())
    }

    /// Whether the click ring is visible at the last supplied timestamp.
    pub fn click_ring_active(&self) -> bool {
        self.click_ring_until_ms
            .is_some_and(|until| self.now_ms < until)
    }

    /// Window currently under the pointer, if any.
    ///
    /// The taskbar and a visible help overlay are not windows, so both return
    /// `None`. The result is the topmost non-minimized window.
    pub fn hover(&mut self) -> Option<WindowId> {
        if self.dialog.is_some() || self.help_visible || self.start_menu_open {
            return None;
        }
        let (x, y) = self.cursor;
        if self.taskbar_layout().bar.contains(x, y) {
            return None;
        }
        self.window_at(x, y)
    }

    /// Id of the window currently being dragged, if any.
    pub fn dragging(&self) -> Option<WindowId> {
        self.drag.map(|drag| drag.id)
    }

    /// What a press at `(x, y)` hits right now.
    fn press_target(&self, x: i32, y: i32) -> PressTarget {
        if self.dialog.is_some() {
            return PressTarget::Dialog;
        }
        if self.help_visible {
            return PressTarget::HelpOverlay;
        }
        if self.start_menu_open {
            return PressTarget::StartMenu;
        }
        if self.taskbar_layout().bar.contains(x, y) {
            return PressTarget::Taskbar;
        }
        let Some(index) = self
            .windows
            .iter()
            .rposition(|w| !w.minimized && w.rect.contains(x, y))
        else {
            return PressTarget::Empty;
        };
        let window = &self.windows[index];
        if window.titlebar_rect().contains(x, y) {
            // System 7 has no minimize box: only close (left) and zoom (right).
            let hit = if self.theme.is_symptom7() {
                window.symptom7_close_box().contains(x, y)
                    || window.symptom7_zoom_box().contains(x, y)
            } else if self.is_system7() {
                window.system7_close_box().contains(x, y)
                    || window.system7_zoom_box().contains(x, y)
            } else {
                let (minimize, maximize, close) = window.title_buttons();
                minimize.contains(x, y) || maximize.contains(x, y) || close.contains(x, y)
            };
            if hit {
                PressTarget::TitleButton(window.id)
            } else {
                PressTarget::Title(window.id)
            }
        } else if let Some(edge) = window.resize_edge_at(x, y) {
            PressTarget::Resize(window.id, edge)
        } else {
            PressTarget::Client(window.id)
        }
    }

    // -- windows -----------------------------------------------------------

    /// Open an application in an automatically placed window and focus it.
    pub fn open<A: App + 'static>(&mut self, app: A) -> WindowId {
        self.open_boxed(Box::new(app))
    }

    /// Open an already boxed application (used by the kernel, which builds the
    /// app before calling the WM).
    pub fn open_boxed(&mut self, mut app: Box<dyn App>) -> WindowId {
        let id = WindowId(self.next_id);
        // Keep ids unique even after 2^32 windows; `max(1)` avoids reusing 0.
        self.next_id = self.next_id.wrapping_add(1).max(1);

        let (preferred_w, preferred_h) = app.preferred_size();
        let work = self.workspace();
        let min_outer_w = MIN_CLIENT_W + 2 * METRICS.border;
        let min_outer_h = MIN_CLIENT_H + 2 * METRICS.border + METRICS.titlebar_h;
        let max_outer_w = ((work.w - 2 * SCREEN_MARGIN).max(min_outer_w))
            .min(work.w)
            .max(1);
        let max_outer_h = ((work.h - 2 * SCREEN_MARGIN).max(min_outer_h))
            .min(work.h)
            .max(1);

        let w = (preferred_w.max(1) + 2 * METRICS.border)
            .min(max_outer_w)
            .max(1);
        let h = (preferred_h.max(1) + 2 * METRICS.border + METRICS.titlebar_h)
            .min(max_outer_h)
            .max(1);

        // Cascade downwards/rightwards, wrapping after a few steps so windows
        // never march off the screen.
        let step = (self.windows.len() as i32).rem_euclid(CASCADE_STEPS.max(1)) * CASCADE;
        let x = work.x + (SCREEN_MARGIN + step).min((work.w - w).max(0));
        let y = work.y + (SCREEN_MARGIN + step).min((work.h - h).max(0));
        let rect = Rect::new(x, y, w, h);

        let client = client_rect_of(rect);
        app.resize(client.w.max(0), client.h.max(0));

        for window in &mut self.windows {
            window.focused = false;
        }
        let mut wobble = Wobble::new();
        wobble.set_strength(self.wobble_strength);
        self.windows.push(Window {
            id,
            app,
            rect,
            focused: true,
            minimized: false,
            restore_rect: None,
            wobble,
        });
        id
    }

    /// Install the start menu entries.
    ///
    /// The kernel owns app creation, so selecting an entry only records the
    /// request; the kernel picks it up via [`Desktop::take_launch`]. The
    /// rectangles returned by [`Desktop::launchers`] are the menu rows for the
    /// current screen size and are recomputed on install and on screen-size
    /// changes.
    pub fn set_launchers(&mut self, entries: &[(u8, &'static str)]) {
        let owned: Vec<(u8, String)> = entries
            .iter()
            .map(|&(id, label)| (id, String::from(label)))
            .collect();
        self.set_launchers_owned(&owned);
    }

    /// Install launchers with owned labels (e.g. from `launcher.conf`).
    pub fn set_launchers_owned(&mut self, entries: &[(u8, String)]) {
        self.launchers.clear();
        for (id, label) in entries {
            self.launchers.push(Launcher {
                id: *id,
                label: label.clone(),
                rect: Rect::default(),
            });
        }
        if self.start_menu_index >= self.launchers.len() {
            self.start_menu_index = self.launchers.len().saturating_sub(1);
        }
        self.relayout_launchers();
    }

    /// Start menu entries currently installed.
    pub fn launchers(&self) -> &[Launcher] {
        &self.launchers
    }

    /// The launcher id selected in the start menu, if any.
    pub fn take_launch(&mut self) -> Option<u8> {
        self.pending_launch.take()
    }

    // -- start menu --------------------------------------------------------

    /// Whether the start menu is currently open.
    pub fn start_menu_open(&self) -> bool {
        self.start_menu_open
    }

    /// Index of the highlighted start menu row.
    pub fn start_menu_index(&self) -> usize {
        self.start_menu_index
    }

    /// Screen rectangle of the start menu panel.
    ///
    /// The panel sits on the left edge directly above the taskbar and grows
    /// with the number of entries; on narrow screens it is clamped to the
    /// screen width.
    pub fn start_menu_rect(&self) -> Rect {
        let (screen_w, _) = self.screen;
        let bar = self.taskbar_layout().bar;
        let rows = self.launchers.len().max(1) as i32;
        let header = self.start_menu_header_height();
        let h = header + rows * START_MENU_ROW_H + 2 * START_MENU_PAD;
        let w = START_MENU_W.min((screen_w - 2 * METRICS.padding).max(64));
        if self.is_system7() {
            // The menu bar is at the top, so the menu drops down from it.
            let y = (bar.bottom() + START_MENU_GAP).min(self.screen.1.saturating_sub(1));
            return Rect::new(bar.x + 8, y, w, h);
        }
        let y = (bar.y - START_MENU_GAP - h).max(0);
        Rect::new(METRICS.padding, y, w, h)
    }

    /// Header height of the start menu for the current screen size.
    ///
    /// The header is dropped when the panel would otherwise not fit above the
    /// taskbar (e.g. six entries on 320x200), so all entries stay reachable.
    fn start_menu_header_height(&self) -> i32 {
        let bar = self.taskbar_layout().bar;
        let rows = self.launchers.len().max(1) as i32;
        let full = MENU_HEADER_H + rows * START_MENU_ROW_H + 2 * START_MENU_PAD;
        let available = if self.is_system7() {
            (self.screen.1 - bar.bottom() - START_MENU_GAP).max(0)
        } else {
            (bar.y - START_MENU_GAP).max(0)
        };
        if full <= available {
            MENU_HEADER_H
        } else {
            0
        }
    }

    /// Open the start menu (closes the help overlay first).
    ///
    /// Returns `false` when it was already open.
    pub fn open_start_menu(&mut self) -> bool {
        self.help_visible = false;
        let was_open = self.start_menu_open;
        // Every open starts on the first entry, like a fresh menu.
        self.start_menu_index = 0;
        self.start_menu_opened_ms = Some(self.now_ms);
        self.start_menu_open = true;
        !was_open
    }

    /// Close the start menu. Returns `true` when it was open.
    pub fn close_start_menu(&mut self) -> bool {
        let was_open = self.start_menu_open;
        self.start_menu_open = false;
        was_open
    }

    /// Fade-in step of the start menu: `3` means fully visible.
    ///
    /// The kernel supplies a clock via [`Desktop::pointer_tick`]; without one
    /// (tests, keyboard-only backends) the menu is drawn immediately.
    fn start_menu_fade(&self) -> u8 {
        let Some(opened) = self.start_menu_opened_ms else {
            return 3;
        };
        if self.now_ms == 0 {
            return 3;
        }
        (((self.now_ms.saturating_sub(opened)) / START_MENU_FADE_MS) as u8).min(3)
    }

    /// Toggle the start menu (also bound to `F12`).
    pub fn toggle_start_menu(&mut self) -> bool {
        if self.start_menu_open {
            self.close_start_menu()
        } else {
            self.open_start_menu()
        }
    }

    /// Move the highlighted row by `delta`, wrapping around.
    fn move_start_menu_selection(&mut self, delta: i32) -> bool {
        let count = self.launchers.len();
        if count == 0 {
            return false;
        }
        let current = self.start_menu_index.min(count - 1) as i32;
        let next = (current + delta).rem_euclid(count as i32) as usize;
        if next == current as usize {
            return false;
        }
        self.start_menu_index = next;
        true
    }

    /// Select the highlighted entry: record the launch request and close.
    fn select_start_menu(&mut self) -> bool {
        let Some(entry) = self.launchers.get(self.start_menu_index) else {
            return self.close_start_menu();
        };
        self.pending_launch = Some(entry.id);
        self.start_menu_open = false;
        true
    }

    /// Index of the menu row containing `(x, y)`, if any.
    fn start_menu_row_at(&self, x: i32, y: i32) -> Option<usize> {
        self.launchers
            .iter()
            .position(|entry| entry.rect.contains(x, y))
    }

    /// Keep the highlighted row under the pointer while the menu is open.
    fn sync_start_menu_hover(&mut self) {
        if !self.start_menu_open {
            return;
        }
        if let Some(index) = self.start_menu_row_at(self.cursor.0, self.cursor.1) {
            self.start_menu_index = index;
        }
    }

    /// Recompute the menu row rectangles for the current screen size.
    ///
    /// Rows are stored in [`Launcher::rect`], so the renderer, the hit test and
    /// [`Desktop::launchers`] always agree. Runs on install, on screen-size
    /// changes and once per full frame; it does not allocate.
    fn relayout_launchers(&mut self) {
        if self.launchers.is_empty() {
            return;
        }
        let menu = self.start_menu_rect();
        let header = self.start_menu_header_height();
        let row_w = (menu.w - 2 * START_MENU_PAD).max(0);
        for (index, launcher) in self.launchers.iter_mut().enumerate() {
            launcher.rect = Rect::new(
                menu.x + START_MENU_PAD,
                menu.y + START_MENU_PAD + header + index as i32 * START_MENU_ROW_H,
                row_w,
                START_MENU_ROW_H,
            );
        }
    }

    /// Number of open windows.
    pub fn window_count(&self) -> usize {
        self.windows.len()
    }

    /// Look up a window by id.
    pub fn window(&self, id: WindowId) -> Option<&Window> {
        self.windows.iter().find(|w| w.id == id)
    }

    /// Mutable lookup by id.
    pub fn window_mut(&mut self, id: WindowId) -> Option<&mut Window> {
        self.windows.iter_mut().find(|w| w.id == id)
    }

    /// The id of the focused window (the topmost window flagged as focused).
    pub fn focused_id(&self) -> Option<WindowId> {
        self.windows.iter().rev().find(|w| w.focused).map(|w| w.id)
    }

    /// Index of the focused window in the stacking order.
    pub fn focused_index(&self) -> Option<usize> {
        let id = self.focused_id()?;
        self.windows.iter().position(|w| w.id == id)
    }

    /// Whether the focused window requests continuous redraws (animation).
    ///
    /// The help overlay pauses animation; minimized windows do not animate.
    pub fn wants_animation(&self) -> bool {
        if self.help_visible {
            return false;
        }
        // A settling window has to be repainted every frame even when no app
        // requests animation.
        if self.wobble_active() {
            return true;
        }
        match self.focused_window() {
            Some(window) => !window.minimized && window.app.wants_animation(),
            None => false,
        }
    }

    /// The focused window, if any.
    pub fn focused_window(&self) -> Option<&Window> {
        self.windows.iter().rev().find(|w| w.focused)
    }

    /// The focused window, mutable.
    pub fn focused_window_mut(&mut self) -> Option<&mut Window> {
        self.windows.iter_mut().rev().find(|w| w.focused)
    }

    /// Topmost visible window containing the point.
    pub fn window_at(&self, x: i32, y: i32) -> Option<WindowId> {
        self.windows
            .iter()
            .rev()
            .find(|w| !w.minimized && w.rect.contains(x, y))
            .map(|w| w.id)
    }

    /// Focus a window, raise it and un-minimize it.
    ///
    /// Returns `true` when the visible layout changed.
    pub fn focus(&mut self, id: WindowId) -> bool {
        let Some(index) = self.windows.iter().position(|w| w.id == id) else {
            return false;
        };
        let was_focused = self.windows[index].focused;
        let already_top = index + 1 == self.windows.len();
        for window in &mut self.windows {
            window.focused = window.id == id;
        }
        self.windows[index].minimized = false;
        self.raise(id);
        if !was_focused || !already_top {
            rkos_log::logln!(
                "de: focus {:?} (click at {}x{})",
                id,
                self.cursor.0,
                self.cursor.1
            );
        }
        !was_focused || !already_top
    }

    /// Move a window to the top of the stacking order.
    pub fn raise(&mut self, id: WindowId) -> bool {
        let Some(index) = self.windows.iter().position(|w| w.id == id) else {
            return false;
        };
        if index + 1 == self.windows.len() {
            return false;
        }
        let window = self.windows.remove(index);
        self.windows.push(window);
        true
    }

    /// Focus the next window in creation order (cycles).
    pub fn focus_next(&mut self) -> bool {
        self.cycle_focus(true)
    }

    /// Focus the previous window in creation order (cycles).
    pub fn focus_prev(&mut self) -> bool {
        self.cycle_focus(false)
    }

    fn cycle_focus(&mut self, forward: bool) -> bool {
        let mut ids: Vec<WindowId> = self
            .windows
            .iter()
            .filter(|w| !w.minimized)
            .map(|w| w.id)
            .collect();
        if ids.is_empty() {
            return false;
        }
        ids.sort_unstable();
        let current = self.focused_id();
        let position = current.and_then(|id| ids.iter().position(|&candidate| candidate == id));
        let next = match position {
            Some(position) if forward => (position + 1) % ids.len(),
            Some(position) => (position + ids.len() - 1) % ids.len(),
            None => {
                if forward {
                    0
                } else {
                    ids.len() - 1
                }
            }
        };
        self.focus(ids[next])
    }

    /// Close a window; focus falls back to the topmost remaining window.
    pub fn close_window(&mut self, id: WindowId) -> bool {
        let Some(index) = self.windows.iter().position(|w| w.id == id) else {
            return false;
        };
        let was_focused = self.windows[index].focused;
        if self.resize.is_some_and(|state| state.id == id) {
            self.resize = None;
        }
        if self.drag.is_some_and(|drag| drag.id == id) {
            self.drag = None;
        }
        self.windows[index].wobble.reset();
        self.windows.remove(index);
        if was_focused || self.focused_id().is_none() {
            self.focus_topmost();
        }
        true
    }

    /// Close the focused window. Returns `true` when a window was closed.
    pub fn close_focused(&mut self) -> bool {
        match self.focused_id() {
            Some(id) => self.close_window(id),
            None => false,
        }
    }

    /// Hide a window; if it had the focus, the next visible window gets it.
    pub fn minimize(&mut self, id: WindowId) -> bool {
        let Some(index) = self.windows.iter().position(|w| w.id == id) else {
            return false;
        };
        if self.windows[index].minimized {
            return false;
        }
        if self.resize.is_some_and(|state| state.id == id) {
            self.resize = None;
        }
        self.windows[index].wobble.reset();
        self.windows[index].minimized = true;
        if self.windows[index].focused {
            self.focus_topmost();
        }
        true
    }

    /// Show a minimized window and focus it.
    pub fn unminimize(&mut self, id: WindowId) -> bool {
        let hidden = match self.window(id) {
            Some(window) => window.minimized,
            None => return false,
        };
        if !hidden {
            return false;
        }
        self.focus(id)
    }

    // -- geometry ----------------------------------------------------------

    /// Stretch a window over the whole workspace (`maximize` + margins).
    pub fn maximize(&mut self, id: WindowId) {
        let Some(index) = self.windows.iter().position(|w| w.id == id) else {
            return;
        };
        if self.resize.is_some_and(|state| state.id == id) {
            self.resize = None;
        }
        if self.windows[index].restore_rect.is_none() {
            self.windows[index].restore_rect = Some(self.windows[index].rect);
        }
        self.windows[index].wobble.reset();
        let work = self.workspace();
        let w = (work.w - 2 * MAXIMIZE_MARGIN).max(1);
        let h = (work.h - 2 * MAXIMIZE_MARGIN).max(1);
        let x = work.x + MAXIMIZE_MARGIN.min((work.w - w).max(0));
        let y = work.y + MAXIMIZE_MARGIN.min((work.h - h).max(0));
        self.windows[index].rect = Rect::new(x, y, w, h);
        self.windows[index].minimized = false;
        self.resize_app(index);
        self.focus(id);
    }

    /// Restore the geometry saved by [`Desktop::maximize`].
    pub fn restore(&mut self, id: WindowId) -> bool {
        let Some(index) = self.windows.iter().position(|w| w.id == id) else {
            return false;
        };
        let Some(rect) = self.windows[index].restore_rect.take() else {
            return false;
        };
        self.windows[index].wobble.reset();
        self.windows[index].rect = rect;
        self.resize_app(index);
        true
    }

    /// Toggle the maximized state; returns `true` when something changed.
    pub fn toggle_maximize(&mut self, id: WindowId) -> bool {
        let Some(window) = self.window(id) else {
            return false;
        };
        if window.is_maximized() {
            self.restore(id)
        } else {
            self.maximize(id);
            true
        }
    }

    /// Move and resize a window in one step, clamped to the workspace.
    ///
    /// Useful for a kernel that wants a specific layout; the app is notified
    /// about the new client size.
    pub fn set_window_rect(&mut self, id: WindowId, rect: Rect) -> bool {
        let Some(index) = self.windows.iter().position(|w| w.id == id) else {
            return false;
        };
        let Some(rect) = clamped_to(rect, self.workspace()) else {
            return false;
        };
        if self.windows[index].rect == rect {
            return false;
        }
        self.windows[index].restore_rect = None;
        self.windows[index].wobble.reset();
        self.windows[index].rect = rect;
        self.resize_app(index);
        true
    }

    /// Move the focused window by `(dx, dy)`, clamped to the workspace.
    pub fn move_focused(&mut self, dx: i32, dy: i32) -> bool {
        let Some(index) = self.focused_index() else {
            return false;
        };
        let rect = self.windows[index].rect;
        let work = self.workspace();
        let max_x = (work.w - rect.w).max(0);
        let max_y = (work.h - rect.h).max(0);
        let x = rect.x.saturating_add(dx).clamp(work.x, work.x + max_x);
        let y = rect.y.saturating_add(dy).clamp(work.y, work.y + max_y);
        if x == rect.x && y == rect.y {
            return false;
        }
        self.windows[index].rect = Rect::new(x, y, rect.w, rect.h);
        self.windows[index].restore_rect = None;
        self.windows[index].wobble.reset();
        true
    }

    /// Resize a window to a client size, clamped to its minimum and to the
    /// workspace; the app is re-laid out.
    ///
    /// The minimum comes from the app's preferred size, but is never below
    /// [`MIN_RESIZE_W`] x [`MIN_RESIZE_H`]. Returns `true` when the size
    /// changed.
    pub fn resize_window(&mut self, id: WindowId, client_w: i32, client_h: i32) -> bool {
        let Some(index) = self.windows.iter().position(|w| w.id == id) else {
            return false;
        };
        let work = self.workspace();
        let rect = self.windows[index].rect;
        let (min_client_w, min_client_h) = self.windows[index].min_client_size();
        let border = 2 * METRICS.border;
        let max_w = (work.w - rect.x).max(1);
        let max_h = (work.h - rect.y).max(1);
        let min_w = (min_client_w + border).min(max_w).max(1);
        let min_h = (min_client_h + border + METRICS.titlebar_h)
            .min(max_h)
            .max(1);
        let width = client_w.max(0).saturating_add(border).clamp(min_w, max_w);
        let height = client_h
            .max(0)
            .saturating_add(border + METRICS.titlebar_h)
            .clamp(min_h, max_h);
        if (width, height) == (rect.w, rect.h) {
            return false;
        }
        self.windows[index].wobble.reset();
        self.windows[index].rect = Rect::new(rect.x, rect.y, width, height);
        self.windows[index].restore_rect = None;
        self.resize_app(index);
        true
    }

    /// Grow/shrink the focused window, clamped to the workspace and to its
    /// minimum client size (per app, at least 320x200).
    pub fn resize_focused(&mut self, dw: i32, dh: i32) -> bool {
        let Some(index) = self.focused_index() else {
            return false;
        };
        let rect = self.windows[index].rect;
        let work = self.workspace();
        // Same minimum as the mouse handles: per app, but at least 320x200.
        let (min_client_w, min_client_h) = self.windows[index].min_client_size();
        let max_w = (work.w - rect.x).max(1);
        let max_h = (work.h - rect.y).max(1);
        let min_w = (min_client_w + 2 * METRICS.border).min(max_w).max(1);
        let min_h = (min_client_h + 2 * METRICS.border + METRICS.titlebar_h)
            .min(max_h)
            .max(1);
        let w = rect.w.saturating_add(dw).clamp(min_w, max_w);
        let h = rect.h.saturating_add(dh).clamp(min_h, max_h);
        if w == rect.w && h == rect.h {
            return false;
        }
        self.windows[index].rect = Rect::new(rect.x, rect.y, w, h);
        self.windows[index].restore_rect = None;
        self.resize_app(index);
        true
    }

    fn resize_app(&mut self, index: usize) {
        if let Some(window) = self.windows.get_mut(index) {
            let client = window.client_rect();
            window.app.resize(client.w.max(0), client.h.max(0));
        }
    }

    fn focus_topmost(&mut self) {
        let target = self.windows.iter().rposition(|w| !w.minimized);
        for (index, window) in self.windows.iter_mut().enumerate() {
            window.focused = Some(index) == target;
        }
    }

    fn clamp_all_windows(&mut self) {
        let work = self.workspace();
        for index in 0..self.windows.len() {
            let Some(rect) = clamped_to(self.windows[index].rect, work) else {
                continue;
            };
            if rect == self.windows[index].rect {
                continue;
            }
            self.windows[index].rect = rect;
            self.resize_app(index);
        }
    }

    // -- taskbar -----------------------------------------------------------

    /// Taskbar geometry for the current screen size and window list.
    ///
    /// In the System 7 look this is the 22px menu bar at the top of the screen
    /// (no window buttons, clock/date on the right).
    pub fn taskbar_layout(&self) -> TaskbarLayout {
        if self.is_system7() {
            return self.menu_bar_layout();
        }
        let (screen_w, screen_h) = self.screen;
        let bar_h = METRICS.taskbar_h.min(screen_h.max(0));
        let bar = Rect::new(
            0,
            (screen_h - METRICS.taskbar_h).max(0),
            screen_w.max(0),
            bar_h,
        );

        let label = Rect::new(
            METRICS.padding,
            bar.y,
            9 + LOGO_SMALL_SIZE as i32 + 4 + TASKBAR_LABEL.len() as i32 * 8,
            bar.h,
        );

        let help_w = TASKBAR_HELP.len() as i32 * 8 + 8;
        let help = Rect::new(
            (screen_w - METRICS.padding - help_w).max(0),
            bar.y,
            help_w.min(screen_w.max(0)),
            bar.h,
        );

        // Clock, right-aligned before the help pill. It is shortened when the
        // start button and the window buttons would not leave room for it.
        let clock = self.clock_text();
        let clock_right = (help.x - METRICS.padding).max(label.right() + METRICS.padding);
        let max_clock_w = (clock_right - (label.right() + METRICS.padding)).max(0);
        let mut clock_w = clock.chars().count() as i32 * 8;
        if clock_w > max_clock_w {
            clock_w = (max_clock_w / 8) * 8;
        }
        let clock_rect = Rect::new((clock_right - clock_w).max(0), bar.y, clock_w, bar.h);

        // The start menu entries live in the menu above the taskbar, so the
        // window buttons start directly after the `rkos` start button.
        let buttons_left = label.right() + METRICS.padding;
        let buttons_right = (clock_rect.x - METRICS.padding).max(buttons_left);
        let available = (buttons_right - buttons_left).max(0);
        let fits = if available >= TASKBAR_BUTTON_MIN {
            ((available + TASKBAR_GAP) / (TASKBAR_BUTTON_MIN + TASKBAR_GAP)) as usize
        } else {
            0
        };
        let button_count = fits.min(self.windows.len());
        let button_w = if button_count > 0 {
            ((available - TASKBAR_GAP * (button_count as i32 - 1)) / button_count as i32)
                .clamp(1, TASKBAR_BUTTON_MAX)
        } else {
            0
        };

        TaskbarLayout {
            bar,
            label,
            clock: clock_rect,
            help,
            buttons_left,
            buttons_right,
            button_w,
            button_count,
            gap: TASKBAR_GAP,
        }
    }

    /// Geometry of the System 7 top menu bar.
    ///
    /// The `label` field is the `rkos` menu title; `clock` reserves room for
    /// the clock and date on the right. There are no window buttons, so
    /// `button_count` is 0 and `help` is empty.
    fn menu_bar_layout(&self) -> TaskbarLayout {
        let (screen_w, _) = self.screen;
        let bar = Rect::new(
            0,
            0,
            screen_w.max(0),
            system7::MENU_BAR_H.min(self.screen.1),
        );
        let label = Rect::new(10, bar.y, 4 * 8 + 12, bar.h);
        let right_text = self.menu_bar_text();
        let right_w = right_text.chars().count() as i32 * 8;
        let clock_w = (right_w + 12).min((screen_w - label.right() - 8).max(0));
        let clock = Rect::new(
            (bar.right() - 10 - clock_w).max(label.right()),
            bar.y,
            clock_w,
            bar.h,
        );
        TaskbarLayout {
            bar,
            label,
            clock,
            help: Rect::new(0, 0, 0, 0),
            buttons_left: bar.right(),
            buttons_right: bar.right(),
            button_w: 0,
            button_count: 0,
            gap: TASKBAR_GAP,
        }
    }

    /// Right-aligned text of the System 7 menu bar: `date  clock`.
    fn menu_bar_text(&self) -> String {
        let clock = self.clock_text();
        let date = self.date();
        match (date.is_empty(), clock.is_empty()) {
            (true, _) => String::from(clock),
            (false, true) => String::from(date),
            (false, false) => alloc::format!("{date}  {clock}"),
        }
    }

    /// Rectangle of the taskbar button of `id`, if that button is shown.
    pub fn taskbar_button_rect(&self, id: WindowId) -> Option<Rect> {
        let index = self.windows.iter().position(|w| w.id == id)?;
        self.taskbar_layout().button_rect(index)
    }

    /// Text drawn in the taskbar clock slot (empty when hidden or unset).
    fn clock_text(&self) -> &str {
        if self.clock_visible {
            self.clock()
        } else {
            ""
        }
    }

    // -- help overlay ------------------------------------------------------

    /// Whether the help overlay is currently visible.
    pub fn help_visible(&self) -> bool {
        self.help_visible
    }

    /// Show/hide the help overlay.
    pub fn set_help(&mut self, visible: bool) {
        self.help_visible = visible;
    }

    /// Toggle the help overlay.
    pub fn toggle_help(&mut self) {
        self.help_visible = !self.help_visible;
    }

    // -- dialogs -----------------------------------------------------------

    /// Open a modal OK/Abbrechen dialog; returns `false` if one is already open.
    pub fn show_dialog(&mut self, title: impl Into<String>, message: impl Into<String>) -> bool {
        self.show_dialog_with(Dialog::new(title, message))
    }

    /// Open a modal dialog with explicit buttons.
    pub fn show_dialog_with(&mut self, dialog: Dialog) -> bool {
        if self.dialog.is_some() {
            return false;
        }
        self.help_visible = false;
        self.start_menu_open = false;
        self.dialog_result = None;
        self.dialog = Some(dialog);
        true
    }

    /// Whether a dialog is currently open.
    pub fn dialog_open(&self) -> bool {
        self.dialog.is_some()
    }

    /// The open dialog, if any.
    pub fn dialog(&self) -> Option<&Dialog> {
        self.dialog.as_ref()
    }

    /// Take the last dialog result (`Some(true)` = OK, `Some(false)` = cancel).
    pub fn take_dialog_result(&mut self) -> Option<bool> {
        self.dialog_result.take()
    }

    /// Close the dialog without a result.
    pub fn close_dialog(&mut self) -> bool {
        self.dialog.take().is_some()
    }

    /// Screen rectangle of the open (or next) dialog.
    pub fn dialog_rect(&self) -> Rect {
        let (screen_w, screen_h) = self.screen;
        let w = 420.min((screen_w - 40).max(180));
        let h = 180.min((screen_h - 60).max(120));
        Rect::new(
            ((screen_w - w) / 2).max(0),
            ((screen_h - h) / 2).max(0),
            w,
            h,
        )
    }

    /// `(OK, Abbrechen)` button rectangles of the open dialog.
    pub fn dialog_buttons(&self) -> Option<(Rect, Rect)> {
        let dialog = self.dialog.as_ref()?;
        system7::dialog_button_rects(self.dialog_rect(), &dialog.ok)
    }

    /// Finish the open dialog with a result.
    fn finish_dialog(&mut self, ok: bool) -> bool {
        if self.dialog.take().is_none() {
            return false;
        }
        self.dialog_result = Some(ok);
        true
    }

    /// Route a click while a dialog is open (modal: only the buttons react).
    fn click_dialog(&mut self, x: i32, y: i32) -> bool {
        let Some((ok, cancel)) = self.dialog_buttons() else {
            return false;
        };
        if ok.contains(x, y) {
            return self.finish_dialog(true);
        }
        if cancel.contains(x, y) {
            return self.finish_dialog(false);
        }
        false
    }

    // -- input -------------------------------------------------------------

    /// Route a key press. Returns `true` when the screen has to be redrawn.
    pub fn handle_key(&mut self, key: Key) -> bool {
        // F9 toggles the perf overlay globally: it works while a window, the
        // start menu or a modal dialog is in front, like the restart keys.
        if key == Key::F(9) {
            self.perf.toggle();
            return true;
        }
        // F5 and Ctrl+R are global: the userland restart must work no matter
        // which window, menu or dialog is in front. The process owner (the DE
        // binary) performs the actual restart.
        if let Some(name) = restart_key_name(key) {
            self.restart_request = Some(name);
            return true;
        }
        // A dialog is modal: its buttons are the only key targets.
        if self.dialog.is_some() {
            return match key {
                Key::Enter => self.finish_dialog(true),
                Key::Escape => self.finish_dialog(false),
                _ => false,
            };
        }

        // The help overlay is modal for Escape: it never reaches an app.
        if self.help_visible && (key == Key::Escape || key == Key::Enter) {
            self.help_visible = false;
            return true;
        }

        // The start menu is modal for navigation and activation: arrows, Enter
        // and Escape never reach the focused app while it is open.
        if self.start_menu_open {
            match key {
                Key::Up => return self.move_start_menu_selection(-1),
                Key::Down => return self.move_start_menu_selection(1),
                Key::Enter => return self.select_start_menu(),
                Key::Escape => {
                    self.start_menu_open = false;
                    return true;
                }
                Key::Tab => {
                    self.start_menu_open = false;
                    return self.focus_next();
                }
                Key::F(1) | Key::Unknown => {
                    self.start_menu_open = false;
                    self.toggle_help();
                    return true;
                }
                Key::F(12) => {
                    self.start_menu_open = false;
                    return true;
                }
                _ => {}
            }
        }

        // 1. The focused app has first claim on the key.
        if let Some(index) = self.focused_index() {
            let id = self.windows[index].id;
            match self.windows[index].app.key(key) {
                KeyOutcome::Handled => return true,
                KeyOutcome::Close => return self.close_window(id),
                KeyOutcome::Ignored => {}
            }
        }

        // 2. Window manager shortcuts.
        match key {
            Key::Tab => self.focus_next(),
            // F1 toggles the help overlay; `Unknown` keeps working for
            // backends that cannot report function keys.
            Key::F(1) | Key::Unknown => {
                self.start_menu_open = false;
                self.toggle_help();
                true
            }
            // F12 mirrors the `rkos` logo click: open/close the start menu.
            Key::F(12) => self.toggle_start_menu(),
            Key::CtrlD => {
                if self.help_visible {
                    self.help_visible = false;
                    true
                } else {
                    self.close_focused()
                }
            }
            _ => false,
        }
    }

    /// Take a pending userland-restart request (F5/Ctrl+R).
    ///
    /// Returns the key name for the log line, e.g. `Some("F5")`.
    pub fn take_restart_request(&mut self) -> Option<&'static str> {
        self.restart_request.take()
    }

    /// Route a click at screen coordinates. Returns `true` when the screen has
    /// to be redrawn. A click anywhere closes the help overlay first.
    ///
    /// This is the keyboard/backends entry point; it never double-clicks
    /// because it has no timestamp. Use [`Desktop::pointer_button`] for the
    /// pointer, which adds drags, double clicks and the click ring.
    pub fn click(&mut self, x: i32, y: i32) -> bool {
        self.click_internal(x, y, false)
    }

    /// Shared click routing for [`Desktop::click`] and pointer presses.
    fn click_internal(&mut self, x: i32, y: i32, double_click: bool) -> bool {
        if self.dialog.is_some() {
            return self.click_dialog(x, y);
        }
        if self.help_visible {
            self.help_visible = false;
            return true;
        }

        // The start menu is modal. A pointer click only *focuses* (highlights)
        // a row: apps are started from the terminal, never by a slow mouse
        // click. Keyboard Enter/Return still selects the highlighted row.
        if self.start_menu_open {
            if let Some(index) = self.start_menu_row_at(x, y) {
                self.start_menu_index = index;
                // A menu click launches the selected entry (the terminal
                // `run <name>` command remains the alternative).
                self.select_start_menu();
                return true;
            }
            self.start_menu_open = false;
            return true;
        }

        let layout = self.taskbar_layout();
        // The `rkos` logo opens the start menu.
        if layout.start_button_rect().contains(x, y) {
            return self.open_start_menu();
        }
        if layout.bar.contains(x, y) {
            if layout.help.contains(x, y) {
                self.help_visible = true;
                return true;
            }
            for index in 0..layout.button_count {
                if layout
                    .button_rect(index)
                    .is_some_and(|rect| rect.contains(x, y))
                {
                    return self.activate_window(index);
                }
            }
            return false;
        }

        let Some(index) = self
            .windows
            .iter()
            .rposition(|w| !w.minimized && w.rect.contains(x, y))
        else {
            return false;
        };
        let id = self.windows[index].id;

        if self.windows[index].titlebar_rect().contains(x, y) {
            if self.theme.is_symptom7() {
                if self.windows[index].symptom7_close_box().contains(x, y) {
                    return self.close_window(id);
                }
                if self.windows[index].symptom7_zoom_box().contains(x, y) {
                    return self.toggle_maximize(id);
                }
            } else if self.is_system7() {
                if self.windows[index].system7_close_box().contains(x, y) {
                    return self.close_window(id);
                }
                if self.windows[index].system7_zoom_box().contains(x, y) {
                    return self.toggle_maximize(id);
                }
            } else {
                if self.windows[index].close_button_rect().contains(x, y) {
                    return self.close_window(id);
                }
                if self.windows[index].minimize_button_rect().contains(x, y) {
                    return self.minimize(id);
                }
                if self.windows[index].maximize_button_rect().contains(x, y) {
                    return self.toggle_maximize(id);
                }
            }
            if double_click {
                // Focus first so the toggled window is active and raised, then
                // maximize or restore it.
                let focused = self.focus(id);
                return self.toggle_maximize(id) || focused;
            }
        }
        self.focus(id)
    }

    /// Taskbar button behaviour: focus/restore, or minimize an active window.
    fn activate_window(&mut self, index: usize) -> bool {
        let Some(window) = self.windows.get(index) else {
            return false;
        };
        let id = window.id;
        if window.focused && !window.minimized {
            return self.minimize(id);
        }
        self.focus(id)
    }

    // -- rendering ---------------------------------------------------------

    /// Paint the complete desktop without any pointer UI.
    ///
    /// Always repaints everything and can be called repeatedly with the same
    /// result; the screen size is refreshed from the framebuffer. This stays
    /// the deterministic, pointer-free frame used by tests and keyboard-only
    /// backends.
    pub fn render(&mut self, fb: &mut Framebuffer) {
        self.render_internal(fb, false, false);
    }

    /// Paint the complete desktop plus hover highlights and the pointer.
    ///
    /// Identical to [`Desktop::render`] while [`Desktop::set_cursor_visible`]
    /// is `false`. The pointer is drawn after windows, taskbar and the help
    /// overlay, so it is never covered by the desktop chrome.
    pub fn render_with_cursor(&mut self, fb: &mut Framebuffer) {
        self.render_internal(fb, true, false);
    }

    /// Render the complete DE frame and copy only the changed rows into `fb`.
    ///
    /// On 32-bit `XRGB8888` surfaces the frame is composed into a lazy
    /// backbuffer (3 MiB at 1024x768) and [`Compositor::present`] copies only
    /// the changed row spans into `fb`; the first frame (and the first frame
    /// after a target/size change) is copied in full. On `Bgr32`/other formats,
    /// or when the backbuffer cannot be allocated, the frame is rendered
    /// directly and the full frame size is returned.
    ///
    /// Returns the number of bytes written to `fb`; a row-diff present can be
    /// a few hundred bytes, so the kernel can log `present_kb` without knowing
    /// anything about compositing.
    pub fn render_present(&mut self, fb: &mut Framebuffer, cursor: bool) -> u32 {
        // Direct fallback for GOP Bgr32 (and any non-XRGB8888 surface).
        if fb.format() != PixelFormat::Rgb32 {
            if !self.direct_mode_logged {
                rkos_log::logln!("de: direct presentation ({:?})", fb.format());
                self.direct_mode_logged = true;
            }
            // Free the backbuffer: it cannot be used for this format.
            self.compositor = None;
            self.compositor_size = (0, 0);
            self.first_present = true;
            self.present_target = 0;
            return self.render_direct(fb, cursor);
        }

        let target = fb.as_ptr() as usize;
        if target != self.present_target {
            self.present_target = target;
            self.first_present = true;
        }

        if !self.ensure_compositor(fb) {
            return self.render_direct(fb, cursor);
        }

        // Move the compositor out of `self` while the DE renders into it: the
        // render methods need `&mut self`, and borrowing both `self` and
        // `self.compositor` mutably at once is not allowed.
        let mut comp = match self.compositor.take() {
            Some(comp) => comp,
            None => return self.render_direct(fb, cursor),
        };
        // A shader needs the client pixels in the backbuffer: the direct
        // overlay bypasses it and the compositor's shader pass cannot see them.
        let allow_direct = self.shader == PostShader::None;
        let rendered = comp.with_framebuffer(|backbuffer| {
            self.render_internal(backbuffer, cursor, allow_direct);
        });
        if rendered.is_none() {
            rkos_log::logln!(
                "de: compositor geometry invalid ({}x{}), frame skipped",
                comp.width(),
                comp.height()
            );
            self.compositor = Some(comp);
            return 0;
        }

        let overlay = self
            .direct_surface
            .as_ref()
            .map(|direct| rkos_compositor::Overlay {
                x: direct.rect.x,
                y: direct.rect.y,
                width: direct.width,
                height: direct.height,
                stride: direct.stride,
                pixels: direct.pixels.as_slice(),
            });
        let dirty = if self.first_present {
            let rect = comp.present_full_with_overlay(fb, overlay.as_ref());
            self.first_present = false;
            rkos_log::logln!("de: first frame (full) presented");
            rect
        } else {
            comp.present_with_overlay(fb, overlay.as_ref())
        };
        let copied = comp.last_present_bytes().min(u32::MAX as u64) as u32;
        // The direct-surface path copies the client pixels straight to the
        // front and reports only the surrounding row diffs, so the surface
        // rectangle is part of what was presented even though it is not in
        // `dirty`. Without this union the overlay would report `dirty 0 %`
        // while an animated client visibly redraws.
        let presented = match overlay.as_ref() {
            Some(surface) => dirty.union(rkos_compositor::Rect::new(
                surface.x,
                surface.y,
                surface.width.min(i32::MAX as usize) as i32,
                surface.height.min(i32::MAX as usize) as i32,
            )),
            None => dirty,
        };
        self.last_dirty_pct = dirty_percent(presented, fb);
        self.compositor = Some(comp);
        copied
    }

    /// Present only the last direct surface, without repainting the desktop.
    ///
    /// This is the steady-state animation path: the backbuffer behind the
    /// surface window did not change since the last full frame, so a full
    /// wallpaper/window/taskbar redraw and the full-screen diff are pure
    /// overhead. The surface pixels are refreshed from the app (double-buffered
    /// clients alternate their buffers) and copied straight to the front.
    ///
    /// Returns `None` when the cached direct surface is gone, moved, covered or
    /// the compositor is not in overlay steady state; the caller must then do a
    /// normal [`Desktop::render_present`].
    pub fn render_present_overlay_only(&mut self, fb: &mut Framebuffer) -> Option<u32> {
        if self.shader != PostShader::None || self.first_present || self.compositor.is_none() {
            return None;
        }
        let window_id = self.direct_window?;
        let cached = self.direct_surface.as_ref()?;
        let cached_rect = cached.rect;
        let palette = self.palette;
        let index = self
            .windows
            .iter()
            .position(|window| window.id == window_id)?;
        let direct = {
            let window = &mut self.windows[index];
            if window.minimized {
                return None;
            }
            let client = window.client_rect();
            window.app.direct_surface(client, &palette)?
        };
        // Re-run the stacking/pointer/menu checks; returns None when another
        // window or the pointer now covers the client area.
        let (_, direct) = self.pick_direct_surface(alloc::vec![(index, direct)], true)?;
        if direct.rect != cached_rect {
            return None;
        }
        self.direct_surface = Some(direct.clone());

        let overlay = rkos_compositor::Overlay {
            x: direct.rect.x,
            y: direct.rect.y,
            width: direct.width,
            height: direct.height,
            stride: direct.stride,
            pixels: direct.pixels.as_slice(),
        };
        let mut comp = self.compositor.take()?;
        let result = comp.present_overlay_only(fb, &overlay);
        let copied = comp.last_present_bytes().min(u32::MAX as u64) as u32;
        let dirty = result;
        self.compositor = Some(comp);
        match dirty {
            Some(dirty) => {
                self.last_dirty_pct = dirty_percent(dirty, fb);
                Some(copied)
            }
            None => None,
        }
    }

    /// Ensure a compositor matching the current `fb` size exists.
    ///
    /// A failed allocation for a size is not retried every frame; a size
    /// change (or returning to `XRGB8888`) resets the attempt.
    fn ensure_compositor(&mut self, fb: &Framebuffer) -> bool {
        let wanted = (fb.width(), fb.height());
        if self.compositor_size == wanted {
            return self.compositor.is_some();
        }

        self.compositor_size = wanted;
        self.compositor = Compositor::new(wanted.0, wanted.1);
        if let Some(compositor) = self.compositor.as_mut() {
            compositor.set_shader(self.shader);
        }
        self.first_present = true;
        if let Some(comp) = self.compositor.as_ref() {
            self.direct_frame_presented = false;
            self.direct_mode_logged = false;
            rkos_log::logln!(
                "de: compositor {}x{}, backbuffer {} MiB",
                wanted.0,
                wanted.1,
                comp.backbuffer_bytes() / (1024 * 1024)
            );
        } else {
            rkos_log::logln!("de: direct presentation (compositor allocation failed)");
            self.direct_mode_logged = true;
        }
        self.compositor.is_some()
    }

    /// Direct presentation without a backbuffer; always writes the full frame.
    fn render_direct(&mut self, fb: &mut Framebuffer, cursor: bool) -> u32 {
        self.render_internal(fb, cursor, false);
        self.last_dirty_pct = 100;
        if !self.direct_frame_presented {
            self.direct_frame_presented = true;
            rkos_log::logln!("de: first frame (full) presented");
        }
        full_frame_bytes(fb)
    }

    fn render_internal(&mut self, fb: &mut Framebuffer, pointer_ui: bool, allow_direct: bool) {
        self.direct_surface = None;
        let width = fb.width() as i32;
        let height = fb.height() as i32;
        self.screen = (width.max(1), height.max(1));
        self.clamp_cursor();
        self.clamp_all_windows();

        // The renderer reads the global theme exactly here; every helper below
        // gets the palette and radii from this snapshot.
        let theme = self.theme;
        let palette = theme.palette;
        self.palette = palette;
        let wallpaper_drawn = match self.wallpaper.as_ref() {
            // An explicitly selected wallpaper wins over both theme
            // backgrounds; `system7` keeps its dither only when no wallpaper
            // is configured.
            Some(wallpaper)
                if wallpaper.placement.width > 0
                    && wallpaper.scaled.len() == (width as usize * height as usize) =>
            {
                fb.blit_rgb32(0, 0, width as usize, height as usize, &wallpaper.scaled)
            }
            _ => false,
        };
        if !wallpaper_drawn {
            if palette.symptom7 {
                // Symptom 7 uses the original GTK `.background` colour as a
                // flat desktop (the blue wallpaper in the screenshots is a
                // user wallpaper, not part of the theme).
                fb.clear(palette.desktop);
            } else if palette.system7 {
                // 1-bit desktop: the classic 50 % checkerboard.
                system7::dither(fb, Rect::new(0, 0, width, height));
            } else {
                fb.clear(palette.desktop);
                draw_background(fb, width, height, &palette);
            }
        }

        // Hover is only part of the pointer frame; `render` must stay
        // byte-identical to the keyboard-only desktop.
        let pointer = if pointer_ui && self.cursor_visible && !self.help_visible {
            Some(self.cursor)
        } else {
            None
        };

        let focused = self.focused_id();
        let resize = self.resize.map(|state| (state.id, state.edge));
        // Decide up-front whether each window may skip its backbuffer
        // composition. This must match `direct_eligible` exactly: if the answer
        // is `false` the app still has to paint into the backbuffer, otherwise a
        // rejected overlay (pointer over the window, menu open, covered by a
        // higher window) would present the stale backbuffer under the client.
        let direct_flags: Vec<bool> = if allow_direct {
            self.windows
                .iter()
                .enumerate()
                .map(|(index, window)| {
                    !window.minimized
                        && window.rect.w > 0
                        && window.rect.h > 0
                        // A wobbling window is sheared in the backbuffer, so
                        // its client pixels have to be composed there too.
                        && window.wobble.is_resting()
                        && self.direct_eligible(index, window.client_rect(), pointer_ui)
                })
                .collect()
        } else {
            Vec::new()
        };
        let mut direct_candidates: Vec<(usize, DirectSurface)> = Vec::new();
        // Only a wobbling desktop ever touches the offscreen buffer: the
        // resting path draws straight into `fb` exactly as before (no
        // allocation, no extra copy).
        let needs_wobble = self
            .windows
            .iter()
            .any(|window| !window.minimized && !window.wobble.is_resting());
        let wobble_ready = needs_wobble && self.ensure_wobble_scratch();
        let mut wobble_scratch = core::mem::take(&mut self.wobble_scratch);
        for (index, window) in self.windows.iter_mut().enumerate() {
            if window.minimized {
                continue;
            }
            let window_direct = direct_flags.get(index).copied().unwrap_or(false);
            let wobbling = wobble_ready && !window.wobble.is_resting();
            let rect = window.rect;
            let margin = WOBBLE_SHADOW_MARGIN;
            let outer = Rect::new(
                rect.x - margin,
                rect.y - margin,
                rect.w + 2 * margin,
                rect.h + 2 * margin,
            );
            let width = outer.w.max(0) as usize;
            let height = outer.h.max(0) as usize;
            let needed = width.saturating_mul(height);
            let mut offscreen = if wobbling && needed > 0 && needed <= wobble_scratch.len() {
                // SAFETY: the sub-slice holds exactly `width * height` pixels
                // and is not touched through another reference while the view
                // lives (draw_window returns before the blit reads it).
                unsafe {
                    Framebuffer::from_slice(
                        &mut wobble_scratch[..needed],
                        width,
                        height,
                        width,
                        PixelFormat::Rgb32,
                    )
                }
            } else {
                None
            };
            let direct = if let Some(off) = offscreen.as_mut() {
                // The margin keeps the real backdrop, then the whole window
                // (shadow + frame + title + client) is painted into the
                // offscreen so all of it moves with the shift.
                copy_wobble_backdrop(fb, off, outer, rect);
                let saved = window.rect;
                window.rect = Rect::new(margin, margin, saved.w, saved.h);
                let local_pointer = pointer.map(|(x, y)| (x - saved.x + margin, y - saved.y + margin));
                let direct = draw_window(
                    off,
                    window,
                    &palette,
                    Some(window.id) == focused,
                    local_pointer,
                    theme.window_radius(),
                    resize
                        .filter(|(id, _)| *id == window.id)
                        .map(|(_, edge)| edge),
                    false,
                );
                window.rect = saved;
                direct
            } else {
                draw_window(
                    fb,
                    window,
                    &palette,
                    Some(window.id) == focused,
                    pointer,
                    theme.window_radius(),
                    resize
                        .filter(|(id, _)| *id == window.id)
                        .map(|(_, edge)| edge),
                    window_direct,
                )
            };
            // Blit the offscreen window row-wise with its shift; the vacated
            // columns keep the backdrop (wallpaper, theme, window below).
            if let Some(offscreen) = offscreen.take() {
                drop(offscreen);
                blit_wobble_rows(fb, outer, rect, &window.wobble, &wobble_scratch[..needed]);
            }
            if let Some(direct) = direct {
                direct_candidates.push((index, direct));
            }
        }
        self.wobble_scratch = wobble_scratch;

        // Launcher positions depend on the taskbar layout, which depends on the
        // screen size: keep them in sync before the frame is composed.
        self.relayout_launchers();
        let layout = self.taskbar_layout();
        draw_taskbar(
            fb,
            &layout,
            &palette,
            focused,
            &self.windows,
            self.clock_text(),
            self.date(),
            pointer,
            self.start_menu_open,
            theme.taskbar_button_radius(),
        );

        // The start menu sits above the taskbar and below the help overlay.
        if self.start_menu_open {
            let hovered = if pointer_ui {
                self.start_menu_row_at(self.cursor.0, self.cursor.1)
            } else {
                None
            };
            draw_start_menu(
                fb,
                &palette,
                self.start_menu_rect(),
                &self.launchers,
                self.start_menu_index,
                hovered,
                self.start_menu_fade(),
                theme.panel_radius(),
                self.start_menu_header_height(),
            );
        }

        if self.help_visible {
            draw_help(fb, &palette, width, height, theme.panel_radius());
        }

        if let Some(dialog) = self.dialog.clone() {
            draw_dialog_overlay(
                fb,
                &palette,
                self.dialog_rect(),
                &dialog,
                pointer,
                self.pointer_down,
            );
        }

        // FPS/profiler panel: above windows/help/dialogs, below the pointer so
        // the cursor is never hidden by it.
        if self.perf.visible() {
            self.perf.draw(fb, &palette);
        }

        if pointer_ui && self.cursor_visible {
            cursor::draw_shape(
                fb,
                self.cursor.0,
                self.cursor.1,
                self.cursor_shape(),
                self.click_ring_active(),
            );
        }
        if allow_direct {
            let picked = self.pick_direct_surface(direct_candidates, pointer_ui);
            self.direct_window = picked.as_ref().map(|(index, _)| self.windows[*index].id);
            self.direct_surface = picked.map(|(_, direct)| direct);
        } else {
            self.direct_surface = None;
            self.direct_window = None;
        }
    }

    /// Pick the topmost direct surface that nothing drawn later can cover.
    fn pick_direct_surface(
        &self,
        candidates: Vec<(usize, DirectSurface)>,
        pointer_ui: bool,
    ) -> Option<(usize, DirectSurface)> {
        candidates
            .into_iter()
            .filter(|(index, direct)| self.direct_eligible(*index, direct.rect, pointer_ui))
            .last()
    }

    /// Whether nothing drawn after window `index` can cover `rect`.
    ///
    /// Used both to decide ("do not compose into the backbuffer") and to
    /// validate a cached direct surface on animation-only frames. The two must
    /// stay in sync, otherwise the client area shows stale backbuffer pixels.
    fn direct_eligible(&self, index: usize, rect: Rect, pointer_ui: bool) -> bool {
        if rect.w <= 0 || rect.h <= 0 {
            return false;
        }
        // Windows later in the list are painted above this one.
        if self
            .windows
            .iter()
            .skip(index + 1)
            .any(|window| !window.minimized && intersects(window.rect, rect))
        {
            return false;
        }
        let cursor_box = Rect::new(self.cursor.0, self.cursor.1, 24, 24);
        if pointer_ui && self.cursor_visible && intersects(cursor_box, rect) {
            return false;
        }
        if self.start_menu_open && intersects(self.start_menu_rect(), rect) {
            return false;
        }
        if self.help_visible {
            return false;
        }
        if self.dialog.is_some() && intersects(self.dialog_rect(), rect) {
            return false;
        }
        let taskbar_top = (self.screen.1 - METRICS.taskbar_h).max(0);
        if rect.bottom() > taskbar_top {
            return false;
        }
        true
    }

    /// Keep the pointer inside the (possibly shrunk) screen.
    fn clamp_cursor(&mut self) {
        let max_x = (self.screen.0 - 1).max(0);
        let max_y = (self.screen.1 - 1).max(0);
        self.cursor = (self.cursor.0.clamp(0, max_x), self.cursor.1.clamp(0, max_y));
    }
}

impl Default for Desktop {
    fn default() -> Self {
        Self::new()
    }
}

/// Helper used by the apps to inspect the focus state without the WM.
pub fn focus_outcome(outcome: KeyOutcome) -> KeyOutcome {
    outcome
}

/// Key name when `key` asks for a userland restart (F5 or Ctrl+R).
fn restart_key_name(key: Key) -> Option<&'static str> {
    match key {
        Key::F(5) => Some("F5"),
        Key::CtrlR => Some("Strg+R"),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Drawing helpers
// ---------------------------------------------------------------------------

/// Clamp a window rectangle into the workspace (or `None` for an empty one).
fn clamped_to(rect: Rect, work: Rect) -> Option<Rect> {
    if work.w <= 0 || work.h <= 0 {
        return None;
    }
    let w = rect.w.clamp(1, work.w);
    let h = rect.h.clamp(1, work.h);
    let x = rect.x.clamp(work.x, work.x + (work.w - w).max(0));
    let y = rect.y.clamp(work.y, work.y + (work.h - h).max(0));
    Some(Rect::new(x, y, w, h))
}

/// Scale `image` into `wallpaper.scaled` for the given screen, filling the
/// letterbox with `background`. Keeps the wallpaper's placement in sync.
fn scaled_wallpaper(
    image: &Image,
    screen: (i32, i32),
    background: u32,
    filter: Filter,
) -> Option<(Vec<u32>, Placement)> {
    if screen.0 <= 0 || screen.1 <= 0 {
        return None;
    }
    let mut scaled = Vec::new();
    let placement = rkos_image::scale_to_fit(
        image,
        screen.0 as u32,
        screen.1 as u32,
        background,
        filter,
        &mut scaled,
    )?;
    Some((scaled, placement))
}

/// Desktop background: vertical gradient plus a faint 64px grid.
fn draw_background(fb: &mut Framebuffer, width: i32, height: i32, palette: &Palette) {
    if width <= 0 || height <= 0 {
        return;
    }
    for y in 0..height {
        let color = gradient_row(palette.desktop, palette.desktop_bottom, y, height);
        fb.fill_rect(0, y, width, 1, color);
    }
    let mut x = 64;
    while x < width {
        fb.fill_rect(x, 0, 1, height, palette.grid);
        x += 64;
    }
    let mut y = 64;
    while y < height {
        fb.fill_rect(0, y, width, 1, palette.grid);
        y += 64;
    }
}

// ---------------------------------------------------------------------------
// Shape helpers (rounded rectangles, circles) - integer only, no allocation
// ---------------------------------------------------------------------------

/// Integer square root (floor) for the small values used by the corner arcs.
fn isqrt(value: u32) -> i32 {
    if value == 0 {
        return 0;
    }
    let mut x = value;
    let mut y = value.div_ceil(2);
    while y < x {
        x = y;
        y = (x + value / x) / 2;
    }
    x as i32
}

/// Horizontal inset of `row` (measured from the edge) for a corner `radius`.
fn corner_inset(row: i32, radius: i32) -> i32 {
    if radius <= 0 || row >= radius {
        return 0;
    }
    let dy = radius - 1 - row;
    radius - isqrt((radius * radius - dy * dy) as u32)
}

/// Fill a rectangle with rounded corners and an optional vertical gradient.
///
/// `radius_top`/`radius_bottom` are clamped to half the rectangle size, so even
/// zero-size and tiny rectangles are safe.
fn fill_shaped(
    fb: &mut Framebuffer,
    rect: Rect,
    radius_top: i32,
    radius_bottom: i32,
    top: Color,
    bottom: Color,
) {
    if rect.w <= 0 || rect.h <= 0 {
        return;
    }
    let limit = (rect.w / 2).min(rect.h / 2).max(0);
    let radius_top = radius_top.clamp(0, limit);
    let radius_bottom = radius_bottom.clamp(0, limit);
    for row in 0..rect.h {
        let inset = if row < radius_top {
            corner_inset(row, radius_top)
        } else if row >= rect.h - radius_bottom {
            corner_inset(rect.h - 1 - row, radius_bottom)
        } else {
            0
        };
        let width = rect.w - 2 * inset;
        if width <= 0 {
            continue;
        }
        let color = if top == bottom {
            top
        } else {
            gradient_row(top, bottom, row, rect.h)
        };
        fb.fill_rect(rect.x + inset, rect.y + row, width, 1, color);
    }
}

/// Fill a rectangle with four equal rounded corners.
fn fill_round(fb: &mut Framebuffer, rect: Rect, radius: i32, color: Color) {
    fill_shaped(fb, rect, radius, radius, color, color);
}

/// Filled circle around `(cx, cy)` with the given radius.
fn fill_circle(fb: &mut Framebuffer, cx: i32, cy: i32, radius: i32, color: Color) {
    let radius = radius.max(0);
    for dy in -radius..=radius {
        let dx = isqrt((radius * radius - dy * dy) as u32);
        fb.fill_rect(cx - dx, cy + dy, 2 * dx + 1, 1, color);
    }
}

/// Paint the pixels outside the rounded bottom corners of `rect`.
///
/// Apps paint their client area as a plain rectangle (they only know [`Rect`]),
/// so the WM restores the two bottom corner cutouts after the app draw. At most
/// `radius * radius` pixels per corner.
fn fill_bottom_cutouts(fb: &mut Framebuffer, rect: Rect, radius: i32, color: Color) {
    let radius = radius.clamp(0, (rect.w / 2).min(rect.h / 2));
    for step in 0..radius {
        let inset = corner_inset(step, radius);
        if inset <= 0 {
            continue;
        }
        let row = rect.bottom() - 1 - step;
        fb.fill_rect(rect.x, row, inset, 1, color);
        fb.fill_rect(rect.right() - inset, row, inset, 1, color);
    }
}

/// One of the three round title bar buttons.
#[derive(Clone, Copy, PartialEq, Eq)]
enum TitleGlyph {
    Minimize,
    Maximize,
    /// Two overlapping squares while the window is maximized.
    Restore,
    Close,
}

/// Margin around the window that the offscreen buffer keeps for the shadow.
pub const WOBBLE_SHADOW_MARGIN: i32 = 16;

/// Blit one offscreen-rendered window (shadow + body) into `fb` with the shift.
///
/// `body` holds the `outer.w * outer.h` packed `XRGB8888` pixels rendered at
/// `(0, 0)`, where `outer` is the window rect grown by
/// [`WOBBLE_SHADOW_MARGIN`] on every side. Each row is copied to
/// `outer.x + shift`; the shift is sampled from the corresponding row of
/// `inner` (the window rect), so the shadow margin moves with the body. Pixels
/// the shift vacates are **not** written, so the backdrop stays visible and
/// the complete silhouette (including the shadow) deforms.
pub fn blit_wobble_rows(
    fb: &mut Framebuffer,
    outer: Rect,
    inner: Rect,
    wobble: &Wobble,
    body: &[u32],
) {
    if outer.w <= 0 || outer.h <= 0 || inner.h <= 0 || fb.bytes_per_pixel() != 4 {
        return;
    }
    let width = outer.w as usize;
    if body.len() < width * outer.h as usize {
        return;
    }
    let screen_w = fb.width() as i32;
    let screen_h = fb.height() as i32;
    let stride = fb.stride_px();
    let base = fb.as_mut_ptr() as *mut u32;
    let volatile = fb.is_volatile();
    let window_h = inner.h as f32;
    // Vertical squash against the taskbar: the window content is compressed
    // into `window_h - squash` rows, so the bottom edge moves up and the last
    // rows stay free for the taskbar/backdrop. The top row keeps its place.
    let squash = wobble.vertical_offset();
    let compressed = (window_h - squash).max(1.0);
    let margin = (inner.y - outer.y) as f32;
    for row in 0..outer.h {
        let y = outer.y + row;
        if y < 0 || y >= screen_h {
            continue;
        }
        let relative = row as f32 - margin;
        let source_row = if relative < 0.0 {
            // Top shadow margin: unchanged.
            row as f32
        } else if relative < window_h {
            // Window content: squeezed towards the top, bottom rows dropped.
            if relative >= compressed {
                continue;
            }
            let t = (relative / (compressed - 1.0).max(1.0)).clamp(0.0, 1.0);
            margin + relative + squash * t * t
        } else {
            // Bottom shadow margin: follows the compressed body upwards.
            margin + relative + squash
        };
        let source_row = (source_row + 0.5) as i32;
        if source_row < 0 || source_row >= outer.h {
            continue;
        }
        let row_in = source_row as usize;
        let window_row = (relative.clamp(0.0, window_h - 1.0)) as i32;
        // Defensive belt-and-braces clamp: the offscreen blit may never move a
        // row further than the hard cap, independent of the spring state.
        let shift = wobble
            .row_shift(window_row, inner.h)
            .clamp(-crate::wobble::MAX_SHIFT, crate::wobble::MAX_SHIFT);
        let t = (relative / (compressed - 1.0).max(1.0)).clamp(0.0, 1.0);
        // Rubber bulge: the lowest rows grow by a few pixels on both sides.
        let bulge = if squash > 0.5 {
            (squash * 0.2 * t * t * t * t + 0.5) as i32
        } else {
            0
        };
        let mut source_x = 0i32;
        let mut target_x = outer.x + shift;
        let mut count = outer.w;
        // Clip the shifted row to the screen; nothing is written outside it.
        if target_x < 0 {
            source_x = -target_x;
            count += target_x;
            target_x = 0;
        }
        if target_x + count > screen_w {
            count = screen_w - target_x;
        }
        count = count.min(outer.w - source_x);
        if count <= 0 {
            continue;
        }
        let row_start = row_in * width;
        let source = &body[row_start + source_x as usize
            ..row_start + source_x as usize + count as usize];
        // SAFETY: `y` is a valid row and the clipped `target_x..target_x+count`
        // lies inside the screen, so every destination pixel is in bounds.
        unsafe {
            let target = base.add(y as usize * stride + target_x as usize);
            if volatile {
                for (index, pixel) in source.iter().enumerate() {
                    core::ptr::write_volatile(target.add(index), *pixel);
                }
            } else {
                core::ptr::copy_nonoverlapping(source.as_ptr(), target, count as usize);
            }
            // The bulge repeats the edge column outside the row (still clipped
            // to the screen); it stays inside the shadow margin.
            if bulge > 0 {
                let left_pixel = body[row_start + source_x as usize];
                let right_pixel = body[row_start + source_x as usize + count as usize - 1];
                for step in 1..=bulge {
                    let lx = target_x - step;
                    if lx >= 0 {
                        let pixel = left_pixel;
                        if volatile {
                            core::ptr::write_volatile(base.add(y as usize * stride + lx as usize), pixel);
                        } else {
                            *base.add(y as usize * stride + lx as usize) = pixel;
                        }
                    }
                    let rx = target_x + count + step - 1;
                    if rx < screen_w {
                        let pixel = right_pixel;
                        if volatile {
                            core::ptr::write_volatile(base.add(y as usize * stride + rx as usize), pixel);
                        } else {
                            *base.add(y as usize * stride + rx as usize) = pixel;
                        }
                    }
                }
            }
        }
    }
}

/// Fill the shadow margin of the offscreen window with the real backdrop.
///
/// Only the ring outside `inner` is copied: the window itself paints every
/// pixel of `inner` (shadow + body), so the buffer never has uninitialised
/// gaps and the margin shows the wallpaper/window underneath when the shadow
/// moves. Both rectangles are in framebuffer coordinates.
pub fn copy_wobble_backdrop(
    fb: &Framebuffer,
    offscreen: &mut Framebuffer,
    outer: Rect,
    inner: Rect,
) {
    if fb.bytes_per_pixel() != 4
        || offscreen.bytes_per_pixel() != 4
        || outer.w <= 0
        || outer.h <= 0
    {
        return;
    }
    let screen_w = fb.width() as i32;
    let screen_h = fb.height() as i32;
    let source_stride = fb.stride_px();
    let target_stride = offscreen.stride_px();
    let source_base = fb.as_ptr() as *const u32;
    let target_base = offscreen.as_mut_ptr() as *mut u32;
    let source_volatile = fb.is_volatile();
    let target_volatile = offscreen.is_volatile();
    let inner_y0 = inner.y.max(outer.y);
    let inner_y1 = inner.bottom().min(outer.bottom());
    for row in 0..outer.h {
        let y = outer.y + row;
        if y < 0 || y >= screen_h {
            continue;
        }
        // Full row outside the window's vertical span, otherwise the two side
        // strips only.
        let segments: [(i32, i32); 2] = if y >= inner_y0 && y < inner_y1 {
            [
                (outer.x, inner.x.min(outer.right())),
                (inner.right().max(outer.x), outer.right()),
            ]
        } else {
            [(outer.x, outer.right()), (0, 0)]
        };
        for (start, end) in segments {
            let start = start.max(0);
            let end = end.min(screen_w);
            if end <= start {
                continue;
            }
            let count = (end - start) as usize;
            let source_x = start - outer.x;
            let source_row = (y - outer.y) as usize;
            // SAFETY: the source lies inside `fb` (clipped to the screen) and
            // the destination column range `source_x..source_x+count` lies
            // inside `outer` (hence inside `offscreen`).
            unsafe {
                let source = source_base.add(y as usize * source_stride + start as usize);
                let target = target_base.add(source_row * target_stride + source_x as usize);
                if source_volatile || target_volatile {
                    for index in 0..count {
                        let pixel = if source_volatile {
                            core::ptr::read_volatile(source.add(index))
                        } else {
                            *source.add(index)
                        };
                        if target_volatile {
                            core::ptr::write_volatile(target.add(index), pixel);
                        } else {
                            *target.add(index) = pixel;
                        }
                    }
                } else {
                    core::ptr::copy_nonoverlapping(source, target, count);
                }
            }
        }
    }
}

fn draw_window(
    fb: &mut Framebuffer,
    window: &mut Window,
    palette: &Palette,
    focused: bool,
    pointer: Option<(i32, i32)>,
    theme_radius: i32,
    resizing: Option<ResizeEdge>,
    allow_direct: bool,
) -> Option<DirectSurface> {
    let rect = window.rect;
    if rect.w <= 0 || rect.h <= 0 {
        return None;
    }
    if palette.symptom7 {
        draw_symptom7_window(fb, window, palette, focused, pointer);
        return None;
    }
    if palette.system7 {
        draw_system7_window(fb, window, palette, focused, pointer);
        return None;
    }
    let radius = theme_radius.min(rect.w / 2).min(rect.h / 2).max(0);

    // Material elevation: three layers, offset downwards and lighter towards
    // the outside. Focused windows cast a wider shadow. While a window
    // wobbles the caller renders the whole thing (shadow included) offscreen,
    // so the shadow moves with the body.
    let spread = if focused { 3 } else { 1 };
    for layer in 0..3 {
        let grow = spread * (3 - layer);
        let drop = 2 * (3 - layer);
        let shade = lerp_color(palette.shadow, palette.desktop, ((2 - layer) as u8) * 70);
        let shadow = Rect::new(
            rect.x - grow,
            rect.y - grow + drop,
            rect.w + 2 * grow,
            rect.h + 2 * grow,
        );
        fill_round(fb, shadow, radius + grow, shade);
    }

    // 1px contour plus the body.
    fill_round(fb, rect, radius, palette.frame(focused));
    let inner_radius = (radius - METRICS.border).max(0);
    let titlebar = window.titlebar_rect();

    // Title bar: rounded top, square bottom, subtle vertical gradient.
    fill_shaped(
        fb,
        titlebar,
        inner_radius,
        0,
        palette.titlebar_top(focused),
        palette.titlebar_bg(focused),
    );

    // Client area: square top, rounded bottom, then the app's own painting.
    // Surface clients may hand over their pixels for the direct present path;
    // in that case the backbuffer keeps its previous content under the client
    // and the compositor copies the client pixels to the front buffer.
    let client = window.client_rect();
    let mut direct = None;
    if client.w > 0 && client.h > 0 {
        direct = allow_direct
            .then(|| window.app.direct_surface(client, palette))
            .flatten();
        if direct.is_none() {
            let body = palette.window_bg(focused);
            fill_shaped(fb, client, 0, inner_radius, body, body);
            window.app.draw(fb, client, palette);
            // Apps paint a rectangle, so restore the rounded bottom corners
            // with a dark shadow tone.
            fill_bottom_cutouts(
                fb,
                client,
                inner_radius,
                lerp_color(palette.shadow, palette.desktop, 70),
            );
        }
    }

    // Title (centred, left aligned when it does not fit) and the three discs.
    let (minimize, maximize, close) = window.title_buttons();
    if titlebar.w > 0 && titlebar.h > 0 {
        {
            let mut canvas = Canvas::new(fb, titlebar);
            draw_window_title(
                &mut canvas,
                titlebar,
                minimize,
                window.app.title(),
                palette,
                focused,
            );
        }
        let hovered = |button: Rect| pointer.is_some_and(|(px, py)| button.contains(px, py));
        draw_title_button(
            fb,
            titlebar,
            minimize,
            TitleGlyph::Minimize,
            hovered(minimize),
            palette,
        );
        let maximize_glyph = if window.is_maximized() {
            TitleGlyph::Restore
        } else {
            TitleGlyph::Maximize
        };
        draw_title_button(
            fb,
            titlebar,
            maximize,
            maximize_glyph,
            hovered(maximize),
            palette,
        );
        draw_title_button(
            fb,
            titlebar,
            close,
            TitleGlyph::Close,
            hovered(close),
            palette,
        );
    }

    // Focus indicator: a 2px accent line at the bottom of the title bar.
    if focused && titlebar.h >= 3 {
        fb.fill_rect(
            titlebar.x + 8,
            titlebar.bottom() - 2,
            (titlebar.w - 16).max(0),
            2,
            palette.accent,
        );
    }

    draw_resize_grip(fb, rect, palette, resizing);
    direct
}

/// One window in the Symptom 7 look: 1 px black frame, off-white chrome,
/// striped 23 px title bar, close/zoom boxes, white client area and a size box.
/// There is no drop shadow at all.
fn draw_symptom7_window(
    fb: &mut Framebuffer,
    window: &mut Window,
    palette: &Palette,
    focused: bool,
    pointer: Option<(i32, i32)>,
) {
    let rect = window.rect;
    let titlebar = window.titlebar_rect();

    // Flat body first: no shadow layer, the frame goes on last.
    symptom7::fill(fb, rect, palette.window);
    symptom7::titlebar(fb, titlebar, palette, focused);

    let close = symptom7::close_box_rect(titlebar);
    let zoom = symptom7::zoom_box_rect(titlebar);

    // Title: centred between the boxes, drawn on a clean chrome patch so the
    // 8x16 bitmap glyphs stay readable over the stripes.
    let left = close.right() + 6;
    let right = (zoom.x - 6).max(left);
    let title = window.app.title();
    let available = (right - left).max(0);
    let max_chars = (available / 8) as usize;
    if max_chars > 0 && titlebar.h >= 16 {
        let shown = title.chars().count().min(max_chars);
        let text_w = shown as i32 * 8;
        let x = left + ((available - text_w) / 2).max(0);
        let patch = Rect::new(
            (x - 4).max(left),
            titlebar.y + 1,
            text_w + 8,
            (titlebar.h - 2).max(0),
        );
        symptom7::fill(fb, patch, palette.titlebar_bg(focused));
        let mut cx = x;
        for ch in title.bytes().take(shown) {
            if cx + 8 > right {
                break;
            }
            fb.draw_char(cx, titlebar.y + (titlebar.h - 16) / 2, ch, palette.text);
            cx += 8;
        }
    }

    let hovered = |r: Rect| pointer.is_some_and(|(px, py)| r.contains(px, py));
    symptom7::close_box(fb, close, palette, hovered(close));
    symptom7::zoom_box(fb, zoom, palette, hovered(zoom));

    // Client area: white document surface, painted by the app.
    let client = window.client_rect();
    if client.w > 0 && client.h > 0 {
        symptom7::fill(fb, client, palette.window);
        window.app.draw(fb, client, palette);
        // Surface clients bring their own Material palette. The Symptom 7
        // window keeps the Macintosh paper look by mapping their pixels to
        // ink/paper, exactly like the 1-bit System 7 path.
        if window.app.paints_own_palette() {
            threshold_to_1bit(fb, client);
        }
        draw_symptom7_size_box(fb, client, palette);
    }

    // The frame goes last so neither the app nor the stripes can cover it.
    symptom7::frame(fb, rect, palette.border);
}

/// Classic bottom-right size box for the Symptom 7 window.
fn draw_symptom7_size_box(fb: &mut Framebuffer, client: Rect, palette: &Palette) {
    if client.w < 24 || client.h < 24 {
        return;
    }
    let size = 12;
    let rect = Rect::new(client.right() - size, client.bottom() - size, size, size);
    symptom7::fill(fb, rect, palette.window);
    symptom7::frame(fb, rect, palette.border);
    for step in 0..3 {
        let offset = 3 + step * 3;
        fb.fill_rect(
            rect.right() - 1 - offset,
            rect.bottom() - 2,
            offset,
            1,
            palette.border,
        );
        fb.fill_rect(
            rect.right() - 2,
            rect.bottom() - 1 - offset,
            1,
            offset,
            palette.border,
        );
    }
}

/// One window in the System 7 look: hard black shadow, 1px frame, striped
/// title bar, close/zoom boxes, white client area and a size box.
fn draw_system7_window(
    fb: &mut Framebuffer,
    window: &mut Window,
    palette: &Palette,
    focused: bool,
    pointer: Option<(i32, i32)>,
) {
    let rect = window.rect;
    let titlebar = window.titlebar_rect();

    // Hard, unblurred shadow offset by two pixels: draw it first, the opaque
    // white body then covers everything except the right/bottom edge.
    system7::fill(
        fb,
        Rect::new(
            rect.x + system7::SHADOW,
            rect.y + system7::SHADOW,
            rect.w,
            rect.h,
        ),
        system7::BLACK,
    );
    system7::fill(fb, rect, system7::WHITE);
    system7::striped_title(fb, titlebar, focused);

    // Title: centred between the two boxes, stripes cleared behind the glyphs.
    let close = system7::close_box_rect(titlebar);
    let zoom = system7::zoom_box_rect(titlebar);
    let left = close.right() + 6;
    let right = (zoom.x - 6).max(left);
    let title = window.app.title();
    let length = title.chars().count() as i32;
    let available = (right - left).max(0);
    let max_chars = (available / 8) as usize;
    if max_chars > 0 && titlebar.h >= 16 {
        let shown = (length as usize).min(max_chars);
        let text_w = shown as i32 * 8;
        let x = left + ((available - text_w) / 2).max(0);
        system7::fill(
            fb,
            Rect::new((x - 4).max(left), titlebar.y, text_w + 8, titlebar.h),
            system7::WHITE,
        );
        let mut cx = x;
        for ch in title.bytes().take(shown) {
            if cx + 8 > right {
                break;
            }
            fb.draw_char(cx, titlebar.y + (titlebar.h - 16) / 2, ch, system7::BLACK);
            cx += 8;
        }
    }

    let hovered = |r: Rect| pointer.is_some_and(|(px, py)| r.contains(px, py));
    system7::close_box(fb, close, hovered(close));
    system7::zoom_box(fb, zoom, hovered(zoom));

    // Client area: plain white, painted by the app, then a size box.
    let client = window.client_rect();
    if client.w > 0 && client.h > 0 {
        system7::fill(fb, client, system7::WHITE);
        window.app.draw(fb, client, palette);
        // Surface clients bring their own palette; the 1-bit look turns their
        // pixels into paper (white) and ink (black).
        if window.app.paints_own_palette() {
            threshold_to_1bit(fb, client);
        }
        draw_size_box(fb, client);
    }

    // The frame goes last so neither the app nor the stripes can cover it.
    system7::frame(fb, rect);
}

/// Map every pixel of `rect` to black or white by its perceived brightness.
///
/// Dark pixels become paper white, light pixels become ink black, so a client
/// painted with a dark theme still reads as a System 7 window. Used only for
/// [`App::paints_own_palette`] clients in the System 7 look.
fn threshold_to_1bit(fb: &mut Framebuffer, rect: Rect) {
    for y in rect.y..rect.bottom() {
        for x in rect.x..rect.right() {
            let Some(color) = fb.get_pixel(x, y) else {
                continue;
            };
            let luma = (color.r as u32 * 3 + color.g as u32 * 6 + color.b as u32) / 10;
            let _ = fb.set_pixel(
                x,
                y,
                if luma < 128 {
                    system7::WHITE
                } else {
                    system7::BLACK
                },
            );
        }
    }
}

/// Classic bottom-right size box (the visible target of the resize grip).
fn draw_size_box(fb: &mut Framebuffer, client: Rect) {
    if client.w < 24 || client.h < 24 {
        return;
    }
    let size = 12;
    let rect = Rect::new(client.right() - size, client.bottom() - size, size, size);
    system7::fill(fb, rect, system7::WHITE);
    system7::frame(fb, rect);
    for step in 0..3 {
        let offset = 3 + step * 3;
        fb.fill_rect(
            rect.right() - 1 - offset,
            rect.bottom() - 2,
            offset,
            1,
            system7::BLACK,
        );
        fb.fill_rect(
            rect.right() - 2,
            rect.bottom() - 1 - offset,
            1,
            offset,
            system7::BLACK,
        );
    }
}

/// Visible resize grip at the bottom-right corner plus the accent line of an
/// active resize edge. The pointer hit zone is larger (see [`RESIZE_GRIP`]).
fn draw_resize_grip(
    fb: &mut Framebuffer,
    rect: Rect,
    palette: &Palette,
    resizing: Option<ResizeEdge>,
) {
    if rect.w < 32 || rect.h < 32 {
        return;
    }
    // Three small L-shaped ticks along the corner.
    let grip = lerp_color(palette.window_bg(true), palette.text, 70);
    for step in 0..3 {
        let x = rect.right() - 10 + step * 3;
        let y = rect.bottom() - 10 + step * 3;
        fb.fill_rect(x, y, 3, 1, grip);
        fb.fill_rect(x, y, 1, 3, grip);
    }

    let Some(edge) = resizing else {
        return;
    };
    let accent = palette.accent;
    let content_top = (rect.y + METRICS.border + METRICS.titlebar_h).min(rect.bottom());
    if edge.horizontal() {
        let height = (rect.bottom() - 2 - content_top).max(0);
        if height > 0 {
            fb.fill_rect(rect.right() - 2, content_top, 2, height, accent);
        }
    }
    if edge.vertical() {
        fb.fill_rect(
            rect.x + 2,
            rect.bottom() - 2,
            (rect.w - 4).max(0),
            2,
            accent,
        );
    }
}

/// Title text of a window: centred in the free space, left aligned with an
/// ellipsis when it does not fit.
fn draw_window_title(
    canvas: &mut Canvas,
    titlebar: Rect,
    first_button: Rect,
    title: &str,
    palette: &Palette,
    focused: bool,
) {
    let left = 10;
    let right = (first_button.x - 8 - titlebar.x).max(0);
    let available = (right - left).max(0);
    if available < 8 {
        return;
    }
    let max_chars = (available / 8) as usize;
    let length = title.chars().count();
    let shown = length.min(max_chars);
    let width = shown as i32 * 8;
    let x = if length <= max_chars {
        left + ((available - width) / 2).max(0)
    } else {
        left
    };
    draw_title_clipped(
        canvas,
        x,
        (titlebar.h - 16) / 2,
        title,
        palette.title_text(focused),
        shown,
    );
}

/// One round title bar button with a drawn Material-style glyph.
///
/// Buttons that do not fit inside the title bar are skipped entirely, so a
/// degenerate (very narrow) window can never paint over its neighbours.
fn draw_title_button(
    fb: &mut Framebuffer,
    titlebar: Rect,
    button: Rect,
    glyph: TitleGlyph,
    hovered: bool,
    palette: &Palette,
) {
    if button.w <= 0 || button.h <= 0 {
        return;
    }
    if !titlebar.contains(button.x, button.y)
        || !titlebar.contains(button.right() - 1, button.bottom() - 1)
    {
        return;
    }
    let close = matches!(glyph, TitleGlyph::Close);
    let radius = (button.w.min(button.h) / 2).saturating_sub(1).max(1);
    let cx = button.x + button.w / 2;
    let cy = button.y + button.h / 2;
    fill_circle(fb, cx, cy, radius, palette.title_button_bg(hovered, close));

    let fg = palette.title_button_glyph(hovered, close);
    match glyph {
        TitleGlyph::Minimize => {
            fb.fill_rect(cx - 3, cy, 7, 2, fg);
        }
        TitleGlyph::Maximize => {
            fb.fill_rect(cx - 3, cy - 3, 7, 1, fg);
            fb.fill_rect(cx - 3, cy + 3, 7, 1, fg);
            fb.fill_rect(cx - 3, cy - 3, 1, 7, fg);
            fb.fill_rect(cx + 3, cy - 3, 1, 7, fg);
        }
        TitleGlyph::Restore => {
            // Back square (top left) and front square (bottom right).
            fb.fill_rect(cx - 4, cy - 4, 5, 1, fg);
            fb.fill_rect(cx - 4, cy - 4, 1, 5, fg);
            fb.fill_rect(cx - 1, cy - 1, 6, 1, fg);
            fb.fill_rect(cx - 1, cy + 4, 6, 1, fg);
            fb.fill_rect(cx - 1, cy - 1, 1, 6, fg);
            fb.fill_rect(cx + 4, cy - 1, 1, 6, fg);
        }
        TitleGlyph::Close => {
            for i in -3..=3i32 {
                let _ = fb.set_pixel(cx + i, cy + i, fg);
                let _ = fb.set_pixel(cx + i, cy - i, fg);
            }
        }
    }
}

/// Taskbar: gradient body, start pill, window buttons, clock and the
/// `[F1] Hilfe` pill.
#[allow(clippy::too_many_arguments)]
#[allow(clippy::too_many_arguments)]
fn draw_taskbar(
    fb: &mut Framebuffer,
    layout: &TaskbarLayout,
    palette: &Palette,
    focused: Option<WindowId>,
    windows: &[Window],
    clock: &str,
    date: &str,
    pointer: Option<(i32, i32)>,
    start_menu_open: bool,
    button_radius: i32,
) {
    let bar = layout.bar;
    if bar.w <= 0 || bar.h <= 0 {
        return;
    }
    if palette.symptom7 {
        draw_symptom7_menu_bar(fb, layout, palette, clock, date, pointer, start_menu_open);
        return;
    }
    if palette.system7 {
        draw_system7_menu_bar(fb, layout, clock, date, pointer, start_menu_open);
        return;
    }

    // Vertical gradient plus the thin accent edge on top.
    for row in 0..bar.h {
        fb.fill_rect(
            bar.x,
            bar.y + row,
            bar.w,
            1,
            palette.taskbar_row(row, bar.h),
        );
    }
    fb.fill_rect(bar.x, bar.y, bar.w, 1, palette.taskbar_edge());

    let text_y = bar.y + (bar.h - 16) / 2;

    // The `rkos` start button: a pill that lights up while the menu is open or
    // the pointer hovers it.
    let start = layout.start_button_rect();
    let start_hovered = pointer.is_some_and(|(px, py)| start.contains(px, py));
    let start_active = start_menu_open || start_hovered;
    let start_pill = Rect::new(
        start.x + 2,
        bar.y + 3,
        (start.w - 4).max(0),
        (bar.h - 6).max(0),
    );
    if start_pill.w > 0 && start_pill.h > 0 {
        fill_round(
            fb,
            start_pill,
            (start_pill.h / 2).max(2),
            palette.start_button_bg(start_active),
        );
        logo::blit(
            fb,
            start_pill.x + 5,
            start_pill.y + (start_pill.h - LOGO_SMALL_SIZE as i32) / 2,
            LOGO_SMALL_SIZE,
            &LOGO_SMALL,
        );
        fb.draw_text(
            start_pill.x + 8 + LOGO_SMALL_SIZE as i32,
            text_y,
            TASKBAR_LABEL,
            if start_active {
                palette.text
            } else {
                palette.accent
            },
        );
    }

    // One rounded button per window, with an accent underline when focused.
    for (index, window) in windows.iter().enumerate() {
        let Some(button) = layout.button_rect(index) else {
            break;
        };
        if button.w <= 0 || button.h <= 0 {
            continue;
        }
        let is_focused = Some(window.id) == focused;
        let hovered = pointer.is_some_and(|(px, py)| button.contains(px, py));
        // 1px contour plus the rounded body.
        fill_round(
            fb,
            button,
            button_radius,
            palette.taskbar_button_border(is_focused, hovered),
        );
        fill_round(
            fb,
            button.inset(1),
            (button_radius - 1).max(1),
            palette.taskbar_button_bg_hovered(is_focused, hovered),
        );
        let mut canvas = Canvas::new(fb, button);
        let max_chars = ((button.w - 12) / 8).max(0) as usize;
        draw_title_clipped(
            &mut canvas,
            6,
            (button.h - 16) / 2,
            window.app.title(),
            palette.taskbar_button_text(is_focused, window.minimized),
            max_chars,
        );
        if is_focused {
            fb.fill_rect(
                button.x + 8,
                button.bottom() - 2,
                (button.w - 16).max(0),
                2,
                palette.taskbar_underline(),
            );
        }
    }

    // Clock, right of the window buttons.
    if layout.clock.w > 0 && !clock.is_empty() {
        let mut canvas = Canvas::new(fb, layout.clock);
        let max_chars = (layout.clock.w / 8).max(0) as usize;
        draw_ascii(
            &mut canvas,
            0,
            (layout.clock.h - 16) / 2,
            clock,
            palette.text_dim,
            max_chars,
        );
    }

    // `[F1] Hilfe` as a pill button on the far right.
    if layout.help.w >= 8 * 4 {
        let hovered = pointer.is_some_and(|(px, py)| layout.help.contains(px, py));
        let pill = Rect::new(
            layout.help.x + 2,
            bar.y + 3,
            (layout.help.w - 4).max(0),
            (bar.h - 6).max(0),
        );
        if pill.w > 0 && pill.h > 0 {
            let radius = (pill.h / 2).max(2);
            fill_round(fb, pill, radius, palette.pill_border(hovered));
            fill_round(
                fb,
                pill.inset(1),
                (radius - 1).max(1),
                palette.pill_bg(hovered),
            );
            let mut canvas = Canvas::new(fb, pill);
            let y = (pill.h - 16) / 2;
            let (keys, hint) = TASKBAR_HELP.split_at(4);
            canvas.text(4, y, keys, palette.accent);
            canvas.text(
                4 + 4 * 8,
                y,
                hint,
                if hovered {
                    palette.text
                } else {
                    palette.text_dim
                },
            );
        }
    }
}

/// The Symptom 7 top menu bar: `#efe8ef` strip, black text, placeholders and
/// date/clock, closed by a 1 px black rule.
fn draw_symptom7_menu_bar(
    fb: &mut Framebuffer,
    layout: &TaskbarLayout,
    palette: &Palette,
    clock: &str,
    date: &str,
    pointer: Option<(i32, i32)>,
    start_menu_open: bool,
) {
    let bar = layout.bar;
    symptom7::fill(fb, bar, palette.taskbar);
    let text_y = bar.y + (bar.h - 16) / 2;

    let start = layout.start_button_rect();
    let hovered = pointer.is_some_and(|(px, py)| start.contains(px, py));
    if start_menu_open || hovered {
        symptom7::fill(fb, start, palette.accent);
    }
    let fg = if start_menu_open || hovered {
        palette.window
    } else {
        palette.text
    };
    draw_text_at(fb, layout.label.x, text_y, "rkos", fg, 4);

    let mut x = layout.label.right() + 6;
    for label in ["File", "Edit", "Special"] {
        fb.fill_rect(x, bar.y + 4, 1, bar.h - 8, palette.border);
        x += 8;
        draw_text_at(fb, x, text_y, label, palette.text, label.len());
        x += label.len() as i32 * 8 + 10;
    }

    let text = if date.is_empty() {
        String::from(clock)
    } else if clock.is_empty() {
        String::from(date)
    } else {
        alloc::format!("{date}  {clock}")
    };
    let w = text.chars().count() as i32 * 8;
    let x = (bar.right() - 10 - w).max(layout.label.right() + 8);
    draw_text_at(fb, x, text_y, &text, palette.text, text.chars().count());

    // Schlichte Leiste mit 1 px Rahmen: the bar ends with a hard black rule.
    fb.fill_rect(bar.x, bar.bottom() - 1, bar.w, 1, palette.border);
}

/// The System 7 top menu bar: white strip, `rkos` menu title, the File/Edit/
/// Special placeholders with separators and the date/clock on the right.
fn draw_system7_menu_bar(
    fb: &mut Framebuffer,
    layout: &TaskbarLayout,
    clock: &str,
    date: &str,
    pointer: Option<(i32, i32)>,
    start_menu_open: bool,
) {
    let bar = layout.bar;
    system7::fill(fb, bar, system7::WHITE);
    let text_y = bar.y + (bar.h - 16) / 2;

    // The `rkos` menu title, inverted while the start menu is open.
    let start = layout.start_button_rect();
    let hovered = pointer.is_some_and(|(px, py)| start.contains(px, py));
    if start_menu_open || hovered {
        system7::fill(fb, start, system7::BLACK);
    }
    let fg = if start_menu_open || hovered {
        system7::WHITE
    } else {
        system7::BLACK
    };
    draw_text_at(fb, layout.label.x, text_y, "rkos", fg, 4);

    // File/Edit/Special are placeholders; the separators make the menu titles
    // read as individual items, like the real menu bar.
    let mut x = layout.label.right() + 6;
    for label in ["File", "Edit", "Special"] {
        fb.fill_rect(x, bar.y + 4, 1, bar.h - 8, system7::BLACK);
        x += 8;
        draw_text_at(fb, x, text_y, label, system7::BLACK, label.len());
        x += label.len() as i32 * 8 + 10;
    }

    // Date and clock, right aligned.
    let text = if date.is_empty() {
        String::from(clock)
    } else if clock.is_empty() {
        String::from(date)
    } else {
        alloc::format!("{date}  {clock}")
    };
    let w = text.chars().count() as i32 * 8;
    let x = (bar.right() - 10 - w).max(layout.label.right() + 8);
    draw_text_at(fb, x, text_y, &text, system7::BLACK, text.chars().count());

    // The menu bar ends with a hard 1px rule.
    fb.fill_rect(bar.x, bar.bottom() - 1, bar.w, 1, system7::BLACK);
}

/// Draw `text` with at most `max_chars` 8x16 glyphs, never past the framebuffer.
fn draw_text_at(fb: &mut Framebuffer, x: i32, y: i32, text: &str, color: Color, max_chars: usize) {
    let mut cx = x;
    for ch in text.bytes().take(max_chars) {
        if cx + 8 > fb.width() as i32 {
            break;
        }
        fb.draw_char(cx, y, ch, color);
        cx += 8;
    }
}

/// ASCII icon prefix for a start menu entry.
fn launcher_icon(id: u8) -> &'static str {
    match id {
        1 => ">_",
        2 => "i",
        3 => "/",
        4 => "GB",
        5 => "=",
        6 => "~",
        _ => "*",
    }
}

/// Start menu panel: rounded surface, header, icon tiles and separators.
///
/// `fade` is `0..=3`: `3` draws the panel fully opaque, lower values blend it
/// towards the desktop for the short fade-in animation.
#[allow(clippy::too_many_arguments)]
fn draw_start_menu(
    fb: &mut Framebuffer,
    palette: &Palette,
    menu: Rect,
    entries: &[Launcher],
    selected: usize,
    hovered: Option<usize>,
    fade: u8,
    panel_radius: i32,
    header_height: i32,
) {
    if menu.w <= 0 || menu.h <= 0 {
        return;
    }
    if palette.symptom7 {
        draw_symptom7_start_menu(
            fb,
            palette,
            menu,
            entries,
            selected,
            hovered,
            header_height,
        );
        return;
    }
    if palette.system7 {
        draw_system7_start_menu(fb, menu, entries, selected, hovered, header_height);
        return;
    }
    let fade = fade.min(3);
    // Gentle fade-in: even the first frame keeps the panel clearly visible, so
    // a backend that never calls `pointer_tick` still shows an open menu.
    let blend_step: u8 = match fade {
        0 => 60,
        1 => 35,
        2 => 15,
        _ => 0,
    };
    let blend = |color: Color| -> Color {
        if blend_step == 0 {
            color
        } else {
            lerp_color(color, palette.desktop, blend_step)
        }
    };

    // Soft three-layer elevation, like a Material popup.
    for layer in 0..3 {
        let grow = 2 * layer;
        let drop = 3 + 2 * layer;
        let shade = lerp_color(palette.shadow, palette.desktop, ((2 - layer) as u8) * 70);
        fill_round(
            fb,
            Rect::new(
                menu.x - grow,
                menu.y - grow + drop,
                menu.w + 2 * grow,
                menu.h + 2 * grow,
            ),
            panel_radius + grow,
            shade,
        );
    }

    // 1px accent contour and the panel surface.
    fill_round(fb, menu, panel_radius, blend(palette.frame(true)));
    let body = menu.inset(1);
    fill_round(
        fb,
        body,
        (panel_radius - 1).max(0),
        blend(palette.panel_bg()),
    );

    // Header: the "rkos" wordmark on a lifted strip (hidden on short screens).
    let header = Rect::new(body.x, body.y, body.w, header_height.min(body.h));
    if header.h > 0 {
        let header_color = blend(palette.panel_header());
        fill_shaped(
            fb,
            header,
            (panel_radius - 1).max(0),
            0,
            header_color,
            header_color,
        );
        {
            logo::blit(
                fb,
                header.x + 9,
                header.y + (header.h - LOGO_SMALL_SIZE as i32) / 2,
                LOGO_SMALL_SIZE,
                &LOGO_SMALL,
            );
            let mut canvas = Canvas::new(fb, header);
            canvas.text(
                9 + LOGO_SMALL_SIZE as i32 + 6,
                (header.h - 16) / 2,
                "rkos",
                blend(palette.text),
            );
        }
        let dot = header.y + (header.h - 4) / 2;
        fb.fill_rect(header.right() - 14, dot, 4, 4, blend(palette.secondary));
        fb.fill_rect(
            header.x,
            header.bottom() - 1,
            header.w,
            1,
            blend(palette.menu_separator()),
        );
    }

    if entries.is_empty() {
        let mut canvas = Canvas::new(fb, body);
        canvas.text(
            14,
            header_height + 10,
            "(keine Apps)",
            blend(palette.text_dim),
        );
        return;
    }

    for (index, entry) in entries.iter().enumerate() {
        let row = entry.rect;
        if row.w <= 0 || row.h <= 0 {
            continue;
        }
        // Keyboard selection and pointer hover share one highlight.
        let active = index == selected || Some(index) == hovered;
        if active {
            fill_round(fb, row, 8, blend(palette.menu_row(true)));
        }

        // 16x16 icon tile with a short ASCII glyph.
        let tile = Rect::new(row.x + 8, row.y + (row.h - 16) / 2, 16, 16);
        fill_round(fb, tile, 4, blend(palette.menu_icon_bg(active)));
        {
            let mut tile_canvas = Canvas::new(fb, tile);
            let icon = launcher_icon(entry.id);
            let glyph_w = (icon.chars().count() as i32 * 8).min(16);
            draw_ascii(
                &mut tile_canvas,
                ((16 - glyph_w) / 2).max(0),
                0,
                icon,
                blend(palette.menu_icon_glyph(active)),
                2,
            );
        }

        let mut canvas = Canvas::new(fb, row);
        canvas.text(
            tile.right() - row.x + 10,
            (row.h - 16) / 2,
            entry.label.as_str(),
            blend(palette.menu_row_text(active)),
        );
        if index + 1 < entries.len() {
            fb.fill_rect(
                row.x + 8,
                row.bottom() - 1,
                (row.w - 16).max(0),
                1,
                blend(palette.menu_separator()),
            );
        }
    }
}

/// Symptom 7 start menu: flat `#efe8ef` panel, 1 px black frame, striped
/// header, 1 px row separators and the classic black/white selection.
fn draw_symptom7_start_menu(
    fb: &mut Framebuffer,
    palette: &Palette,
    menu: Rect,
    entries: &[Launcher],
    selected: usize,
    hovered: Option<usize>,
    header_height: i32,
) {
    symptom7::fill(fb, menu, palette.menu);
    symptom7::frame(fb, menu, palette.border);

    let inner = menu.inset(1);
    if header_height > 0 && inner.h >= header_height {
        let header = Rect::new(inner.x, inner.y, inner.w, header_height);
        symptom7::titlebar(fb, header, palette, true);
        let text_w = 4 * 8;
        let label = Rect::new(header.x + 10, header.y + 1, text_w + 8, (header.h - 2).max(0));
        symptom7::fill(fb, label, palette.titlebar_bg(true));
        draw_text_at(
            fb,
            label.x + 4,
            label.y + (label.h - 16) / 2,
            "rkos",
            palette.text,
            4,
        );
        fb.fill_rect(inner.x, header.bottom() - 1, inner.w, 1, palette.border);
    }

    if entries.is_empty() {
        let y = inner.y + header_height + 10;
        draw_text_at(fb, inner.x + 12, y, "(keine Apps)", palette.text, 12);
        return;
    }

    for (index, entry) in entries.iter().enumerate() {
        let row = entry.rect;
        if row.w <= 0 || row.h <= 0 {
            continue;
        }
        let active = index == selected || Some(index) == hovered;
        let fg = if active {
            symptom7::fill(fb, row, palette.accent);
            palette.window
        } else {
            palette.text
        };
        draw_text_at(
            fb,
            row.x + 8,
            row.y + (row.h - 16) / 2,
            launcher_icon(entry.id),
            fg,
            2,
        );
        draw_text_at(
            fb,
            row.x + 32,
            row.y + (row.h - 16) / 2,
            entry.label.as_str(),
            fg,
            ((row.w - 36) / 8).max(0) as usize,
        );
        if !active && index + 1 < entries.len() {
            fb.fill_rect(
                row.x + 8,
                row.bottom() - 1,
                (row.w - 16).max(0),
                1,
                palette.border,
            );
        }
    }
}

/// System 7 start menu: white panel, 1px black frame, striped header and
/// inverted (black on white -> white on black) selection.
fn draw_system7_start_menu(
    fb: &mut Framebuffer,
    menu: Rect,
    entries: &[Launcher],
    selected: usize,
    hovered: Option<usize>,
    header_height: i32,
) {
    system7::fill(
        fb,
        Rect::new(
            menu.x + system7::SHADOW,
            menu.y + system7::SHADOW,
            menu.w,
            menu.h,
        ),
        system7::BLACK,
    );
    system7::fill(fb, menu, system7::WHITE);
    system7::frame(fb, menu);

    let inner = menu.inset(1);
    if header_height > 0 && inner.h >= header_height {
        let header = Rect::new(inner.x, inner.y, inner.w, header_height);
        system7::striped_title(fb, header, true);
        let text_w = 4 * 8;
        let label = Rect::new(header.x + 10, header.y, text_w + 8, header.h);
        system7::fill(fb, label, system7::WHITE);
        draw_text_at(
            fb,
            label.x + 4,
            label.y + (label.h - 16) / 2,
            "rkos",
            system7::BLACK,
            4,
        );
        fb.fill_rect(inner.x, header.bottom() - 1, inner.w, 1, system7::BLACK);
    }

    if entries.is_empty() {
        let y = inner.y + header_height + 10;
        draw_text_at(fb, inner.x + 12, y, "(keine Apps)", system7::BLACK, 12);
        return;
    }

    for (index, entry) in entries.iter().enumerate() {
        let row = entry.rect;
        if row.w <= 0 || row.h <= 0 {
            continue;
        }
        let active = index == selected || Some(index) == hovered;
        let fg = if active {
            system7::fill(fb, row, system7::BLACK);
            system7::WHITE
        } else {
            system7::BLACK
        };
        // Small glyph column, then the label.
        draw_text_at(
            fb,
            row.x + 8,
            row.y + (row.h - 16) / 2,
            launcher_icon(entry.id),
            fg,
            2,
        );
        draw_text_at(
            fb,
            row.x + 32,
            row.y + (row.h - 16) / 2,
            entry.label.as_str(),
            fg,
            ((row.w - 36) / 8).max(0) as usize,
        );
    }
}

/// Help overlay in the Symptom 7 look: flat off-white dialog, 1 px frame,
/// striped title strip and an OK button. No shadow.
fn draw_symptom7_help(fb: &mut Framebuffer, palette: &Palette, screen_w: i32, screen_h: i32) {
    let margin = 12;
    let w = HELP_W.min(screen_w - 2 * margin).max(160);
    let h = 460.min(screen_h - 2 * margin).max(140);
    let x = ((screen_w - w) / 2).max(0);
    let y = ((screen_h - h) / 2).max(0);
    let panel = Rect::new(x, y, w, h);
    symptom7::fill(fb, panel, palette.menu);
    symptom7::frame(fb, panel, palette.border);

    let inner = panel.inset(4);
    let title = Rect::new(inner.x, inner.y, inner.w, 20.min(inner.h));
    if title.h > 0 {
        symptom7::titlebar(fb, title, palette, true);
        let text_w = 5 * 8;
        let label = Rect::new(
            (title.x + (title.w - text_w) / 2 - 4).max(title.x),
            title.y + 1,
            text_w + 8,
            (title.h - 2).max(0),
        );
        symptom7::fill(fb, label, palette.titlebar_bg(true));
        draw_text_at(
            fb,
            label.x + 4,
            label.y + (label.h - 16) / 2,
            "Hilfe",
            palette.text,
            5,
        );
        fb.fill_rect(inner.x, title.bottom(), inner.w, 1, palette.border);
    }

    let text_w = ((inner.w - 24) / 8).max(0) as usize;
    let mut line_y = title.bottom() + 6;
    for line in HELP_LINES {
        if line_y + 16 > panel.bottom() - 40 {
            break;
        }
        if line.is_empty() {
            line_y += 6;
            continue;
        }
        draw_text_at(fb, inner.x + 12, line_y, line, palette.text, text_w);
        line_y += 16;
    }

    let ok = Rect::new(
        panel.right() - 12 - 72,
        panel.bottom() - 12 - symptom7::BUTTON_H,
        72,
        symptom7::BUTTON_H,
    );
    symptom7::button(fb, ok, "OK", false, true, palette);
}

/// Help overlay in the System 7 look: a double-line dialog with an OK button.
fn draw_system7_help(fb: &mut Framebuffer, screen_w: i32, screen_h: i32) {
    let margin = 12;
    let w = HELP_W.min(screen_w - 2 * margin).max(160);
    let h = 460.min(screen_h - 2 * margin).max(140);
    let x = ((screen_w - w) / 2).max(0);
    let y = ((screen_h - h) / 2).max(0);
    let panel = Rect::new(x, y, w, h);
    system7::fill(
        fb,
        Rect::new(
            panel.x + system7::SHADOW,
            panel.y + system7::SHADOW,
            panel.w,
            panel.h,
        ),
        system7::BLACK,
    );
    system7::fill(fb, panel, system7::WHITE);
    system7::double_frame(fb, panel);

    let inner = panel.inset(4);
    let title = Rect::new(inner.x, inner.y, inner.w, 20.min(inner.h));
    if title.h > 0 {
        system7::striped_title(fb, title, true);
        let text_w = 5 * 8;
        let label = Rect::new(
            title.x + (title.w - text_w) / 2 - 4,
            title.y,
            text_w + 8,
            title.h,
        );
        system7::fill(fb, label, system7::WHITE);
        draw_text_at(
            fb,
            label.x + 4,
            label.y + (label.h - 16) / 2,
            "Hilfe",
            system7::BLACK,
            5,
        );
        fb.fill_rect(inner.x, title.bottom(), inner.w, 1, system7::BLACK);
    }

    let text_w = ((inner.w - 24) / 8).max(0) as usize;
    let mut line_y = title.bottom() + 6;
    for line in HELP_LINES {
        if line_y + 16 > panel.bottom() - 40 {
            break;
        }
        if line.is_empty() {
            line_y += 6;
            continue;
        }
        draw_text_at(fb, inner.x + 12, line_y, line, system7::BLACK, text_w);
        line_y += 16;
    }

    let ok = Rect::new(
        panel.right() - 12 - 72,
        panel.bottom() - 12 - system7::BUTTON_H,
        72,
        system7::BUTTON_H,
    );
    system7::button(fb, ok, "OK", false, true);
}

/// Dialog in the Symptom 7 look: flat off-white panel, 1 px black frame,
/// striped title strip and rectangular OK/Cancel buttons. No shadow.
fn draw_symptom7_dialog(
    fb: &mut Framebuffer,
    palette: &Palette,
    rect: Rect,
    dialog: &Dialog,
    pressed: Option<bool>,
) {
    symptom7::fill(fb, rect, palette.menu);
    symptom7::frame(fb, rect, palette.border);

    let inner = rect.inset(3);
    let title_h = 20.min(inner.h);
    let title_rect = Rect::new(inner.x, inner.y, inner.w, title_h);
    if title_rect.h > 0 {
        symptom7::titlebar(fb, title_rect, palette, true);
        let text_w = dialog.title.chars().count() as i32 * 8;
        let label = Rect::new(
            (title_rect.x + (title_rect.w - text_w) / 2 - 4).max(title_rect.x),
            title_rect.y + 1,
            text_w + 8,
            (title_rect.h - 2).max(0),
        );
        symptom7::fill(fb, label, palette.titlebar_bg(true));
        let mut x = label.x + 4;
        let y = label.y + (label.h - 16) / 2;
        for ch in dialog.title.bytes() {
            if x + 8 > label.right() {
                break;
            }
            fb.draw_char(x, y, ch, palette.text);
            x += 8;
        }
        fb.fill_rect(inner.x, title_rect.bottom(), inner.w, 1, palette.border);
    }

    let body = Rect::new(
        inner.x,
        title_rect.bottom() + 1,
        inner.w,
        (inner.h - title_h - 1).max(0),
    );
    let mut y = body.y + 8;
    for line in dialog.message.lines() {
        if y + 16 > body.bottom() {
            break;
        }
        let mut x = body.x + 12;
        for ch in line.bytes() {
            if x + 8 > body.right() - 8 {
                break;
            }
            fb.draw_char(x, y, ch, palette.text);
            x += 8;
        }
        y += 18;
    }

    if let Some((ok, cancel)) = system7::dialog_button_rects(rect, &dialog.ok) {
        symptom7::button(fb, ok, &dialog.ok, pressed == Some(true), true, palette);
        symptom7::button(
            fb,
            cancel,
            &dialog.cancel,
            pressed == Some(false),
            false,
            palette,
        );
    }
}

/// Draw the open dialog: System 7 double-line style or palette panel.
fn draw_dialog_overlay(
    fb: &mut Framebuffer,
    palette: &Palette,
    rect: Rect,
    dialog: &Dialog,
    pointer: Option<(i32, i32)>,
    pointer_down: bool,
) {
    let pressed = if pointer_down {
        system7::dialog_button_rects(rect, &dialog.ok).and_then(|(ok, cancel)| {
            let (px, py) = pointer?;
            if ok.contains(px, py) {
                Some(true)
            } else if cancel.contains(px, py) {
                Some(false)
            } else {
                None
            }
        })
    } else {
        None
    };
    if palette.symptom7 {
        draw_symptom7_dialog(fb, palette, rect, dialog, pressed);
        return;
    }
    if palette.system7 {
        system7::dialog(
            fb,
            rect,
            &dialog.title,
            &dialog.message,
            &dialog.ok,
            &dialog.cancel,
            pressed,
        );
        return;
    }

    // Palette-coloured variant for the Material themes.
    let radius = 10.min(rect.w / 2).min(rect.h / 2);
    for layer in 0..3 {
        let grow = 2 * layer;
        let drop = 3 + 2 * layer;
        let shade = lerp_color(palette.shadow, palette.desktop, ((2 - layer) as u8) * 70);
        fill_round(
            fb,
            Rect::new(
                rect.x - grow,
                rect.y - grow + drop,
                rect.w + 2 * grow,
                rect.h + 2 * grow,
            ),
            radius + grow,
            shade,
        );
    }
    fill_round(fb, rect, radius, palette.frame(true));
    fill_round(fb, rect.inset(1), (radius - 1).max(0), palette.panel_bg());
    let header = Rect::new(rect.x + 1, rect.y + 1, rect.w - 2, 32.min(rect.h - 2));
    if header.h > 0 {
        let color = palette.panel_header();
        fill_shaped(fb, header, (radius - 1).max(0), 0, color, color);
        {
            let mut canvas = Canvas::new(fb, header);
            canvas.text(12, 8, &dialog.title, palette.text);
        }
    }
    let mut y = header.bottom() + 8;
    for line in dialog.message.lines() {
        if y + 16 > rect.bottom() - 40 {
            break;
        }
        let mut canvas = Canvas::new(fb, rect);
        canvas.text(14, y, line, palette.text);
        y += 18;
    }
    if let Some((ok, cancel)) = system7::dialog_button_rects(rect, &dialog.ok) {
        draw_palette_button(fb, palette, ok, &dialog.ok, pressed == Some(true), true);
        draw_palette_button(
            fb,
            palette,
            cancel,
            &dialog.cancel,
            pressed == Some(false),
            false,
        );
    }
}

/// Small palette-coloured button (Material themes only).
fn draw_palette_button(
    fb: &mut Framebuffer,
    palette: &Palette,
    rect: Rect,
    label: &str,
    pressed: bool,
    default: bool,
) {
    let radius = 6.min(rect.h / 2);
    let bg = if pressed {
        palette.accent
    } else if default {
        palette.menu_row(true)
    } else {
        palette.menu
    };
    fill_round(fb, rect, radius, palette.frame(default));
    fill_round(fb, rect.inset(1), (radius - 1).max(0), bg);
    let fg = if pressed {
        palette.text
    } else {
        palette.title_text(true)
    };
    let text_w = label.chars().count() as i32 * 8;
    let mut x = rect.x + ((rect.w - text_w) / 2).max(4);
    let y = rect.y + (rect.h - 16) / 2;
    for ch in label.bytes() {
        if x + 8 > rect.right() - 1 {
            break;
        }
        fb.draw_char(x, y, ch, fg);
        x += 8;
    }
}

/// Help overlay: rounded panel, centred, listing the keyboard bindings.
fn draw_help(
    fb: &mut Framebuffer,
    palette: &Palette,
    screen_w: i32,
    screen_h: i32,
    panel_radius: i32,
) {
    if palette.symptom7 {
        draw_symptom7_help(fb, palette, screen_w, screen_h);
        return;
    }
    if palette.system7 {
        draw_system7_help(fb, screen_w, screen_h);
        return;
    }
    let margin = 12;
    let w = HELP_W.min(screen_w - 2 * margin).max(120);
    let h = HELP_H.min(screen_h - 2 * margin).max(100);
    let x = ((screen_w - w) / 2).max(0);
    let y = ((screen_h - h) / 2).max(0);
    let panel = Rect::new(x, y, w, h);

    // Elevation.
    for layer in 0..3 {
        let grow = 3 * layer;
        let drop = 4 + 3 * layer;
        let shade = lerp_color(palette.shadow, palette.desktop, ((2 - layer) as u8) * 70);
        fill_round(
            fb,
            Rect::new(
                panel.x - grow,
                panel.y - grow + drop,
                panel.w + 2 * grow,
                panel.h + 2 * grow,
            ),
            panel_radius + grow,
            shade,
        );
    }

    fill_round(fb, panel, panel_radius, palette.frame(true));
    let body = panel.inset(1);
    fill_round(fb, body, (panel_radius - 1).max(0), palette.panel_bg());

    let header = Rect::new(body.x, body.y, body.w, 30.min(body.h));
    if header.h > 0 {
        let header_color = palette.panel_header();
        fill_shaped(
            fb,
            header,
            (panel_radius - 1).max(0),
            0,
            header_color,
            header_color,
        );
        fb.fill_rect(
            header.x,
            header.bottom() - 1,
            header.w,
            1,
            palette.menu_separator(),
        );
    }

    let mut canvas = Canvas::new(fb, body);
    canvas.text(12, 7, "Hilfe", palette.text);
    let hint = "[Esc] schliessen";
    let hint_x = (canvas.width() - 12 - hint.len() as i32 * 8).max(12);
    canvas.text(hint_x, 7, hint, palette.text_dim);

    let mut line_y = header.h + 8;
    for line in HELP_LINES {
        if line.is_empty() {
            line_y += 6;
            continue;
        }
        let color = if line.starts_with(' ') {
            palette.text
        } else {
            palette.accent
        };
        canvas.text(12, line_y, line, color);
        line_y += 18;
    }
}

/// Keyboard cheat sheet shown in the help overlay (ASCII only).
///
/// Public so host tests can assert the documented shortcuts.
pub fn help_lines() -> &'static [&'static str] {
    HELP_LINES
}

const HELP_LINES: &[&str] = &[
    "Fenster",
    " Tab          naechstes Fenster",
    " F1           Hilfe ein-/ausblenden",
    " F12 / rkos   Startmenue ein/aus",
    " F5           DE neu starten",
    " F9           FPS/Profiler ein/aus",
    " Strg+R       DE neu starten (Alias)",
    " F2/F3/F4    Apps oeffnen (Kernel)",
    " F6           GameBoy (Kernel)",
    " F7/F8        Shader wechseln",
    " Esc          Hilfe schliessen",
    " Strg+D       Fenster schliessen",
    "",
    "Apps",
    " Strg+C       Terminal: Abbruch",
    " Strg+L       Terminal: Bildschirm leeren",
    "",
    "Maus",
    " Klick        Fenster fokussieren",
    " Titel ziehen verschiebt das Fenster",
    " Doppelklick  maximieren / wiederherstellen",
    " < > x        min / max / schliessen",
];

// ---------------------------------------------------------------------------
// Text helpers
// ---------------------------------------------------------------------------

/// Draw `text` inside `canvas`, clipping it to `max_chars` glyph cells and
/// replacing anything outside printable ASCII with `?`.
fn draw_ascii(
    canvas: &mut Canvas,
    x: i32,
    y: i32,
    text: &str,
    color: Color,
    max_chars: usize,
) -> i32 {
    if max_chars == 0 {
        return x;
    }
    if text.is_ascii() {
        let end = text.len().min(max_chars);
        canvas.text(x, y, &text[..end], color);
        return x + 8 * end as i32;
    }
    let mut end = x;
    for (index, ch) in text.chars().take(max_chars).enumerate() {
        let cx = x + 8 * index as i32;
        let byte = if ch.is_ascii() && !ch.is_ascii_control() {
            ch as u8
        } else {
            b'?'
        };
        let buffer = [byte];
        let glyph = core::str::from_utf8(&buffer).unwrap_or("?");
        canvas.text(cx, y, glyph, color);
        end = cx + 8;
    }
    end
}

/// Draw a window/button title, shortened with `...` when it does not fit.
fn draw_title_clipped(
    canvas: &mut Canvas,
    x: i32,
    y: i32,
    text: &str,
    color: Color,
    max_chars: usize,
) {
    if max_chars == 0 {
        return;
    }
    let length = text.chars().count();
    if length <= max_chars {
        draw_ascii(canvas, x, y, text, color, max_chars);
        return;
    }
    let keep = max_chars.saturating_sub(3);
    let end = text
        .char_indices()
        .nth(keep)
        .map(|(index, _)| index)
        .unwrap_or(text.len());
    draw_ascii(canvas, x, y, &text[..end], color, keep);
    draw_ascii(canvas, x + 8 * keep as i32, y, "...", color, 3);
}
