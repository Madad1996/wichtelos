//! `rkos-bootsplash` - the rkos boot screen.
//!
//! The splash is a pure drawing component: it only needs a
//! [`rkos_gfx::Framebuffer`] and knows nothing about ramfb, GOP, QEMU or the
//! kernel. The kernel creates one after the framebuffer is available, advances
//! the stages while booting and passes the final "boot in X ms" value in.
//!
//! Layout:
//!
//! * dark background with a subtle grid
//! * a large block-font `rkos` logo with a diamond mark
//! * the six boot stages `UEFI`, `Kernel`, `MMU`, `Treiber`, `Dateisystem`,
//!   `Desktop` with `[x]` / spinner / `[!]` markers
//! * an accent progress bar
//! * version + git commit and a `boot in X ms` line
//!
//! Every drawing operation goes through `rkos-gfx`, which clips at the edges;
//! the splash never indexes raw pixels itself and never panics.
#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_op_in_unsafe_fn)]

use rkos_gfx::{Color, Framebuffer};

/// Names of the six boot stages shown in the list.
pub const STAGE_LABELS: [&str; 6] = ["UEFI", "Kernel", "MMU", "Treiber", "Dateisystem", "Desktop"];

/// Version shown in the footer (`CARGO_PKG_VERSION` of this crate).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Short git commit embedded by `build.rs` (`unknown` outside a git checkout).
pub const COMMIT: &str = match option_env!("RKOS_COMMIT") {
    Some(commit) => commit,
    None => "unknown",
};

const LABEL_MAX: usize = 64;

const BG_TOP: Color = Color::hex(0x0a1224);
const BG_BOTTOM: Color = Color::hex(0x01030a);
const GRID: Color = Color::hex(0x0d1a2c);
const PANEL: Color = Color::hex(0x0b1726);
const BORDER: Color = Color::hex(0x24466b);
const GREEN: Color = Color::hex(0x3dff8b);
const CYAN: Color = Color::hex(0x41d7ff);
const MUTED: Color = Color::hex(0x8ba3bf);
const WHITE: Color = Color::hex(0xf2f7ff);
const RED: Color = Color::hex(0xff5555);
const RED_DARK: Color = Color::hex(0x3a0d10);
const TITLE_SHADOW: Color = Color::hex(0x0b5c38);

/// ASCII spinner frames for the currently active step.
const SPINNER: [&str; 4] = ["[|]", "[/]", "[-]", "[\\]"];

/// A boot screen owner.
///
/// The `Framebuffer` is a view over the real front buffer (ramfb or GOP); the
/// caller must keep the underlying memory alive at least as long as the
/// splash. The kernel does this by keeping the owning view until the desktop
/// takes over.
pub struct Splash {
    fb: Framebuffer,
    /// Index of the last stage passed to [`Splash::stage`].
    stage: u8,
    /// Bitmask of completed stages (bit 0 = UEFI .. bit 5 = Desktop).
    completed: u8,
    failed: bool,
    boot_ms: Option<u64>,
    label: [u8; LABEL_MAX],
    label_len: usize,
    fail_label: [u8; LABEL_MAX],
    fail_len: usize,
}

impl Splash {
    /// Create and draw the initial splash.
    ///
    /// Returns `None` for framebuffers smaller than 640x480; the caller then
    /// simply boots without a graphical splash.
    pub fn new(fb: Framebuffer) -> Option<Self> {
        if fb.width() < 640 || fb.height() < 480 {
            return None;
        }
        let mut splash = Self {
            fb,
            stage: 0,
            completed: 0,
            failed: false,
            boot_ms: None,
            label: [0; LABEL_MAX],
            label_len: 0,
            fail_label: [0; LABEL_MAX],
            fail_len: 0,
        };
        splash.draw();
        rkos_log::logln!(
            "bootsplash: {}x{} ready (rkos {} commit {})",
            splash.fb.width(),
            splash.fb.height(),
            VERSION,
            COMMIT
        );
        Some(splash)
    }

