//! Host tests for the jelly-wobble integration in the window manager.
//!
//! Rendering runs into an offscreen `XRGB8888` framebuffer exactly like the
//! kernel's backbuffer. The tests drive the public API only: a title bar drag
//! feeds the springs, `update_wobble` integrates, `render` shears the window.

use rkos_de::app::{App, Canvas, Rect};
use rkos_de::theme::Palette;
use rkos_de::Desktop;
use rkos_gfx::{Framebuffer, PixelFormat};

struct MockApp {
    size: (i32, i32),
}

impl MockApp {
    fn new() -> Self {
        Self { size: (320, 200) }
    }
}

impl App for MockApp {
    fn title(&self) -> &str {
        "Wobble"
    }

    fn preferred_size(&self) -> (i32, i32) {
        self.size
    }

    fn draw(&mut self, fb: &mut Framebuffer, rect: Rect, palette: &Palette) {
        Canvas::new(fb, rect).clear(palette.window);
        // Vertical stripes make a horizontal shift visible pixel by pixel.
        let mut x = rect.x;
        while x < rect.right() {
            fb.fill_rect(x, rect.y, 3, rect.h, palette.accent);
            x += 9;
        }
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

    fn snapshot(&self) -> Vec<u32> {
        self.backing.clone()
    }
}

fn open_desktop() -> (Desktop, Offscreen, Rect) {
    let mut desktop = Desktop::new();
    desktop.set_screen_size(800, 600);
    desktop.set_cursor_visible(false);
    desktop.open(MockApp::new());
    let rect = desktop.windows[0].rect;
    let screen = Offscreen::new(800, 600);
    (desktop, screen, rect)
}

fn settle(desktop: &mut Desktop) {
    for _ in 0..200 {
        if !desktop.update_wobble(16) {
            return;
        }
    }
    panic!("the wobble springs did not settle");
}

#[test]
fn wobble_shears_only_the_window_rows_and_settles_back() {
    let (mut desktop, mut screen, rect) = open_desktop();

    desktop.render(&mut screen.fb);
    let base = screen.snapshot();

    // Feed the springs the way a drag would, then take a mid-swing frame.
    desktop.windows[0].wobble.impulse(80.0);
    assert!(desktop.wobble_active());
    for _ in 0..5 {
        assert!(desktop.update_wobble(16));
    }
    desktop.render(&mut screen.fb);
    let shifted = screen.snapshot();

    // The painted window moved inside its rectangle and may overhang by the
    // row shift (the offscreen body is blitted shifted, clipped to the screen).
    let max_shift = (0..rect.h)
        .map(|row| desktop.windows[0].wobble.row_shift(row, rect.h))
        .max()
        .unwrap_or(0);
    let min_shift = (0..rect.h)
        .map(|row| desktop.windows[0].wobble.row_shift(row, rect.h))
        .min()
        .unwrap_or(0);
    let mut changed_inside = 0usize;
    let mut changed_outside = 0usize;
    for y in 0..600i32 {
        for x in 0..800i32 {
            let index = (y * 800 + x) as usize;
            if base[index] == shifted[index] {
                continue;
            }
            // The whole window including its shadow margin moves; allow the
            // band from the shifted margin to the shifted right edge, plus the
            // vacated strip inside it.
            const MARGIN: i32 = 16;
            let in_window = x >= rect.x - MARGIN + min_shift.min(0)
                && x < rect.right() + MARGIN + max_shift.max(0)
                && y >= rect.y - MARGIN
                && y < rect.bottom() + MARGIN;
            if in_window {
                changed_inside += 1;
            } else {
                changed_outside += 1;
            }
        }
    }
    assert!(changed_inside > 100, "only {changed_inside} pixels sheared");
    assert_eq!(
        changed_outside, 0,
        "pixels outside the window + shift band changed"
    );

    // The frame moves as one body with the client: near the (lagging) bottom
    // edge the left/right border strip must shear too, not just the client.
    let mut changed_frame = 0usize;
    for y in (rect.bottom() - 60).max(rect.y)..rect.bottom() {
        for x in rect.x..rect.right() {
            let in_left_border = x < rect.x + 3;
            let in_right_border = x >= rect.right() - 3;
            if !in_left_border && !in_right_border {
                continue;
            }
            let index = (y * 800 + x) as usize;
            if base[index] != shifted[index] {
                changed_frame += 1;
            }
        }
    }
    assert!(
        changed_frame > 20,
        "the window frame did not move with the client ({changed_frame} pixels)"
    );

    // After the springs rest the window is byte-identical to the base frame.
    settle(&mut desktop);
    assert!(desktop.windows[0].wobble.is_resting());
    assert!(!desktop.wobble_active());
    desktop.render(&mut screen.fb);
    assert_eq!(
        screen.snapshot(),
        base,
        "the settled window must match the pre-drag frame"
    );
}

#[test]
fn dragging_feeds_the_springs_and_set_wobble_off_disables_them() {
    let (mut desktop, _screen, rect) = open_desktop();
    let grab = (rect.x + 40, rect.y + 12);
    assert!(desktop.set_cursor(grab.0, grab.1));

    // Press on the title bar and drag right in a few steps.
    desktop.pointer_button(true, true, 0);
    for _ in 0..4 {
        desktop.pointer_move(12, 0);
    }
    assert!(
        desktop.windows[0].wobble.is_active(),
        "a title bar drag must feed the wobble springs"
    );
    desktop.pointer_button(true, false, 200);
    settle(&mut desktop);

    // `set_wobble_strength(0.0)` disables the effect in both directions.
    assert!(desktop.set_wobble_strength(0.0));
    assert!(!desktop.set_wobble_strength(0.0));
    assert!(!desktop.wobble_enabled());
    let moved = desktop.windows[0].rect;
    desktop.pointer_button(true, true, 400);
    for _ in 0..4 {
        desktop.pointer_move(12, 0);
    }
    desktop.pointer_button(true, false, 600);
    assert!(
        desktop.windows[0].wobble.is_resting(),
        "wobble=off must not feed the springs"
    );
    // The drag itself still worked.
    assert!(desktop.windows[0].rect.x > moved.x);
}

#[test]
fn offscreen_window_blit_keeps_frame_and_client_in_step() {
    use rkos_de::wobble::Wobble;
    use rkos_de::wm::{blit_wobble_rows, copy_wobble_backdrop, WOBBLE_SHADOW_MARGIN};

    const WIDTH: i32 = 400;
    const HEIGHT: i32 = 300;
    const BACKGROUND: u32 = 0x00_11_22_33;
    const FRAME: u32 = 0x00_ff_44_00;
    let rect = Rect::new(60, 50, 200, 160);
    let margin = WOBBLE_SHADOW_MARGIN;
    let outer = Rect::new(
        rect.x - margin,
        rect.y - margin,
        rect.w + 2 * margin,
        rect.h + 2 * margin,
    );

    // The backdrop is a per-pixel pattern, so the margin copy is checkable.
    let mut screen = Offscreen::new(WIDTH as usize, HEIGHT as usize);
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            screen.backing[(y * WIDTH + x) as usize] = (0x40_00_00 | ((y as u32) << 8) | x as u32)
                & 0x00_ff_ff_ff;
        }
    }
    let backdrop = screen.snapshot();

    // Offscreen window: the margin keeps the real backdrop, the inner rect is
    // the frame + client the WM painted.
    let mut off = Offscreen::new(outer.w as usize, outer.h as usize);
    copy_wobble_backdrop(&screen.fb, &mut off.fb, outer, rect);
    let width = rect.w as usize;
    let height = rect.h as usize;
    for row in 0..height {
        for column in 0..width {
            let in_frame = row < 3 || row >= height - 3 || column < 3 || column >= width - 3;
            off.backing[(row + margin as usize) * outer.w as usize + column + margin as usize] =
                if in_frame {
                    FRAME
                } else {
                    0x80_00_00 | ((row as u32) << 8) | column as u32
                };
        }
    }
    let body = off.snapshot();

    // The margin really contains the backdrop, not zeros.
    for (off_x, off_y) in [(0i32, 0i32), (margin, 0), (0, margin), (margin, rect.h + margin)] {
        let fb_x = outer.x + off_x;
        let fb_y = outer.y + off_y;
        assert_eq!(
            off.backing[(off_y as usize) * outer.w as usize + off_x as usize],
            backdrop[(fb_y * WIDTH + fb_x) as usize],
            "shadow margin ({off_x},{off_y}) must hold the backdrop"
        );
    }

    let mut wobble = Wobble::new();
    wobble.set_strength(5.0);
    wobble.impulse(100.0);
    for _ in 0..4 {
        wobble.update(0.016);
    }
    blit_wobble_rows(&mut screen.fb, outer, rect, &wobble, &body);
    let shifted = screen.snapshot();

    let mut checked_rows = 0;
    for row in 0..rect.h {
        let shift = wobble.row_shift(row, rect.h);
        if shift == 0 {
            continue;
        }
        checked_rows += 1;
        let y = rect.y + row;
        // (1) Frame and client pixels come from the same source row, so they
        // move by the same offset.
        for x in 0..rect.w {
            let target = rect.x + x + shift;
            if target < 0 || target >= WIDTH {
                continue;
            }
            assert_eq!(
                shifted[(y * WIDTH + target) as usize],
                body[(row + margin) as usize * outer.w as usize + (x + margin) as usize],
                "row {row} shift {shift}: frame/client must share the offset"
            );
        }
        // (2) The strip the shift vacated shows the backdrop, never the frame.
        let (strip_start, strip_len) = if shift > 0 {
            (rect.x, shift as usize)
        } else {
            (rect.right() + shift, (-shift) as usize)
        };
        let mut backdrop_pixels = 0usize;
        for x in strip_start..strip_start + strip_len as i32 {
            let pixel = shifted[(y * WIDTH + x) as usize];
            // No stale frame colour: the strip is the moving shadow and the
            // backdrop from the offscreen margin, never the old border.
            assert_ne!(pixel, FRAME, "row {row}: frame colour in the strip");
            if pixel == backdrop[(y * WIDTH + x) as usize] {
                backdrop_pixels += 1;
            }
        }
        // Beyond the shadow margin the strip is pure background.
        if strip_len as i32 > margin {
            assert!(
                backdrop_pixels > 0,
                "row {row}: strip of {strip_len} px shows no backdrop"
            );
        }
    }
    assert!(checked_rows > 50, "only {checked_rows} rows shifted");

    // (3) After reset the blit is a plain copy: deckungsgleich.
    wobble.reset();
    blit_wobble_rows(&mut screen.fb, outer, rect, &wobble, &body);
    let settled = screen.snapshot();
    for row in 0..rect.h {
        for column in 0..rect.w {
            let index = ((rect.y + row) * WIDTH + rect.x + column) as usize;
            let source = (row + margin) as usize * outer.w as usize + (column + margin) as usize;
            assert_eq!(settled[index], body[source], "settled ({column},{row})");
        }
    }
    // Margin pixels are the copied backdrop in both cases.
    assert_eq!(
        settled[((rect.y - margin) * WIDTH + rect.x - margin + 1) as usize],
        backdrop[((rect.y - margin) * WIDTH + rect.x - margin + 1) as usize]
    );
}

