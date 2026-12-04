//! Render a small desktop with mock apps into `crates/de/target/de-apps.ppm`
//! (1024x768, RGB).
//!
//! The real apps now live in `crates/apps/{terminal,sysinfo,files}` and are
//! either loaded from the initramfs or linked into the kernel; `rkos-de` only
//! owns the window manager. This example therefore uses mock apps and shows
//! the taskbar, window chrome and z-order.
//!
//! Run with `cargo run --example apps`. Convert to PNG with:
//!
//! ```sh
//! python3 - <<'PY'
//! import pathlib, struct, zlib
//! src = pathlib.Path("target/de-apps.ppm")
//! dst = pathlib.Path("target/de-apps.png")
//! data = src.read_bytes()
//! idx = 2
//! fields = []
//! while len(fields) < 3:
//!     while data[idx:idx+1].isspace():
//!         idx += 1
//!     start = idx
//!     while not data[idx:idx+1].isspace():
//!         idx += 1
//!     fields.append(int(data[start:idx]))
//! idx += 1
//! w, h, _ = fields
//! raw = b"".join(b"\x00" + data[idx + y*w*3: idx + (y+1)*w*3] for y in range(h))
//! def chunk(t, b):
//!     c = t + b
//!     return struct.pack(">I", len(b)) + c + struct.pack(">I", zlib.crc32(c) & 0xffffffff)
//! png = (b"\x89PNG\r\n\x1a\n"
//!        + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))
//!        + chunk(b"IDAT", zlib.compress(raw, 9))
//!        + chunk(b"IEND", b""))
//! dst.write_bytes(png)
//! PY
//! ```

use std::fs;
use std::path::PathBuf;

use rkos_de::app::{App, Canvas, Rect};
use rkos_de::theme::Palette;
use rkos_de::Desktop;
use rkos_gfx::{Framebuffer, PixelFormat};

const WIDTH: usize = 1024;
const HEIGHT: usize = 768;

struct MockApp {
    title: &'static str,
    lines: &'static [&'static str],
    tint: rkos_gfx::Color,
    size: (i32, i32),
}

impl App for MockApp {
    fn title(&self) -> &str {
        self.title
    }

    fn preferred_size(&self) -> (i32, i32) {
        self.size
    }

    fn draw(&mut self, fb: &mut Framebuffer, rect: Rect, palette: &Palette) {
        let mut canvas = Canvas::new(fb, rect);
        canvas.clear(palette.window);
        canvas.fill(0, 0, rect.w, 3, self.tint);
        canvas.text(8, 10, self.title, palette.accent);
        for (index, line) in self.lines.iter().enumerate() {
            canvas.text(8, 34 + index as i32 * 18, line, palette.text);
        }
        canvas.border(0, 0, rect.w, rect.h, palette.border);
    }
}

fn main() {
    let mut pixels = vec![0u32; WIDTH * HEIGHT];
    let ptr = pixels.as_mut_ptr() as *mut u8;
    // SAFETY: `pixels` is a 4-byte aligned allocation of WIDTH*HEIGHT u32s and
    // stays alive for the whole render.
    let mut fb = unsafe { Framebuffer::new_ram(ptr, WIDTH, HEIGHT, WIDTH, PixelFormat::Rgb32) }
        .expect("offscreen framebuffer");

    let mut desktop = Desktop::new();
    desktop.set_screen_size(WIDTH as i32, HEIGHT as i32);
    desktop.set_launchers(&[(1, "Terminal"), (2, "Sysinfo"), (3, "Dateien")]);
    desktop.set_clock("20:15");

    desktop.open_boxed(Box::new(MockApp {
        title: "terminal",
        lines: &[
            "rkos desktop terminal 0.2.0 (kernel)",
            "rkos> version",
            "rkos 0.2.0 (kernel)",
        ],
        tint: rkos_gfx::Color::hex(0x7ee787),
        size: (700, 420),
    }));
    desktop.open_boxed(Box::new(MockApp {
        title: "sysinfo",
        lines: &[
            "rkos systeminfo",
            "OS   : rkos 0.2.0",
            "Arch : aarch64",
            "RAM  : 4096 MiB",
        ],
        tint: rkos_gfx::Color::hex(0x41d7ff),
        size: (560, 320),
    }));
    desktop.open_boxed(Box::new(MockApp {
        title: "files",
        lines: &["Dateien  /", "bin/", "etc/", "home/"],
        tint: rkos_gfx::Color::hex(0xf0b72f),
        size: (420, 300),
    }));
    desktop.render(&mut fb);

    let ppm = PathBuf::from("target/de-apps.ppm");
    let mut out = Vec::with_capacity(WIDTH * HEIGHT * 3 + 32);
    out.extend_from_slice(format!("P6\n{WIDTH} {HEIGHT}\n255\n").as_bytes());
    for &pixel in &pixels {
        let r = (pixel >> 16) & 0xff;
        let g = (pixel >> 8) & 0xff;
        let b = pixel & 0xff;
        out.push(r as u8);
        out.push(g as u8);
        out.push(b as u8);
    }
    fs::write(&ppm, &out).expect("write PPM");
    println!("rendered {} ({} bytes)", ppm.display(), out.len());
}