    /// Advance to stage `idx` (`0..=5`) and redraw.
    ///
    /// `label` is free-form ASCII shown as the current status line, e.g.
    /// `"MMU aktiv"`. Stages are expected in ascending order; all stages up to
    /// `idx` are marked done.
    pub fn stage(&mut self, idx: u8, label: &str) {
        let idx = idx.min(5);
        self.stage = idx;
        self.completed |= (1u8 << (idx + 1)) - 1;
        self.label_len = copy_label(label, &mut self.label);
        self.draw();
    }

    /// Show a red failure notice and render the failed state.
    pub fn fail(&mut self, label: &str) {
        self.failed = true;
        self.fail_len = copy_label(label, &mut self.fail_label);
        rkos_log::logln!("bootsplash: FAIL {}", label);
        self.draw();
    }

    /// Set (and draw) the final "boot in X ms" value.
    ///
    /// The kernel measures this just before the desktop takes over. Calling it
    /// again updates the footer.
    pub fn boot_ms(&mut self, ms: u64) {
        self.boot_ms = Some(ms);
        self.draw();
    }

    /// Read-only view of the underlying framebuffer (for `ramfb::flush`).
    pub fn framebuffer(&self) -> &Framebuffer {
        &self.fb
    }

    /// Index of the last stage passed to [`Splash::stage`].
    pub const fn stage_index(&self) -> u8 {
        self.stage
    }

    /// `true` after [`Splash::fail`].
    pub const fn is_failed(&self) -> bool {
        self.failed
    }

    /// First stage that has not completed yet (or `Desktop` when all are done).
    fn active_stage(&self) -> u8 {
        let mut i = 0u8;
        while i < 6 {
            if self.completed & (1 << i) == 0 {
                return i;
            }
            i += 1;
        }
        5
    }

    fn draw(&mut self) {
        let w = self.fb.width() as i32;
        let h = self.fb.height() as i32;
        let layout = Layout::new(w, h);
        self.draw_background(w, h);
        self.draw_header(&layout);
        self.draw_steps(&layout);
        self.draw_progress(&layout);
        self.draw_footer(w, h);
        if self.failed {
            self.draw_failure(w);
        }
    }

    fn draw_background(&mut self, w: i32, h: i32) {
        let mut y = 0;
        while y < h {
            let t = ((y as u32) * 255) / (h as u32).max(1);
            self.fb
                .fill_rect(0, y, w, 1, lerp_color(BG_TOP, BG_BOTTOM, t));
            y += 1;
        }
        // Subtle grid.
        let mut x = 0;
        while x < w {
            self.fb.draw_line(x, 0, x, h, GRID);
            x += 32;
        }
        let mut y = 0;
        while y < h {
            self.fb.draw_line(0, y, w, y, GRID);
            y += 32;
        }
    }

    fn draw_header(&mut self, l: &Layout) {
        // Diamond mark to the left of the word mark, when there is room.
        let radius = (l.title_h / 3).clamp(18, 44);
        let cx = l.title_x - radius - 24;
        let cy = l.title_y + l.title_h / 2;
        if cx - radius > 16 {
            let points = [
                (cx, cy - radius),
                (cx + radius, cy),
                (cx, cy + radius),
                (cx - radius, cy),
            ];
            for i in 0..4 {
                let (x0, y0) = points[i];
                let (x1, y1) = points[(i + 1) % 4];
                self.fb.draw_line(x0, y0, x1, y1, GREEN);
            }
            let inner = radius / 2;
            let inner_points = [
                (cx, cy - inner),
                (cx + inner, cy),
                (cx, cy + inner),
                (cx - inner, cy),
            ];
            for i in 0..4 {
                let (x0, y0) = inner_points[i];
                let (x1, y1) = inner_points[(i + 1) % 4];
                self.fb.draw_line(x0, y0, x1, y1, CYAN);
            }
            self.fb.draw_circle(cx, cy, (radius / 3).max(4), CYAN);
        }

        self.fb.draw_text_scaled(
            l.title_x + 3,
            l.title_y + 3,
            "rkos",
            TITLE_SHADOW,
            l.title_scale,
            None,
        );
        self.fb
            .draw_text_scaled(l.title_x, l.title_y, "rkos", GREEN, l.title_scale, None);
        draw_centered(
            &mut self.fb,
            l.sub_y,
            "aarch64 - ramfb / gop",
            MUTED,
            l.sub_scale,
        );

        let line_y = l.sub_y + 16 * l.sub_scale + 10;
        self.fb.draw_line(40, line_y, l.w - 40, line_y, BORDER);
    }

