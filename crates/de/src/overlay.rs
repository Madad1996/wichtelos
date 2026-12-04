//! In-desktop FPS/profiler overlay, MangoHud style.
//!
//! The overlay is pure presentation + fixed-size statistics: no allocation,
//! no syscalls, no clock. The process owner (`crates/de-bin`) feeds it with
//! timestamps around `render_present`, the compositor's presented bytes/dirty
//! area, the heap counters and the surface-server frame counters; the window
//! manager only toggles and draws it (F9).
//!
//! Everything lives in fixed arrays: the frame-time ring ([`FRAME_SLOTS`]),
//! the sparkline history and the per-client rows ([`MAX_CLIENTS`]). Drawing
//! uses only stack buffers, so the `no_alloc` audit stays green while the
//! panel is visible.

use rkos_gfx::{Color, Framebuffer};

use crate::theme::Palette;

/// Frame times kept for min/avg/max (about two seconds at 60 Hz).
pub const FRAME_SLOTS: usize = 120;
/// Sparkline bars (one bar per frame, oldest to newest).
pub const SPARK_SLOTS: usize = 60;
/// Maximum number of per-client rows.
pub const MAX_CLIENTS: usize = 8;
/// Capacity of one per-client name, in bytes (ASCII only).
pub const CLIENT_NAME_CAP: usize = 20;
/// A gap larger than this between two presented frames counts as idle and
/// starts a fresh FPS window instead of recording a bogus frame time.
pub const IDLE_GAP_MS: u64 = 250;

const PANEL_MARGIN: i32 = 12;
const PANEL_MAX_W: i32 = 360;
const PANEL_PAD: i32 = 8;
const GLYPH_H: i32 = 16;
const LINE_H: i32 = 15;
const SPARK_H: i32 = 14;
/// Accent bar on the left edge of the panel.
const ACCENT_W: i32 = 3;
/// A frame slower than this is drawn in the warn colour (ms).
const WARN_MS: f32 = 20.0;
/// A frame slower than this is drawn in the error colour (ms).
const SLOW_MS: f32 = 33.4;
/// 16.67 ms = 60 Hz: the sparkline never scales below this.
const SPARK_FLOOR_MS: f32 = 16.667;

/// One surface client row: `#<client> <name> <fps>`.
#[derive(Clone, Copy)]
pub struct ClientStat {
    client: u32,
    fps: f32,
    name: [u8; CLIENT_NAME_CAP],
    name_len: u8,
}

impl ClientStat {
    /// Empty row, used for the fixed array initialiser.
    pub const EMPTY: Self = Self {
        client: 0,
        fps: 0.0,
        name: [0; CLIENT_NAME_CAP],
        name_len: 0,
    };

    /// Client id as reported by the surface server.
    pub fn client(&self) -> u32 {
        self.client
    }

    /// Frames per second of this client over the last refresh window.
    pub fn fps(&self) -> f32 {
        self.fps
    }

    /// ASCII name from `HELLO` (never empty, `?` when unknown).
    pub fn name(&self) -> &str {
        core::str::from_utf8(&self.name[..self.name_len as usize]).unwrap_or("?")
    }
}

/// Fixed-size frame-time history + scene counters + panel placement.
pub struct PerfOverlay {
    visible: bool,
    origin: (i32, i32),
    // Ring buffer of presented-frame intervals; parallel timestamps let the
    // FPS window look back exactly one second.
    frame_ms: [f32; FRAME_SLOTS],
    frame_at: [u64; FRAME_SLOTS],
    /// Next write slot.
    next: usize,
    /// Number of valid slots (0..=FRAME_SLOTS).
    len: usize,
    last_start_ms: u64,
    have_last: bool,
    fps: f32,
    min_ms: f32,
    avg_ms: f32,
    max_ms: f32,
    heap_used: u64,
    heap_capacity: u64,
    procs: u32,
    surfaces: u32,
    dirty_pct: u8,
    frame_bytes: u32,
    clients: [ClientStat; MAX_CLIENTS],
    client_count: usize,
}

impl PerfOverlay {
    /// Hidden, empty overlay in the top-left corner.
    pub const fn new() -> Self {
        Self {
            visible: false,
            origin: (PANEL_MARGIN, PANEL_MARGIN),
            frame_ms: [0.0; FRAME_SLOTS],
            frame_at: [0; FRAME_SLOTS],
            next: 0,
            len: 0,
            last_start_ms: 0,
            have_last: false,
            fps: 0.0,
            min_ms: 0.0,
            avg_ms: 0.0,
            max_ms: 0.0,
            heap_used: 0,
            heap_capacity: 0,
            procs: 0,
            surfaces: 0,
            dirty_pct: 0,
            frame_bytes: 0,
            clients: [ClientStat::EMPTY; MAX_CLIENTS],
            client_count: 0,
        }
    }

