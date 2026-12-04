//! Render a desktop with a terminal mock and the mouse pointer at three
//! positions into `crates/de/target/de-mouse.ppm` (1024x768, binary P6).
//!
//! ```text
//! cd crates/de && cargo run --example mouse
//! ```
//!
//! The frame is the real [`Desktop::render_with_cursor`] output: the terminal
//! window, the taskbar and the pointer drawn last. The screenshot shows the
//! pointer at three stops of a small movement:
//!
//! 1. hovering the terminal's taskbar button (the button is brightened),
//! 2. over the `>` title bar button,
//! 3. in the client area with the short-lived click ring.
//!
//! Convert the PPM to PNG with:
//!
//! ```sh
//! python3 - <<'PY'
//! import pathlib, struct, zlib
//! src = pathlib.Path("target/de-mouse.ppm")
//! dst = pathlib.Path("target/de-mouse.png")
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
use rkos_de::cursor;
use rkos_de::theme::Palette;
use rkos_de::wm::Desktop;
use rkos_gfx::{Color, Framebuffer, PixelFormat};

const WIDTH: usize = 1024;
const HEIGHT: usize = 768;

/// A small terminal stand-in: title, shell prompt and a few output lines.
struct TerminalMock {
    size: (i32, i32),
    lines: &'static [&'static str],
}

impl TerminalMock {
    fn new() -> Self {
        Self {
            size: (700, 460),
            lines: &[
                "rkos 0.2.0 - aarch64 (ramfb, 1024x768)",
                "$ uname -a",
                "rkos 0.2.0 aarch64-unknown-none",
                "$ ls /",
                "bin   dev   home   proc   sys   tmp",
                "$ cat /proc/uptime",
                "up 12s",
                "$ _",
            ],
        }
    }
}

impl App for TerminalMock {
    fn title(&self) -> &str {
        "terminal"
    }

    fn preferred_size(&self) -> (i32, i32) {
        self.size
    }

    fn draw(&mut self, fb: &mut Framebuffer, rect: Rect, palette: &Palette) {
        let mut canvas = Canvas::new(fb, rect);
        canvas.clear(palette.window);
        canvas.text(10, 8, "rkos shell", palette.accent);
        canvas.fill(0, 27, rect.w, 1, palette.border);

        let mut y = 36;
        for line in self.lines {
            if y + 16 > rect.h {
                break;
            }
            let color = if line.starts_with('$') {
                palette.accent
            } else {
                palette.text
            };
            canvas.text(10, y, line, color);
            y += 18;
        }
    }
}

fn main() {
    let mut pixels = vec![0u32; WIDTH * HEIGHT];
    let ptr = pixels.as_mut_ptr() as *mut u8;
    // SAFETY: the Vec owns WIDTH * HEIGHT u32s and outlives the framebuffer.
    let mut fb = unsafe { Framebuffer::new_ram(ptr, WIDTH, HEIGHT, WIDTH, PixelFormat::Rgb32) }
        .expect("offscreen framebuffer");

    let mut desktop = Desktop::new();
    desktop.set_screen_size(WIDTH as i32, HEIGHT as i32);
    desktop.set_clock("20:15");
    let terminal = desktop.open(TerminalMock::new());
    desktop.set_window_rect(terminal, Rect::new(150, 90, 700, 500));

    // The real pointer frame: hover the terminal's taskbar button so the
    // screenshot also shows the hover highlight.
    desktop.set_cursor_visible(true);
    let button = desktop
        .taskbar_button_rect(terminal)
        .expect("the terminal has a taskbar button");
    desktop.set_cursor(button.x + 12, button.y + 8);
    desktop.render_with_cursor(&mut fb);

    // Two further stops of the same movement, drawn directly with the public
    // cursor module: the `>` title bar button and the client area with ring.
    let maximize = desktop
        .window(terminal)
        .expect("window is still open")
        .maximize_button_rect();
    cursor::draw(&mut fb, maximize.x + 3, maximize.y + 3, false);
    cursor::draw(&mut fb, 520, 400, true);

    let target = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target");
    if let Err(error) = fs::create_dir_all(&target) {
        eprintln!("cannot create {}: {error}", target.display());
        std::process::exit(1);
    }
    let path = target.join("de-mouse.ppm");
    if let Err(error) = write_ppm(&path, &fb) {
        eprintln!("cannot write {}: {error}", path.display());
        std::process::exit(1);
    }
    println!("wrote {} ({}x{})", path.display(), WIDTH, HEIGHT);
    println!("convert to PNG with the python snippet in examples/mouse.rs");
}

fn write_ppm(path: &PathBuf, fb: &Framebuffer) -> std::io::Result<()> {
    let width = fb.width() as i32;
    let height = fb.height() as i32;
    let mut out = Vec::with_capacity(fb.width() * fb.height() * 3 + 32);
    out.extend_from_slice(format!("P6\n{} {}\n255\n", fb.width(), fb.height()).as_bytes());
    for y in 0..height {
        for x in 0..width {
            let color = fb.get_pixel(x, y).unwrap_or(Color::BLACK);
            out.push(color.r);
            out.push(color.g);
            out.push(color.b);
        }
    }
    fs::write(path, out)
}
