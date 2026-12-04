//! Render a live window-resize gesture into `target/de-window-resize.ppm`.
//!
//! ```text
//! cd crates/de && cargo run --example window_resize
//! ```
//!
//! The frame shows the terminal window during a bottom-right corner drag: the
//! accent lines mark the active edges, the corner grip is visible and the
//! pointer uses the diagonal resize shape. The second window stays untouched.

use std::path::PathBuf;

use rkos_de::app::{App, Canvas, Rect};
use rkos_de::theme::Palette;
use rkos_de::wm::Desktop;
use rkos_gfx::{Color, Framebuffer, PixelFormat};

struct DemoApp {
    title: &'static str,
    size: (i32, i32),
    lines: &'static [&'static str],
}

impl App for DemoApp {
    fn title(&self) -> &str {
        self.title
    }

    fn preferred_size(&self) -> (i32, i32) {
        self.size
    }

    fn draw(&mut self, fb: &mut Framebuffer, rect: Rect, palette: &Palette) {
        let mut canvas = Canvas::new(fb, rect);
        canvas.clear(palette.window);
        canvas.text(12, 10, self.title, palette.accent);
        let mut y = 34;
        for line in self.lines {
            if y + 16 > rect.h {
                break;
            }
            canvas.text(12, y, line, palette.text);
            y += 18;
        }
    }
}

fn main() {
    let (width, height) = (1024usize, 768usize);
    let mut pixels = vec![0u32; width * height];
    let ptr = pixels.as_mut_ptr() as *mut u8;
    // SAFETY: the Vec owns `width * height` u32s and outlives the framebuffer.
    let mut fb = unsafe { Framebuffer::new_ram(ptr, width, height, width, PixelFormat::Rgb32) }
        .expect("offscreen framebuffer");

    let mut desktop = Desktop::new();
    desktop.set_screen_size(width as i32, height as i32);
    desktop.set_launchers(&[
        (1, "Terminal"),
        (2, "Sysinfo"),
        (3, "Dateien"),
        (4, "GameBoy"),
        (5, "Einstellungen"),
        (6, "Editor"),
    ]);
    desktop.set_clock("20:15");

    let terminal = desktop.open(DemoApp {
        title: "terminal",
        size: (600, 340),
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
    });
    let second = desktop.open(DemoApp {
        title: "sysinfo",
        size: (360, 240),
        lines: &[
            "arch      aarch64",
            "kernel    rkos 0.2.0",
            "screen    1024x768 XRGB8888",
            "windows   2",
            "theme     orchis-dark",
        ],
    });
    desktop.set_window_rect(terminal, Rect::new(100, 96, 620, 380));
    desktop.set_window_rect(second, Rect::new(660, 120, 340, 260));

    // Grab the bottom-right corner and drag it down-right: the window grows
    // live, the edges light up and the cursor keeps the diagonal shape.
    let rect = desktop.window(terminal).unwrap().rect;
    desktop.set_cursor(rect.right() - 3, rect.bottom() - 3);
    desktop.pointer_button(true, true, 1_000);
    desktop.pointer_move(150, 90);
    desktop.render_with_cursor(&mut fb);
    desktop.pointer_button(true, false, 1_010);

    let path = output_path("de-window-resize.ppm");
    match write_ppm(&fb, &path) {
        Ok(()) => println!("wrote {}", path.display()),
        Err(error) => {
            eprintln!("could not write {}: {error}", path.display());
            std::process::exit(1);
        }
    }
}

fn output_path(name: &str) -> PathBuf {
    let target = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target");
    let _ = std::fs::create_dir_all(&target);
    target.join(name)
}

fn write_ppm(fb: &Framebuffer, path: &std::path::Path) -> std::io::Result<()> {
    let (width, height) = (fb.width(), fb.height());
    let mut data = Vec::with_capacity(width * height * 3 + 32);
    data.extend_from_slice(format!("P6\n{width} {height}\n255\n").as_bytes());
    for y in 0..height as i32 {
        for x in 0..width as i32 {
            let color = fb.get_pixel(x, y).unwrap_or(Color::BLACK);
            data.push(color.r);
            data.push(color.g);
            data.push(color.b);
        }
    }
    std::fs::write(path, &data)
}