    /// Whether the overlay is currently painted.
    pub fn visible(&self) -> bool {
        self.visible
    }

    /// Show/hide the overlay; showing it starts with a clean FPS window so no
    /// stale min/max from an earlier session flashes up.
    pub fn set_visible(&mut self, visible: bool) {
        if visible && !self.visible {
            self.reset_history();
        }
        self.visible = visible;
    }

    /// Toggle visibility; returns the new state.
    pub fn toggle(&mut self) -> bool {
        let visible = !self.visible;
        self.set_visible(visible);
        visible
    }

    /// Place the panel's top-left corner (clamped to the screen when drawn).
    pub fn set_origin(&mut self, x: i32, y: i32) {
        self.origin = (x, y);
    }

    /// Panel origin currently configured.
    pub fn origin(&self) -> (i32, i32) {
        self.origin
    }

    /// `(used, capacity)` heap in bytes, from `Io::heap_used`.
    pub fn set_heap(&mut self, used: usize, capacity: usize) {
        self.heap_used = used as u64;
        self.heap_capacity = capacity as u64;
    }

    /// Living process count and mapped surface count.
    pub fn set_scene(&mut self, procs: u32, surfaces: u32) {
        self.procs = procs;
        self.surfaces = surfaces;
    }

    /// Frames per second derived from the mean frame time in the 1 s window
    /// (`1000 / mean_ms`). This matches the `ms` value on the same line even
    /// when the DE presents in bursts.
    pub fn fps(&self) -> f32 {
        self.fps
    }

    /// `(min, avg, max)` frame time in milliseconds. Min/max cover the whole
    /// ring; `avg` uses the same 1 s window as [`Self::fps`] so
    /// `fps ≈ 1000 / avg` holds on screen.
    pub fn frame_time(&self) -> (f32, f32, f32) {
        (self.min_ms, self.avg_ms, self.max_ms)
    }

    /// Number of valid frame times in the ring.
    pub fn frames_recorded(&self) -> usize {
        self.len
    }

    /// Bytes copied into the framebuffer by the last present.
    pub fn frame_bytes(&self) -> u32 {
        self.frame_bytes
    }

    /// Dirty screen area of the last present, in percent.
    pub fn dirty_pct(&self) -> u8 {
        self.dirty_pct
    }

    /// Number of per-client rows currently shown.
    pub fn client_count(&self) -> usize {
        self.client_count
    }

    /// Row `index`, if it exists.
    pub fn client(&self, index: usize) -> Option<&ClientStat> {
        self.clients
            .get(index)
            .filter(|_| index < self.client_count)
    }

    /// Drop all per-client rows; call before a fresh [`Self::push_client`] run.
    pub fn clear_clients(&mut self) {
        self.client_count = 0;
    }

    /// Append one per-client row (ignored beyond [`MAX_CLIENTS`]).
    ///
    /// The name is sanitised to printable ASCII and truncated to
    /// [`CLIENT_NAME_CAP`] bytes, so drawing can slice it safely.
    pub fn push_client(&mut self, client: u32, fps: f32, name: &str) {
        let Some(slot) = self.clients.get_mut(self.client_count) else {
            return;
        };
        *slot = ClientStat::EMPTY;
        slot.client = client;
        slot.fps = sane_fps(fps);
        let mut len = 0usize;
        for &byte in name.as_bytes() {
            if len + 1 >= CLIENT_NAME_CAP {
                break;
            }
            let sanitized = if (0x20..0x7f).contains(&byte) {
                byte
            } else {
                b'?'
            };
            slot.name[len] = sanitized;
            len += 1;
        }
        if len == 0 {
            slot.name[0] = b'?';
            len = 1;
        }
        slot.name_len = len as u8;
        self.client_count += 1;
    }