    fn draw_steps(&mut self, l: &Layout) {
        self.fb
            .fill_rect(l.panel_x, l.panel_y, l.panel_w, l.panel_h, PANEL);
        stroke_rect(
            &mut self.fb,
            l.panel_x,
            l.panel_y,
            l.panel_w,
            l.panel_h,
            BORDER,
        );

        let active = self.active_stage() as usize;
        let mut i = 0usize;
        while i < 6 {
            let row_y = l.panel_y + 12 + (i as i32) * l.row_h;
            let done = self.completed & (1 << i) != 0;
            let is_active = i == active;
            let (marker, marker_color) = if self.failed && is_active {
                ("[!]", RED)
            } else if done {
                ("[x]", GREEN)
            } else if is_active {
                (SPINNER[(self.stage as usize + i) % 4], CYAN)
            } else {
                ("[ ]", MUTED)
            };
            let mx = l.panel_x + 16;
            self.fb
                .draw_text_scaled(mx, row_y, marker, marker_color, l.step_scale, None);

            let label_x = mx + 4 * 8 * l.step_scale + 12;
            let label_color = if self.failed && is_active {
                RED
            } else if done {
                WHITE
            } else if is_active {
                CYAN
            } else {
                MUTED
            };
            self.fb.draw_text_scaled(
                label_x,
                row_y,
                STAGE_LABELS[i],
                label_color,
                l.step_scale,
                None,
            );
            i += 1;
        }

        // Current status line (custom label from the kernel).
        let mut status = [0u8; LABEL_MAX];
        let (source, length, color) = if self.failed {
            (&self.fail_label, self.fail_len, RED)
        } else {
            (&self.label, self.label_len, MUTED)
        };
        let n = length.min(LABEL_MAX);
        status[..n].copy_from_slice(&source[..n]);
        let text = core::str::from_utf8(&status[..n]).unwrap_or("");
        let max_bytes = (l.panel_w / 8).max(1) as usize;
        draw_ascii_clipped(&mut self.fb, l.panel_x, l.status_y, text, color, max_bytes);
    }

    fn draw_progress(&mut self, l: &Layout) {
        let bar_h = 12;
        let bar_w = l.panel_w;
        self.fb
            .fill_rect(l.panel_x, l.bar_y, bar_w, bar_h, Color::hex(0x102238));
        stroke_rect(&mut self.fb, l.panel_x, l.bar_y, bar_w, bar_h, BORDER);
        let done = self.completed.count_ones().min(6) as i32;
        let inner = bar_w - 4;
        let filled = (inner * done) / 6;
        let accent = if self.failed { RED } else { GREEN };
        if filled > 0 {
            self.fb
                .fill_rect(l.panel_x + 2, l.bar_y + 2, filled, bar_h - 4, accent);
        }
        // "n/6" at the right end of the bar.
        let text_x = l.panel_x + bar_w - 24;
        let x = draw_u64(&mut self.fb, text_x, l.bar_y - 18, done as u64, MUTED);
        self.fb.draw_text(x, l.bar_y - 18, "/6", MUTED);
    }

