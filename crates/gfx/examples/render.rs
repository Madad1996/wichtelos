//! Host-side demo renderer for the `rkos-gfx` crate.
//!
//! ```text
//! cargo run --example render [output.ppm]
//! ```
//!
//! Renders a 640x480 "rkos graphics" poster into a binary PPM (P6) file,
//! default `target/render.ppm`. The same drawing code runs on the AArch64
//! kernel against the QEMU `ramfb` framebuffer.
use rkos_gfx::{BitmapFormat, Color, Framebuffer, PixelFormat};
use std::fs;
use std::path::Path;

const WIDTH: usize = 640;
const HEIGHT: usize = 480;

const BG_TOP: Color = Color::hex(0x0b1226);
const BG_BOTTOM: Color = Color::hex(0x01030a);
const PANEL: Color = Color::hex(0x0d1a2b);
const PANEL_BORDER: Color = Color::hex(0x24466b);
const GREEN: Color = Color::hex(0x3dff8b);
const CYAN: Color = Color::hex(0x41d7ff);
const MUTED: Color = Color::hex(0x8ba3bf);
const WHITE: Color = Color::hex(0xf2f7ff);

fn main() {
    let out = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "target/render.ppm".to_string());

    let mut backing = vec![0u32; WIDTH * HEIGHT];
    let ptr = backing.as_mut_ptr() as *mut u8;
    // SAFETY: `backing` is 4-byte aligned, holds WIDTH*HEIGHT u32 pixels and
    // outlives the framebuffer.
    let mut fb = unsafe { Framebuffer::new_ram(ptr, WIDTH, HEIGHT, WIDTH, PixelFormat::Rgb32) }
        .expect("valid framebuffer geometry");

    render(&mut fb);

    let ppm = to_ppm(&fb);
    if let Some(parent) = Path::new(&out).parent() {
        let _ = fs::create_dir_all(parent);
    }
    fs::write(&out, &ppm).expect("write PPM");

    println!(
        "rkos-gfx example: wrote {out} ({}x{}, {} bytes)",
        WIDTH,
        HEIGHT,
        ppm.len()
    );
    println!("convert it with e.g. `magick {out} render.png` or open it in any PPM viewer");
}

fn render(fb: &mut Framebuffer) {
    draw_background(fb);
    draw_logo(fb);
    draw_header(fb);
    draw_info_panel(fb);
    draw_pattern_panel(fb);
    draw_color_bars(fb);
    draw_bitmap_sample(fb);
    fb.draw_text(
        32,
        446,
        "framebuffer | text | shapes | bitmaps | clipping-safe",
        MUTED,
    );
}

fn draw_background(fb: &mut Framebuffer) {
    for y in 0..HEIGHT as i32 {
        let t = (y as u32 * 255) / HEIGHT as u32;
        let lerp =
            |a: u8, b: u8| -> u8 { (a as i32 + ((b as i32 - a as i32) * t as i32) / 255) as u8 };
        let c = Color::rgb(
            lerp(BG_TOP.r, BG_BOTTOM.r),
            lerp(BG_TOP.g, BG_BOTTOM.g),
            lerp(BG_TOP.b, BG_BOTTOM.b),
        );
        fb.fill_rect(0, y, WIDTH as i32, 1, c);
    }

    // Subtle grid in the upper right.
    for x in (400..640).step_by(24) {
        fb.draw_line(x, 0, x, 150, Color::hex(0x10203a));
    }
    for y in (0..150).step_by(24) {
        fb.draw_line(400, y, 639, y, Color::hex(0x10203a));
    }
}

fn draw_logo(fb: &mut Framebuffer) {
    // Diamond logo made from lines, with an inner glowing diamond.
    let cx = 64;
    let cy = 64;
    let r = 36;
    let points = [(cx, cy - r), (cx + r, cy), (cx, cy + r), (cx - r, cy)];
    for i in 0..4 {
        let (x0, y0) = points[i];
        let (x1, y1) = points[(i + 1) % 4];
        fb.draw_line(x0, y0, x1, y1, GREEN);
    }
    for i in 0..4 {
        let (x0, y0) = points[i];
        let (x1, y1) = points[(i + 1) % 4];
        let mx = (x0 + x1) / 2;
        let my = (y0 + y1) / 2;
        fb.draw_line(mx, my, cx, cy, CYAN);
    }
    fb.draw_circle(cx, cy, 10, GREEN);
    fb.draw_circle(cx, cy, 18, Color::hex(0x1e9c68));
}

fn draw_header(fb: &mut Framebuffer) {
    // The scale-5 title: 4 * 8 * 5 = 160 px wide, 80 px tall.
    fb.draw_text_scaled(116, 28, "rkos", GREEN, 5, None);
    fb.draw_text_scaled(120, 112, "graphics stack", CYAN, 2, None);
    fb.draw_line(32, 150, 607, 150, Color::hex(0x2a4b6d));
}