    /// Record one presented frame.
    ///
    /// `start_ms` is the timestamp just before `render_present`, `end_ms` the
    /// one just after it. The frame time is the interval between consecutive
    /// frame starts (what an FPS counter reports); an idle gap above
    /// [`IDLE_GAP_MS`] resets the window instead of polluting min/max.
    pub fn note_frame(&mut self, start_ms: u64, end_ms: u64, present_bytes: u32, dirty_pct: u8) {
        self.frame_bytes = present_bytes;
        self.dirty_pct = dirty_pct;

        if self.have_last {
            let gap = start_ms.saturating_sub(self.last_start_ms);
            if gap > IDLE_GAP_MS {
                self.reset_history();
            } else if gap > 0 {
                self.push_frame(gap as f32, end_ms);
            }
        }
        self.last_start_ms = start_ms;
        self.have_last = true;
        self.recompute(end_ms);
    }

    fn push_frame(&mut self, millis: f32, at_ms: u64) {
        // `next` is always < FRAME_SLOTS; `get_mut` keeps the render path
        // panic-free even if that invariant were ever broken.
        if let Some(slot) = self.frame_ms.get_mut(self.next) {
            *slot = millis;
        }
        if let Some(slot) = self.frame_at.get_mut(self.next) {
            *slot = at_ms;
        }
        self.next = (self.next + 1) % FRAME_SLOTS;
        if self.len < FRAME_SLOTS {
            self.len += 1;
        }
    }

    fn reset_history(&mut self) {
        self.frame_ms = [0.0; FRAME_SLOTS];
        self.frame_at = [0; FRAME_SLOTS];
        self.next = 0;
        self.len = 0;
        self.have_last = false;
        self.fps = 0.0;
        self.min_ms = 0.0;
        self.avg_ms = 0.0;
        self.max_ms = 0.0;
    }

    /// Recompute FPS (1 s window) and min/avg/max (whole ring).
    fn recompute(&mut self, now_ms: u64) {
        if self.len == 0 {
            self.fps = 0.0;
            self.min_ms = 0.0;
            self.avg_ms = 0.0;
            self.max_ms = 0.0;
            return;
        }
        let window_start = now_ms.saturating_sub(1000);
        // FPS is the inverse of the mean frame time inside the 1 s window, not
        // the raw frame count: a burst of 55 fps frames followed by a short
        // idle still has to report ~55 fps (count-based values dropped to the
        // number of frames left in the window). `1000 / mean_ms` also keeps
        // the number on the same line as the displayed `ms` value.
        let mut window_count = 0u32;
        let mut window_sum = 0.0f32;
        let mut sum = 0.0f32;
        let mut min = 0.0f32;
        let mut max = 0.0f32;
        let mut first = true;
        for index in 0..self.len {
            let millis = self.frame_ms[index];
            let at = self.frame_at[index];
            if !millis.is_finite() {
                continue;
            }
            if at >= window_start {
                window_count += 1;
                window_sum += millis;
            }
            if first {
                min = millis;
                max = millis;
                first = false;
            } else {
                min = min.min(millis);
                max = max.max(millis);
            }
            sum += millis;
        }
        self.fps = if window_count > 0 && window_sum > 0.0 {
            1000.0 / (window_sum / window_count as f32)
        } else {
            0.0
        };
        self.min_ms = min;
        self.max_ms = max;
        // Average over the same window as FPS; fall back to the ring when the
        // window is empty (stale stats before the first note).
        self.avg_ms = if window_count > 0 {
            window_sum / window_count as f32
        } else if self.len > 0 {
            sum / self.len as f32
        } else {
            0.0
        };
    }

