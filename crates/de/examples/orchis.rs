//! Render the Orchis-inspired (Material) desktop look into
//! `target/de-orchis.ppm` and `target/de-orchis-small.ppm`.
//!
//! ```text
//! cd crates/de && cargo run --example orchis
//! ```
//!
//! The big frame shows two windows and the open start menu with the pointer
//! hovering the `Sysinfo` entry; the small one proves the same look on 320x200.
//! The colour scheme is inspired by the Orchis GTK theme (GPL-3.0); no Orchis
//! code, CSS or assets are used, only the general Material-Design idea.

use std::path::PathBuf;

use rkos_de::app::{App, Canvas, Rect};
use rkos_de::theme::Palette;
use rkos_de::wm::Desktop;
use rkos_gfx::{Color, Framebuffer, PixelFormat};

/// Entries the kernel installs (1 = terminal, 2 = sysinfo, 3 = files, 4 = GB).
const APPS: &[(u8, &str)] = &[
    (1, "Terminal"),
    (2, "Sysinfo"),
    (3, "Dateien"),
    (4, "GameBoy"),
    (5, "Einstellungen"),
    (6, "Editor"),
];

/// A stand-in app with a little content so the windows are not empty.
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
    render(1024, 768, true, "de-orchis.ppm");
    render(320, 200, false, "de-orchis-small.ppm");
}

fn render(width: usize, height: usize, hover: bool, name: &str) {
    let mut pixels = vec![0u32; width * height];
    let ptr = pixels.as_mut_ptr() as *mut u8;
    // SAFETY: the Vec owns `width * height` u32s and outlives the framebuffer.
    let mut fb = unsafe { Framebuffer::new_ram(ptr, width, height, width, PixelFormat::Rgb32) }
        .expect("offscreen framebuffer");

    let mut desktop = Desktop::new();
    desktop.set_screen_size(width as i32, height as i32);
    desktop.set_launchers(APPS);
    desktop.set_clock("20:15");

    let terminal = desktop.open(DemoApp {
        title: "terminal",
        size: (560, 340),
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
    let sysinfo = desktop.open(DemoApp {
        title: "sysinfo",
        size: (360, 240),
        lines: &[
            "arch      aarch64",
            "kernel    rkos 0.2.0",
            "screen    1024x768 XRGB8888",
            "windows   3",
            "theme     orchis-dark",
            "clock     up 12s",
        ],
    });
    desktop.set_window_rect(terminal, Rect::new(110, 96, 580, 380));
    desktop.set_window_rect(sysinfo, Rect::new(640, 300, 380, 280));

    desktop.open_start_menu();
    if hover {
        let row = desktop.launchers()[1].rect;
        desktop.set_cursor(row.x + row.w / 2, row.y + row.h / 2);
        desktop.render_with_cursor(&mut fb);
    } else {
        desktop.render(&mut fb);
    }

    let path = output_path(name);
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
