//! Host tests for `Desktop::render_present` (double buffering lives in the DE).
//!
//! The tests run against offscreen `XRGB8888`/`Bgr32` framebuffers backed by a
//! `Vec<u8>`, exactly like the kernel's ramfb/GOP surfaces.

use rkos_de::cursor::{CURSOR_H, CURSOR_W};
use rkos_de::Desktop;
use rkos_gfx::{Framebuffer, PixelFormat};

/// Offscreen framebuffer backed by a `Vec<u8>`.
struct Screen {
    bytes: Vec<u8>,
    fb: Framebuffer,
}

impl Screen {
    fn new(width: usize, height: usize, format: PixelFormat) -> Self {
        let bpp = format.bytes_per_pixel();
        let mut bytes = vec![0u8; width * height * bpp];
        let ptr = bytes.as_mut_ptr();
        // SAFETY: the vector owns `width * height` pixels with the requested
        // format; it is moved into `Self` without reallocating its heap buffer.
        let fb = unsafe { Framebuffer::new_ram(ptr, width, height, width, format) }
            .expect("valid framebuffer geometry");
        Self { bytes, fb }
    }

    fn snapshot(&self) -> Vec<u8> {
        self.bytes.clone()
    }
}

fn full_bytes(width: usize, height: usize) -> u32 {
    (width * height * 4) as u32
}

#[test]
fn first_frame_is_full() {
    let mut desktop = Desktop::new();
    desktop.set_screen_size(320, 200);
    let mut screen = Screen::new(320, 200, PixelFormat::Rgb32);

    let copied = desktop.render_present(&mut screen.fb, true);

    assert_eq!(copied, full_bytes(320, 200));
    // The desktop actually painted something (background/taskbar/cursor).
    assert!(screen.bytes.iter().any(|&byte| byte != 0));
}

#[test]
fn second_present_is_idempotent() {
    let mut desktop = Desktop::new();
    desktop.set_screen_size(320, 200);
    let mut screen = Screen::new(320, 200, PixelFormat::Rgb32);

    assert_eq!(
        desktop.render_present(&mut screen.fb, true),
        full_bytes(320, 200)
    );
    let before = screen.snapshot();

    let copied = desktop.render_present(&mut screen.fb, true);

    assert_eq!(copied, 0, "an unchanged frame must not copy any bytes");
    assert_eq!(
        screen.bytes, before,
        "an unchanged frame must be byte-identical"
    );
}

#[test]
fn row_diff_copies_only_the_cursor_rows() {
    const WIDTH: usize = 1024;
    const HEIGHT: usize = 768;
    let mut desktop = Desktop::new();
    desktop.set_screen_size(WIDTH as i32, HEIGHT as i32);
    let mut screen = Screen::new(WIDTH, HEIGHT, PixelFormat::Rgb32);

    assert_eq!(
        desktop.render_present(&mut screen.fb, true),
        full_bytes(WIDTH, HEIGHT)
    );
    let before = screen.snapshot();

    // Move the pointer from its initial (0, 0) far to the right/down.
    assert!(desktop.set_cursor(700, 300));
    let copied = desktop.render_present(&mut screen.fb, true);
    let after = screen.snapshot();

    // A cursor move must be a tiny present, not a full frame.
    assert!(copied > 0, "the cursor move must change pixels");
    assert!(
        (copied as usize) < (WIDTH * HEIGHT * 4) / 1000,
        "present copied {copied} bytes, expected < 0.1 % of the frame"
    );

    // The row spans contain a few transparent cursor cells (the arrow has
    // one-pixel gaps), so the copy is at most a handful of pixels larger than
    // the number of changed pixels - but never a different, larger area.
    let changed = before
        .chunks_exact(4)
        .zip(after.chunks_exact(4))
        .filter(|(a, b)| a != b)
        .count();
    assert!(changed > 0);
    assert!(copied as usize >= changed * 4);
    assert!(
        copied as usize <= changed * 4 + 2 * CURSOR_H as usize * 4 * 4,
        "row spans copied {} bytes for {} changed pixels",
        copied,
        changed
    );

    // Everything outside the old and the new cursor rectangle is untouched.
    // The arrow draws a one-pixel drop shadow down-right, so the dirty extent
    // is one pixel larger than the bitmap in both directions.
    let cursor_w = CURSOR_W as usize + 1;
    let cursor_h = CURSOR_H as usize + 1;
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let in_old = x < cursor_w && y < cursor_h;
            let in_new = x >= 700 && x < 700 + cursor_w && y >= 300 && y < 300 + cursor_h;
            if in_old || in_new {
                continue;
            }
            let offset = (y * WIDTH + x) * 4;
            assert_eq!(
                &before[offset..offset + 4],
                &after[offset..offset + 4],
                "pixel ({x},{y}) changed outside the cursor rectangles"
            );
        }
    }
}

#[test]
fn bgr32_falls_back_to_direct_full_frames() {
    let mut desktop = Desktop::new();
    desktop.set_screen_size(320, 200);
    let mut screen = Screen::new(320, 200, PixelFormat::Bgr32);

    let first = desktop.render_present(&mut screen.fb, true);
    assert_eq!(first, full_bytes(320, 200));
    assert!(screen.bytes.iter().any(|&byte| byte != 0));

    // Without a compositor every present is a full direct frame, even when
    // nothing changed in between.
    let second = desktop.render_present(&mut screen.fb, true);
    assert_eq!(second, full_bytes(320, 200));
}

#[test]
fn new_target_forces_a_full_frame() {
    let mut desktop = Desktop::new();
    desktop.set_screen_size(320, 200);
    let mut first = Screen::new(320, 200, PixelFormat::Rgb32);
    let mut second = Screen::new(320, 200, PixelFormat::Rgb32);

    assert_eq!(
        desktop.render_present(&mut first.fb, true),
        full_bytes(320, 200)
    );
    // A different frontbuffer cannot be row-diffed against the previous one.
    assert_eq!(
        desktop.render_present(&mut second.fb, true),
        full_bytes(320, 200)
    );
    // The second surface got the complete frame, not black leftovers.
    assert_eq!(first.bytes.len(), second.bytes.len());
    assert!(second.bytes.iter().any(|&byte| byte != 0));
}