    /// Paint the panel into `fb`. No-op while hidden.
    pub fn draw(&self, fb: &mut Framebuffer, palette: &Palette) {
        if !self.visible {
            return;
        }
        let screen_w = fb.width() as i32;
        let screen_h = fb.height() as i32;
        // Tiny screens (and the 320x200 no_alloc canvas) still get a clipped
        // panel; below this there is no usable text row left.
        if screen_w < 120 || screen_h < 80 {
            return;
        }
        let clients = self.client_count.min(MAX_CLIENTS);
        let width = PANEL_MAX_W.min(screen_w - 2 * PANEL_MARGIN).max(120);
        let mut height = PANEL_PAD * 2 + GLYPH_H + 2 + SPARK_H + 6 + 5 * LINE_H + 4;
        if clients > 0 {
            height += LINE_H + clients as i32 * LINE_H;
        }
        height = height.min(screen_h - 2 * PANEL_MARGIN).max(40);
        let max_x = (screen_w - width).max(0);
        let max_y = (screen_h - height).max(0);
        let x = self.origin.0.clamp(0, max_x);
        let y = self.origin.1.clamp(0, max_y);
        let panel = crate::app::Rect::new(x, y, width, height);

        if palette.system7 {
            self.paint_system7(fb, panel);
        } else {
            self.paint_panel(fb, panel, palette);
        }

        let content_x = panel.x + PANEL_PAD + ACCENT_W + 1;
        let content_w = panel.w - 2 * PANEL_PAD - ACCENT_W - 1;
        // Never paint text outside the (possibly screen-clipped) panel.
        let content_bottom = panel.bottom() - 2;
        let mut line_y = panel.y + PANEL_PAD;

        // Line 1: FPS + frame time + min/max.
        let mut line = Line::new();
        line.push_str("FPS ");
        line.push_frac1(self.fps);
        line.push_str(" | ");
        line.push_frac1(self.avg_ms);
        line.push_str(" ms (min ");
        line.push_frac1(self.min_ms);
        line.push_str(" / max ");
        line.push_frac1(self.max_ms);
        line.push_str(")");
        let fps_color = if palette.system7 {
            system7_ink()
        } else {
            palette.accent
        };
        if line_y + GLYPH_H <= content_bottom {
            self.draw_line(fb, content_x, line_y, line.as_str(), fps_color, content_w);
        }
        line_y += GLYPH_H + 2;

        // Sparkline of the last SPARK_SLOTS frame times.
        if line_y + SPARK_H <= content_bottom {
            self.draw_spark(fb, content_x, line_y, content_w, palette);
        }
        line_y += SPARK_H + 6;

        // Small counters.
        let dim = if palette.system7 {
            system7_ink()
        } else {
            palette.text_dim
        };

        let mut heap = Line::new();
        heap.push_str("heap ");
        heap.push_frac1(mib(self.heap_used));
        heap.push_str("/");
        heap.push_frac1(mib(self.heap_capacity));
        heap.push_str(" MiB");
        let heap_color = if palette.system7 {
            system7_ink()
        } else if self.heap_capacity > 0
            && self.heap_used.saturating_mul(100) > self.heap_capacity.saturating_mul(90)
        {
            palette.error
        } else {
            dim
        };
        if line_y + GLYPH_H <= content_bottom {
            self.draw_line(fb, content_x, line_y, heap.as_str(), heap_color, content_w);
        }
        line_y += LINE_H;

        let mut procs = Line::new();
        procs.push_str("procs ");
        procs.push_u32(self.procs);
        if line_y + GLYPH_H <= content_bottom {
            self.draw_line(fb, content_x, line_y, procs.as_str(), dim, content_w);
        }
        line_y += LINE_H;

        let mut surfaces = Line::new();
        surfaces.push_str("surfaces ");
        surfaces.push_u32(self.surfaces);
        if line_y + GLYPH_H <= content_bottom {
            self.draw_line(fb, content_x, line_y, surfaces.as_str(), dim, content_w);
        }
        line_y += LINE_H;

        let mut dirty = Line::new();
        dirty.push_str("dirty ");
        dirty.push_u32(u32::from(self.dirty_pct));
        dirty.push_str(" %");
        if line_y + GLYPH_H <= content_bottom {
            self.draw_line(fb, content_x, line_y, dirty.as_str(), dim, content_w);
        }
        line_y += LINE_H;

        let mut bytes = Line::new();
        bytes.push_str("frame bytes ");
        if self.frame_bytes >= 1024 * 1024 {
            bytes.push_frac1(mib(u64::from(self.frame_bytes)));
            bytes.push_str(" MiB");
        } else {
            bytes.push_u32(self.frame_bytes / 1024);
            bytes.push_str(" KiB");
        }
        if line_y + GLYPH_H <= content_bottom {
            self.draw_line(fb, content_x, line_y, bytes.as_str(), dim, content_w);
        }
        line_y += LINE_H + 4;

        // Per surface client: `#<client> <name> <fps>`.
        for index in 0..clients {
            let Some(client) = self.clients.get(index) else {
                break;
            };
            let mut row = Line::new();
            row.push_str("#");
            row.push_u32(client.client);
            row.push_str(" ");
            row.push_str(client.name());
            row.push_str(" ");
            row.push_frac1(client.fps);
            let color = if palette.system7 {
                system7_ink()
            } else {
                palette.text
            };
            if line_y + GLYPH_H <= content_bottom {
                self.draw_line(fb, content_x, line_y, row.as_str(), color, content_w);
            }
            line_y += LINE_H;
        }
    }