    fn draw_footer(&mut self, w: i32, h: i32) {
        let line_y = h - 64;
        self.fb.draw_line(40, line_y, w - 40, line_y, BORDER);

        let boot_y = h - 52;
        let mut x = 40;
        x = self.fb.draw_text(x, boot_y, "boot in ", MUTED);
        if let Some(ms) = self.boot_ms {
            x = draw_u64(&mut self.fb, x, boot_y, ms, WHITE);
            self.fb.draw_text(x, boot_y, " ms", MUTED);
        } else {
            self.fb.draw_text(x, boot_y, "...", MUTED);
        }

        let version_y = h - 26;
        let mut x = 40;
        x = self.fb.draw_text(x, version_y, "rkos ", MUTED);
        x = self.fb.draw_text(x, version_y, VERSION, WHITE);
        x = self.fb.draw_text(x, version_y, "  commit ", MUTED);
        self.fb.draw_text(x, version_y, COMMIT, CYAN);
    }

    fn draw_failure(&mut self, w: i32) {
        self.fb.fill_rect(0, 0, w, 36, RED_DARK);
        self.fb.fill_rect(0, 36, w, 2, RED);
        self.fb.fill_rect(0, 0, 3, 36, RED);
        self.fb.fill_rect(w - 3, 0, 3, 36, RED);
        self.fb.draw_text(16, 9, "BOOT FAILED:", RED);

        let mut message = [0u8; LABEL_MAX];
        let n = self.fail_len.min(LABEL_MAX);
        message[..n].copy_from_slice(&self.fail_label[..n]);
        let text = core::str::from_utf8(&message[..n]).unwrap_or("");
        let max_bytes = ((w - 160) / 8).max(1) as usize;
        draw_ascii_clipped(&mut self.fb, 120, 9, text, WHITE, max_bytes);
    }
}

/// Pre-computed responsive layout for one framebuffer size.
struct Layout {
    w: i32,
    title_scale: i32,
    title_x: i32,
    title_y: i32,
    title_h: i32,
    sub_scale: i32,
    sub_y: i32,
    step_scale: i32,
    row_h: i32,
    panel_x: i32,
    panel_y: i32,
    panel_w: i32,
    panel_h: i32,
    status_y: i32,
    bar_y: i32,
}

impl Layout {
    fn new(w: i32, h: i32) -> Self {
        let title_scale = ((w - 80) / 32).min((h / 5) / 16).clamp(2, 8);
        let title_w = 4 * 8 * title_scale;
        let title_h = 16 * title_scale;
        let title_x = (w - title_w) / 2;
        let title_y = (h / 12).max(12);

        let sub_scale = if w >= 800 { 2 } else { 1 };
        let sub_y = title_y + title_h + 6;
        let sub_h = 16 * sub_scale;

        let step_scale = if w >= 760 { 2 } else { 1 };
        let row_h = 16 * step_scale + if h >= 520 { 10 } else { 6 };
        let panel_w = (w - 60).min(620);
        let panel_h = 6 * row_h + 20;
        let panel_x = (w - panel_w) / 2;
        let panel_y = (sub_y + sub_h + 24).max((h - panel_h) / 2 - 16);

        let status_y = panel_y + panel_h + 8;
        let bar_y = status_y + 22;

        Self {
            w,
            title_scale,
            title_x,
            title_y,
            title_h,
            sub_scale,
            sub_y,
            step_scale,
            row_h,
            panel_x,
            panel_y,
            panel_w,
            panel_h,
            status_y,
            bar_y,
        }
    }
}

fn copy_label(text: &str, destination: &mut [u8; LABEL_MAX]) -> usize {
    let bytes = text.as_bytes();
    let n = bytes.len().min(LABEL_MAX - 1);
    destination[..n].copy_from_slice(&bytes[..n]);
    n
}

fn lerp(a: u8, b: u8, t: u32) -> u8 {
    (a as i32 + ((b as i32 - a as i32) * t as i32) / 255) as u8
}

fn lerp_color(a: Color, b: Color, t: u32) -> Color {
    Color::rgb(lerp(a.r, b.r, t), lerp(a.g, b.g, t), lerp(a.b, b.b, t))
}

