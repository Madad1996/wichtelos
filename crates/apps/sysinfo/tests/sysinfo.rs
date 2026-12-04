//! Integration tests for the loadable sysinfo app (moved from rkos-de).
use rkos_app_sysinfo::{SysInfo, SysInfoApp, INFO_X, INFO_Y, ROW_STEP};
use rkos_de::app::{App, KeyOutcome, Rect};
use rkos_de::theme::Palette;
use rkos_gfx::{Color, Framebuffer, PixelFormat};
use rkos_terminal::{Key, RamFs};

/// Owns the backing store of an offscreen framebuffer.
struct Offscreen {
    _pixels: Vec<u32>,
    fb: Framebuffer,
}

impl Offscreen {
    fn new(width: usize, height: usize) -> Self {
        let mut pixels = vec![0u32; width * height];
        let ptr = pixels.as_mut_ptr() as *mut u8;
        // SAFETY: `pixels` is a 4-byte aligned allocation of `width * height`
        // u32s and lives as long as the Offscreen (the Vec address is stable
        // even when the Vec value itself is moved).
        let fb = unsafe { Framebuffer::new_ram(ptr, width, height, width, PixelFormat::Rgb32) }
            .expect("valid offscreen framebuffer");
        Self {
            _pixels: pixels,
            fb,
        }
    }

    fn non_background(&self, background: Color) -> usize {
        let mut count = 0;
        for y in 0..self.fb.height() as i32 {
            for x in 0..self.fb.width() as i32 {
                if self.fb.get_pixel(x, y).is_some_and(|c| c != background) {
                    count += 1;
                }
            }
        }
        count
    }

    fn count_in(&self, x0: i32, y0: i32, w: i32, h: i32, background: Color) -> usize {
        let mut count = 0;
        for y in y0..y0 + h {
            for x in x0..x0 + w {
                if self.fb.get_pixel(x, y).is_some_and(|c| c != background) {
                    count += 1;
                }
            }
        }
        count
    }
}

fn draw(app: &mut dyn App, width: usize, height: usize) -> Offscreen {
    let palette = Palette::dark();
    let mut off = Offscreen::new(width, height);
    app.draw(
        &mut off.fb,
        Rect::new(0, 0, width as i32, height as i32),
        &palette,
    );
    off
}

// ---------------------------------------------------------------------------

#[test]
fn sysinfo_rows_cover_all_expected_labels() {
    let app = SysInfoApp::new();
    let labels: Vec<&str> = app.rows().iter().map(|(label, _)| *label).collect();
    for expected in [
        "OS", "Kernel", "Arch", "CPU", "EL", "RAM", "Heap", "Uptime", "FS",
    ] {
        assert!(
            labels.contains(&expected),
            "missing label {expected}: {labels:?}"
        );
    }
    assert_eq!(app.title(), "sysinfo");
    assert_eq!(app.preferred_size(), (620, 380));
}

#[test]
fn sysinfo_draw_paints_logo_and_labels() {
    let mut app = SysInfoApp::new();
    let off = draw(&mut app, 620, 380);
    let background = Palette::dark().window;
    let painted = off.non_background(background);
    assert!(painted > 1_000, "only {painted} non-background pixels");

    // Every info row must contain glyph pixels in its label column.
    for (index, (label, _)) in app.rows().iter().enumerate() {
        let y = INFO_Y + index as i32 * ROW_STEP;
        let count = off.count_in(INFO_X, y, 80, 16, background);
        assert!(count > 0, "label {label} did not render any pixels");
    }
}

#[test]
fn sysinfo_refresh_advances_uptime() {
    let mut app = SysInfoApp::new();
    let uptime = |app: &SysInfoApp| {
        app.rows()
            .into_iter()
            .find(|(label, _)| *label == "Uptime")
            .map(|(_, value)| value)
            .expect("uptime row")
    };
    let before = uptime(&app);
    // The kernel sends F5 as `Key::F(5)`; `Key::Unknown` stays a fallback.
    assert_eq!(app.key(Key::F(5)), KeyOutcome::Handled);
    let after = uptime(&app);
    assert_ne!(before, after, "F5 did not refresh the uptime");
    assert!(after.contains("1.000 s"), "unexpected uptime {after}");
    assert_eq!(app.key(Key::Unknown), KeyOutcome::Handled);
    assert!(
        uptime(&app).contains("2.000 s"),
        "fallback refresh did not advance"
    );
    assert_eq!(app.key(Key::Char('x')), KeyOutcome::Ignored);
}

#[test]
fn sysinfo_clip_tiny_rectangles_without_panicking() {
    let palette = Palette::dark();
    let sizes = [(320, 200), (8, 16), (1, 1), (0, 0), (200, 120)];
    for (width, height) in sizes {
        let mut app = SysInfoApp::new();
        let mut off = Offscreen::new(320, 200);
        app.draw(&mut off.fb, Rect::new(0, 0, width, height), &palette);

        // A non-zero origin exercises the Canvas offset as well.
        app.draw(&mut off.fb, Rect::new(4, 6, width, height), &palette);
    }
}

#[test]
fn sysinfo_accepts_kernel_facts() {
    let mut app = SysInfoApp::new();
    let mut info = SysInfo::new();
    info.os = "rkos 9.9.9";
    info.cpu = "cortex-x9 (test)";
    info.heap_total_kib = 1024;
    info.heap_free_kib = 12;
    info.ram_mib = 128;
    info.set_fs(&RamFs::new());
    app.set_info(info);
    let rows = app.rows();
    let values: Vec<&str> = rows.iter().map(|(_, value)| value.as_str()).collect();
    assert!(values.contains(&"rkos 9.9.9"));
    assert!(values.contains(&"cortex-x9 (test)"));
    assert!(values.contains(&"128 MiB"));
    assert!(values.contains(&"1024 / 12 KiB"));
}