    /// Palette look: semi-transparent dark panel with an accent edge.
    fn paint_panel(&self, fb: &mut Framebuffer, panel: crate::app::Rect, palette: &Palette) {
        // Translucent body (source-over per pixel; the area is small and this
        // only runs while the overlay is visible).
        blend_rect(
            fb,
            panel.x,
            panel.y,
            panel.w,
            panel.h,
            Color::rgba(0x0d, 0x0f, 0x13, 0xd8),
        );
        // Accent bar + hairline frame.
        fb.fill_rect(panel.x, panel.y, ACCENT_W, panel.h, palette.accent);
        fb.fill_rect(panel.x, panel.y, panel.w, 1, palette.accent);
        fb.fill_rect(panel.x, panel.y + panel.h - 1, panel.w, 1, palette.accent);
        fb.fill_rect(panel.x + panel.w - 1, panel.y, 1, panel.h, palette.accent);
    }

    /// 1-bit System 7 look: white panel, double black frame, black ink.
    fn paint_system7(&self, fb: &mut Framebuffer, panel: crate::app::Rect) {
        let black = system7_ink();
        let white = Color::rgb(0xff, 0xff, 0xff);
        fb.fill_rect(panel.x + 2, panel.y + 2, panel.w, panel.h, black);
        fb.fill_rect(panel.x, panel.y, panel.w, panel.h, white);
        fb.fill_rect(panel.x, panel.y, panel.w, 2, black);
        fb.fill_rect(panel.x, panel.y + panel.h - 2, panel.w, 2, black);
        fb.fill_rect(panel.x, panel.y, 2, panel.h, black);
        fb.fill_rect(panel.x + panel.w - 2, panel.y, 2, panel.h, black);
        fb.fill_rect(panel.x + 3, panel.y, 1, panel.h, black);
    }

    fn draw_line(
        &self,
        fb: &mut Framebuffer,
        x: i32,
        y: i32,
        text: &str,
        color: Color,
        width: i32,
    ) {
        let max_chars = (width / 8).max(0) as usize;
        draw_ascii_clipped(fb, x, y, text, color, max_chars);
    }

    /// Last SPARK_SLOTS frame times as vertical bars, newest on the right.
    fn draw_spark(&self, fb: &mut Framebuffer, x: i32, y: i32, width: i32, palette: &Palette) {
        let bars = self.len.min(SPARK_SLOTS);
        if width <= 0 || bars == 0 {
            return;
        }
        let slot = (width / SPARK_SLOTS as i32).max(2);
        let bar_w = (slot - 1).max(1);
        let scale = self.max_ms.max(SPARK_FLOOR_MS).max(0.001);
        let start = (self.next + FRAME_SLOTS - bars) % FRAME_SLOTS;
        for index in 0..bars {
            let slot_index = (start + index) % FRAME_SLOTS;
            let millis = match self.frame_ms.get(slot_index) {
                Some(value) if value.is_finite() => *value,
                _ => 0.0,
            };
            let mut bar_h = ((millis / scale) * SPARK_H as f32) as i32;
            bar_h = bar_h.clamp(1, SPARK_H);
            let color = if palette.system7 {
                system7_ink()
            } else if millis > SLOW_MS {
                palette.error
            } else if millis > WARN_MS {
                palette.warn
            } else {
                palette.accent
            };
            fb.fill_rect(
                x + index as i32 * slot,
                y + SPARK_H - bar_h,
                bar_w,
                bar_h,
                color,
            );
        }
        // Baseline under the bars.
        let baseline = if palette.system7 {
            system7_ink()
        } else {
            palette.border
        };
        fb.fill_rect(x, y + SPARK_H, bars as i32 * slot, 1, baseline);
    }
}

impl Default for PerfOverlay {
    fn default() -> Self {
        Self::new()
    }
}

/// 1-bit ink for the System 7 panel.
fn system7_ink() -> Color {
    Color::rgb(0x00, 0x00, 0x00)
}

/// Bytes -> MiB as `f32` (division by zero guarded by the caller using 1024²).
fn mib(bytes: u64) -> f32 {
    bytes as f32 / (1024.0 * 1024.0)
}

/// Clamp/guard an FPS value for display and storage.
fn sane_fps(fps: f32) -> f32 {
    if fps.is_finite() {
        fps.clamp(0.0, 9999.0)
    } else {
        0.0
    }
}