#[test]
fn squashed_blit_compresses_the_bottom_and_keeps_the_top() {
    use rkos_de::wobble::Wobble;
    use rkos_de::wm::{blit_wobble_rows, copy_wobble_backdrop, WOBBLE_SHADOW_MARGIN};

    const WIDTH: i32 = 400;
    const HEIGHT: i32 = 320;
    const BACKGROUND: u32 = 0x00_22_33_44;
    let rect = Rect::new(70, 40, 200, 200);
    let margin = WOBBLE_SHADOW_MARGIN;
    let outer = Rect::new(
        rect.x - margin,
        rect.y - margin,
        rect.w + 2 * margin,
        rect.h + 2 * margin,
    );

    let mut screen = Offscreen::new(WIDTH as usize, HEIGHT as usize);
    for pixel in screen.backing.iter_mut() {
        *pixel = BACKGROUND;
    }
    let mut off = Offscreen::new(outer.w as usize, outer.h as usize);
    copy_wobble_backdrop(&screen.fb, &mut off.fb, outer, rect);
    for row in 0..rect.h as usize {
        for column in 0..rect.w as usize {
            off.backing[(row + margin as usize) * outer.w as usize + column + margin as usize] =
                0x80_00_00 | ((row as u32) << 8) | column as u32;
        }
    }
    let body = off.snapshot();

    let mut wobble = Wobble::new();
    wobble.set_strength(5.0);
    wobble.collide(30.0);
    let fallback = screen.snapshot();
    let squash = wobble.vertical_offset();
    assert!(squash > 4.0, "expected a visible squash, got {squash}");

    blit_wobble_rows(&mut screen.fb, outer, rect, &wobble, &body);
    let shifted = screen.snapshot();

    // Top row: unchanged vertically (source row 0 of the window).
    let top_shift = wobble.row_shift(0, rect.h);
    let top = shifted[((rect.y) * WIDTH + rect.x + top_shift) as usize];
    let top_source = body[(margin as usize) * outer.w as usize + margin as usize];
    assert_eq!(top, top_source, "the top row must not move vertically");

    // Bottom rows: the last `squash` window rows are not painted any more, so
    // they still show the backdrop - the window visibly squashes.
    let first_skipped = rect.bottom() - squash.ceil() as i32;
    for y in first_skipped..rect.bottom() {
        let pixel = shifted[(y * WIDTH + rect.x) as usize];
        assert_eq!(pixel, BACKGROUND, "row {y}: bottom must show the taskbar");
    }

    // Nothing outside the outer rect (shifted) changed.
    let max_shift = (0..rect.h)
        .map(|row| wobble.row_shift(row, rect.h))
        .max()
        .unwrap_or(0);
    let min_shift = (0..rect.h)
        .map(|row| wobble.row_shift(row, rect.h))
        .min()
        .unwrap_or(0);
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let in_band = x >= outer.x + min_shift.min(0)
                && x < outer.right() + max_shift.max(0)
                && y >= outer.y
                && y < outer.bottom();
            if !in_band {
                assert_eq!(
                    shifted[(y * WIDTH + x) as usize],
                    fallback[(y * WIDTH + x) as usize],
                    "pixel ({x},{y}) outside the band"
                );
            }
        }
    }
}

#[test]
fn dragging_into_the_taskbar_squeezes_and_recovers() {
    let (mut desktop, _screen, rect) = open_desktop();
    let grab = (rect.x + 40, rect.y + 12);
    assert!(desktop.set_cursor(grab.0, grab.1));
    desktop.pointer_button(true, true, 0);
    // Push far down: the rect clamps at the taskbar, the overrun feeds the
    // vertical spring.
    for _ in 0..4 {
        desktop.pointer_move(0, 200);
    }
    assert!(
        desktop.windows[0].wobble.squash() > 0.0,
        "dragging into the taskbar must squash the window"
    );
    assert!(desktop.windows[0].wobble.vertical_offset() > 0.0);
    desktop.pointer_button(true, false, 400);
    settle(&mut desktop);
    assert!(desktop.windows[0].wobble.is_resting());
    assert_eq!(desktop.windows[0].wobble.squash(), 0.0);
}