fn draw_info_panel(fb: &mut Framebuffer) {
    let x = 32;
    let y = 166;
    let w = 280;
    let h = 210;
    fb.fill_rect(x, y, w, h, PANEL);
    stroke_rect(fb, x, y, w, h, PANEL_BORDER);
    fb.fill_rect(x + 1, y + 1, w - 2, 24, Color::hex(0x17314d));
    fb.draw_text(x + 10, y + 5, "FRAMEBUFFER", GREEN);

    let lines = [
        ("size", "640 x 480"),
        ("format", "XRGB8888"),
        ("backend", "ramfb / fw_cfg"),
        ("font", "8x16 ASCII"),
        ("renderer", "rkos-gfx"),
    ];
    let mut ty = y + 40;
    for (key, value) in lines {
        fb.draw_text(x + 12, ty, key, MUTED);
        fb.draw_text(x + 108, ty, value, WHITE);
        ty += 26;
    }
    fb.draw_text(x + 12, y + h - 30, "clipping: never panics", MUTED);
}

fn draw_pattern_panel(fb: &mut Framebuffer) {
    let x = 336;
    let y = 166;
    let w = 272;
    let h = 210;
    fb.fill_rect(x, y, w, h, PANEL);
    stroke_rect(fb, x, y, w, h, PANEL_BORDER);

    // Checkerboard.
    let cell = 14;
    let colors = [Color::hex(0x102238), Color::hex(0x162f4a)];
    let cols = w / cell;
    let rows = h / cell;
    for row in 0..rows {
        for col in 0..cols {
            if (row + col) % 2 == 0 {
                fb.fill_rect(
                    x + col * cell,
                    y + row * cell,
                    cell,
                    cell,
                    colors[(((row + col) / 2) % 2) as usize],
                );
            }
        }
    }

    // Concentric circles and diagonals on top.
    let cx = x + w / 2;
    let cy = y + h / 2;
    for (radius, color) in [(28, CYAN), (54, GREEN), (80, Color::hex(0x8a5cff))] {
        fb.draw_circle(cx, cy, radius, color);
    }
    fb.draw_line(x + 6, y + 6, x + w - 6, y + h - 6, Color::hex(0xff5c8a));
    fb.draw_line(x + w - 6, y + 6, x + 6, y + h - 6, Color::hex(0xffc857));

    // Bounding box for the pattern.
    stroke_rect(fb, x + 4, y + 4, w - 8, h - 8, Color::hex(0x3a628a));
}

fn draw_color_bars(fb: &mut Framebuffer) {
    let y = 396;
    let bars = [
        Color::hex(0xff4d4d),
        Color::hex(0xff9f43),
        Color::hex(0xffe66d),
        Color::hex(0x3dff8b),
        Color::hex(0x41d7ff),
        Color::hex(0x5c7cff),
        Color::hex(0xb06bff),
        Color::hex(0xff6bd6),
    ];
    let bar_w = WIDTH as i32 / bars.len() as i32;
    for (i, color) in bars.iter().enumerate() {
        fb.fill_rect(i as i32 * bar_w, y, bar_w, 28, *color);
    }
    fb.draw_text(32, 379, "palette / gradient / primitives", MUTED);
}

fn draw_bitmap_sample(fb: &mut Framebuffer) {
    // 16x16 RGBA bitmap: a small alpha-blended checkerboard swatch.
    let mut data = Vec::with_capacity(16 * 16 * 4);
    for y in 0..16usize {
        for x in 0..16usize {
            let on = (x / 4 + y / 4) % 2 == 0;
            if on {
                data.extend_from_slice(&[0x41, 0xd7, 0xff, 0xff]);
            } else {
                data.extend_from_slice(&[0x3d, 0xff, 0x8b, 0x80]);
            }
        }
    }
    fb.draw_bitmap(560, 40, 16, 16, &data, BitmapFormat::Rgba8888);
    fb.draw_text(560, 62, "rgba", MUTED);
}

fn stroke_rect(fb: &mut Framebuffer, x: i32, y: i32, w: i32, h: i32, color: Color) {
    fb.fill_rect(x, y, w, 1, color);
    fb.fill_rect(x, y + h - 1, w, 1, color);
    fb.fill_rect(x, y, 1, h, color);
    fb.fill_rect(x + w - 1, y, 1, h, color);
}

fn to_ppm(fb: &Framebuffer) -> Vec<u8> {
    let mut out = Vec::with_capacity(WIDTH * HEIGHT * 3 + 32);
    out.extend_from_slice(format!("P6\n{} {}\n255\n", fb.width(), fb.height()).as_bytes());
    for y in 0..fb.height() as i32 {
        for x in 0..fb.width() as i32 {
            let c = fb.get_pixel(x, y).unwrap_or(Color::BLACK);
            out.push(c.r);
            out.push(c.g);
            out.push(c.b);
        }
    }
    out
}