fn draw_centered(fb: &mut Framebuffer, y: i32, text: &str, color: Color, scale: i32) {
    let x = (fb.width() as i32 - Framebuffer::text_width(text, scale)) / 2;
    fb.draw_text_scaled(x, y, text, color, scale, None);
}

/// Draw at most `max_bytes` ASCII bytes from `text` at scale 1.
fn draw_ascii_clipped(
    fb: &mut Framebuffer,
    x: i32,
    y: i32,
    text: &str,
    color: Color,
    max_bytes: usize,
) -> i32 {
    let mut cx = x;
    for &byte in text.as_bytes().iter().take(max_bytes) {
        cx += fb.draw_char(cx, y, byte, color);
    }
    cx
}

/// Draw an unsigned decimal number at scale 1, return the x position after it.
fn draw_u64(fb: &mut Framebuffer, x: i32, y: i32, mut value: u64, color: Color) -> i32 {
    let mut buffer = [0u8; 20];
    let mut n = 0usize;
    if value == 0 {
        buffer[0] = b'0';
        n = 1;
    } else {
        while value > 0 && n < buffer.len() {
            buffer[n] = b'0' + (value % 10) as u8;
            value /= 10;
            n += 1;
        }
    }
    let mut cx = x;
    let mut i = n;
    while i > 0 {
        i -= 1;
        cx += fb.draw_char(cx, y, buffer[i], color);
    }
    cx
}