/// Blend `color` over a rectangle, clipped to the framebuffer.
///
/// The common case (compositor backbuffer: `XRGB8888`, plain RAM) writes the
/// pixels directly; device/MMIO surfaces (`volatile`) and 16 bpp fall back to
/// the bounds-checked [`Framebuffer`] accessors so the volatile-store contract
/// of `rkos-gfx` is never bypassed.
fn blend_rect(fb: &mut Framebuffer, x: i32, y: i32, w: i32, h: i32, color: Color) {
    if w <= 0 || h <= 0 || color.a == 0 {
        return;
    }
    let x0 = x.max(0);
    let y0 = y.max(0);
    let x1 = (x.saturating_add(w)).min(fb.width() as i32);
    let y1 = (y.saturating_add(h)).min(fb.height() as i32);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    if fb.format() == rkos_gfx::PixelFormat::Rgb32 && !fb.is_volatile() {
        let stride = fb.stride_px();
        let base = fb.as_mut_ptr() as *mut u32;
        let alpha = u32::from(color.a);
        let inverse = 255 - alpha;
        let fg_r = u32::from(color.r) * alpha + 127;
        let fg_g = u32::from(color.g) * alpha + 127;
        let fg_b = u32::from(color.b) * alpha + 127;
        for py in y0..y1 {
            let row = unsafe { base.add(py as usize * stride) };
            for px in x0..x1 {
                // SAFETY: `x0..x1` and `y0..y1` were clipped to the view's
                // width/height; `stride_px >= width`; the view is non-volatile
                // RAM owned exclusively by the caller.
                let dst = unsafe { row.add(px as usize) };
                let background = unsafe { *dst };
                let bg_r = (background >> 16) & 0xff;
                let bg_g = (background >> 8) & 0xff;
                let bg_b = background & 0xff;
                let r = (fg_r + bg_r * inverse) / 255;
                let g = (fg_g + bg_g * inverse) / 255;
                let b = (fg_b + bg_b * inverse) / 255;
                unsafe { *dst = (r << 16) | (g << 8) | b };
            }
        }
        return;
    }
    for py in y0..y1 {
        for px in x0..x1 {
            if let Some(background) = fb.get_pixel(px, py) {
                fb.set_pixel(px, py, color.blend_over(background));
            }
        }
    }
}

/// Draw at most `max_chars` ASCII glyphs (clipped at the framebuffer edge).
fn draw_ascii_clipped(
    fb: &mut Framebuffer,
    x: i32,
    y: i32,
    text: &str,
    color: Color,
    max_chars: usize,
) {
    if max_chars == 0 {
        return;
    }
    if text.is_ascii() {
        let end = text.len().min(max_chars);
        fb.draw_text(x, y, &text[..end], color);
        return;
    }
    // Non-ASCII never reaches the panel (client names are sanitised), but a
    // caller could hand one in: draw a placeholder per char instead of
    // slicing on a non-boundary byte.
    let mut cx = x;
    for (index, _) in text.chars().take(max_chars).enumerate() {
        fb.draw_text(cx, y, "?", color);
        cx = x + 8 * (index as i32 + 1);
    }
}

/// Small stack-only string builder (ASCII, never allocates, never panics).
struct Line {
    buf: [u8; 128],
    len: usize,
}

impl Line {
    fn new() -> Self {
        Self {
            buf: [0; 128],
            len: 0,
        }
    }

    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("?")
    }

    fn push_byte(&mut self, byte: u8) {
        if let Some(slot) = self.buf.get_mut(self.len) {
            *slot = byte;
            self.len += 1;
        }
    }

    fn push_str(&mut self, text: &str) {
        for &byte in text.as_bytes() {
            if byte >= 0x80 {
                self.push_byte(b'?');
            } else {
                self.push_byte(byte);
            }
        }
    }

    fn push_u32(&mut self, mut value: u32) {
        let mut digits = [0u8; 10];
        let mut count = 0usize;
        if value == 0 {
            self.push_byte(b'0');
            return;
        }
        while value > 0 && count < digits.len() {
            digits[count] = b'0' + (value % 10) as u8;
            value /= 10;
            count += 1;
        }
        while count > 0 {
            count -= 1;
            self.push_byte(digits[count]);
        }
    }

    /// One decimal place; saturating and NaN-safe.
    fn push_frac1(&mut self, value: f32) {
        let sane = if value.is_finite() {
            value.clamp(0.0, 9999.0)
        } else {
            0.0
        };
        // Saturating float -> int cast; 10 is a non-zero constant.
        let scaled = (sane * 10.0 + 0.5) as u32;
        self.push_u32(scaled / 10);
        self.push_byte(b'.');
        self.push_byte(b'0' + (scaled % 10) as u8);
    }
}