fn stroke_rect(fb: &mut Framebuffer, x: i32, y: i32, w: i32, h: i32, color: Color) {
    fb.fill_rect(x, y, w, 1, color);
    fb.fill_rect(x, y + h - 1, w, 1, color);
    fb.fill_rect(x, y, 1, h, color);
    fb.fill_rect(x + w - 1, y, 1, h, color);
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Canvas {
        #[allow(dead_code)]
        backing: Vec<u32>,
        fb: Framebuffer,
    }

    impl Canvas {
        fn new(width: usize, height: usize, format: rkos_gfx::PixelFormat) -> Self {
            let mut backing = vec![0u32; width * height];
            let ptr = backing.as_mut_ptr() as *mut u8;
            // SAFETY: the allocation is 4-byte aligned and large enough for
            // `width * height` pixels in every supported format.
            let fb = unsafe { Framebuffer::new(ptr, width, height, width, format) }.unwrap();
            Self { backing, fb }
        }
    }

    fn count(fb: &Framebuffer, color: Color) -> usize {
        let mut n = 0;
        let mut y = 0;
        while y < fb.height() as i32 {
            let mut x = 0;
            while x < fb.width() as i32 {
                if fb.get_pixel(x, y) == Some(color) {
                    n += 1;
                }
                x += 1;
            }
            y += 1;
        }
        n
    }

    fn distinct(fb: &Framebuffer) -> usize {
        let mut colors = std::collections::HashSet::new();
        let mut y = 0;
        while y < fb.height() as i32 {
            let mut x = 0;
            while x < fb.width() as i32 {
                if let Some(color) = fb.get_pixel(x, y) {
                    colors.insert(color.to_rgb32());
                }
                x += 5;
            }
            y += 5;
        }
        colors.len()
    }

    fn hash(fb: &Framebuffer) -> u64 {
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        let mut y = 0;
        while y < fb.height() as i32 {
            let mut x = 0;
            while x < fb.width() as i32 {
                if let Some(color) = fb.get_pixel(x, y) {
                    hash ^= color.to_rgb32() as u64;
                    hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
                }
                x += 7;
            }
            y += 7;
        }
        hash
    }

    fn ppm(fb: &Framebuffer) -> Vec<u8> {
        let mut out = Vec::with_capacity(fb.width() * fb.height() * 3 + 32);
        out.extend_from_slice(format!("P6\n{} {}\n255\n", fb.width(), fb.height()).as_bytes());
        let mut y = 0;
        while y < fb.height() as i32 {
            let mut x = 0;
            while x < fb.width() as i32 {
                let c = fb.get_pixel(x, y).unwrap_or(Color::BLACK);
                out.push(c.r);
                out.push(c.g);
                out.push(c.b);
                x += 1;
            }
            y += 1;
        }
        out
    }

    #[test]
    fn rejects_tiny_and_accepts_standard_sizes() {
        let tiny = Canvas::new(320, 240, rkos_gfx::PixelFormat::Rgb32);
        assert!(Splash::new(tiny.fb).is_none());

        let small = Canvas::new(640, 480, rkos_gfx::PixelFormat::Rgb32);
        assert!(Splash::new(small.fb).is_some());

        let large = Canvas::new(1024, 768, rkos_gfx::PixelFormat::Rgb32);
        assert!(Splash::new(large.fb).is_some());
    }

    #[test]
    fn logo_stages_and_progress_are_drawn() {
        let canvas = Canvas::new(1024, 768, rkos_gfx::PixelFormat::Rgb32);
        let mut splash = Splash::new(canvas.fb).expect("1024x768 splash");
        assert!(count(splash.framebuffer(), GREEN) > 100);
        assert!(distinct(splash.framebuffer()) > 16);

        let before = hash(splash.framebuffer());
        splash.stage(0, "UEFI-Handover ok");
        assert_ne!(hash(splash.framebuffer()), before, "stage must redraw");

        splash.stage(1, "Kernel gestartet");
        splash.stage(2, "MMU aktiv");
        splash.stage(3, "Treiber initialisiert");
        splash.stage(4, "Dateisystem bereit");
        splash.stage(5, "Desktop startet");
        splash.boot_ms(1234);
        assert_eq!(splash.stage_index(), 5);
        assert!(!splash.is_failed());
        assert!(count(splash.framebuffer(), GREEN) > 1000);

        // Snapshot for manual inspection (gitignored: *.ppm).
        let data = ppm(splash.framebuffer());
        let dir = std::path::Path::new("target");
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("bootsplash.ppm"), &data).unwrap();
        assert!(data.starts_with(b"P6\n1024 768\n255\n"));
        assert!(data.len() > 1024 * 768 * 3);
    }

    #[test]
    fn failure_is_red_and_marked() {
        let canvas = Canvas::new(640, 480, rkos_gfx::PixelFormat::Rgb32);
        let mut splash = Splash::new(canvas.fb).unwrap();
        splash.stage(0, "UEFI");
        splash.stage(1, "Kernel");
        let before = count(splash.framebuffer(), RED);
        splash.fail("MMU-Init fehlgeschlagen");
        assert!(splash.is_failed());
        assert!(count(splash.framebuffer(), RED) > before);
        assert!(count(splash.framebuffer(), RED) > 100);
    }

    #[test]
    fn works_on_bgr32_framebuffer() {
        let canvas = Canvas::new(640, 480, rkos_gfx::PixelFormat::Bgr32);
        let splash = Splash::new(canvas.fb).unwrap();
        let layout = Layout::new(640, 480);
        // Inside the stage panel, no text/border: the panel colour must survive
        // the BGR32 packing and reading path.
        assert_eq!(
            splash
                .framebuffer()
                .get_pixel(layout.panel_x + 4, layout.panel_y + 4),
            Some(PANEL)
        );
        assert!(distinct(splash.framebuffer()) > 8);
    }

    #[test]
    fn boot_time_redraws_the_footer() {
        let canvas = Canvas::new(640, 480, rkos_gfx::PixelFormat::Rgb32);
        let mut splash = Splash::new(canvas.fb).unwrap();
        let before = hash(splash.framebuffer());
        splash.boot_ms(987);
        assert_ne!(hash(splash.framebuffer()), before);
    }

    #[test]
    fn all_stages_at_minimum_size_do_not_panic() {
        let canvas = Canvas::new(640, 480, rkos_gfx::PixelFormat::Rgb32);
        let mut splash = Splash::new(canvas.fb).unwrap();
        for i in 0..6u8 {
            splash.stage(i, "Schritt");
        }
        splash.fail("Testfehler");
        assert!(splash.is_failed());
    }
}
