//! Render sample desktops into `target/de-wm.ppm` (Material) and
//! `target/system7.ppm` (1-bit System 7 look).
//!
//! ```text
//! cd crates/de && cargo run --example render
//! ```
//!
//! The PPM (binary P6, 1024x768) is the exact pixel output of
//! [`Desktop::render`] into an offscreen `XRGB8888` framebuffer, i.e. what the
//! kernel would blit to ramfb. Convert it with e.g.
//! `python3 -c "from PIL import Image; Image.open('target/de-wm.ppm').save('../build/de-wm.png')"`.

use std::path::PathBuf;

use rkos_de::app::{App, Canvas, KeyOutcome, Rect};
use rkos_de::theme::{self, Palette, Theme};
use rkos_de::wm::Desktop;
use rkos_gfx::{Color, Framebuffer, PixelFormat};
use rkos_terminal::Key;

const WIDTH: usize = 1024;
const HEIGHT: usize = 768;

/// A tiny stand-in for the real apps: title, preferred size and a few text
/// lines so the screenshot shows that apps really paint into their client rect.
struct DemoApp {
    title: &'static str,
    size: (i32, i32),
    heading: &'static str,
    lines: &'static [&'static str],
}

impl DemoApp {
    fn terminal() -> Self {
        Self {
            title: "terminal",
            size: (620, 400),
            heading: "rkos shell",
            lines: &[
                "rkos 0.1 - aarch64 (ramfb, 1024x768)",
                "$ uname -a",
                "rkos 0.1.0 aarch64-unknown-none",
                "$ ls /",
                "bin   dev   home   proc   sys   tmp",
                "$ cat /proc/uptime",
                "up 12s",
                "$ _",
            ],
        }
    }

    fn sysinfo() -> Self {
        Self {
            title: "sysinfo",
            size: (420, 300),
            heading: "system",
            lines: &[
                "arch      aarch64",
                "kernel    rkos 0.1.0",
                "screen    1024x768 XRGB8888",
                "windows   3",
                "focus     terminal",
                "clock     up 12s",
            ],
        }
    }

    fn files() -> Self {
        Self {
            title: "files",
            size: (480, 340),
            heading: "/ (ramfs)",
            lines: &[
                "bin/          dev/          home/",
                "proc/         sys/          tmp/",
                "readme.txt                148 B",
                "hello.txt                  42 B",
                "",
                "2 Verzeichnisse, 6 Dateien",
            ],
        }
    }
}

impl App for DemoApp {
    fn title(&self) -> &str {
        self.title
    }

    fn preferred_size(&self) -> (i32, i32) {
        self.size
    }

    fn draw(&mut self, fb: &mut Framebuffer, rect: Rect, palette: &Palette) {
        let palette = *palette;
        let mut canvas = Canvas::new(fb, rect);
        canvas.clear(palette.window);

        // App content heading (deliberately unlike the window chrome).
        canvas.text(10, 8, self.heading, palette.accent);
        canvas.fill(0, 27, rect.w, 1, palette.border);

        // Body lines.
        let mut y = 34;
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

        // Footer with a fake cursor, so the terminal looks alive.
        if rect.h >= 40 {
            canvas.fill(0, rect.h - 22, rect.w, 1, palette.border);
            canvas.text(10, rect.h - 18, "demo app - client area", palette.text_dim);
            if self.title == "terminal" {
                canvas.fill(10, rect.h - 6, 6, 2, palette.accent);
            }
        }
    }

    fn key(&mut self, key: Key) -> KeyOutcome {
        let _ = key;
        KeyOutcome::Ignored
    }

    fn resize(&mut self, _width: i32, _height: i32) {}
}

fn main() {
    let mut backing = vec![0u32; WIDTH * HEIGHT];
    let ptr = backing.as_mut_ptr() as *mut u8;
    // SAFETY: `backing` is 4-byte aligned, holds WIDTH * HEIGHT pixels and
    // outlives the framebuffer.
    let mut fb = unsafe { Framebuffer::new_ram(ptr, WIDTH, HEIGHT, WIDTH, PixelFormat::Rgb32) }
        .expect("valid framebuffer geometry");

    let mut desktop = Desktop::new();
    desktop.set_screen_size(WIDTH as i32, HEIGHT as i32);
    desktop.set_clock("20:15");
    let files = desktop.open(DemoApp::files());
    let sysinfo = desktop.open(DemoApp::sysinfo());
    let terminal = desktop.open(DemoApp::terminal());
    // A hand-placed cascade: the terminal is the active window on top.
    desktop.set_window_rect(files, Rect::new(600, 40, 400, 280));
    desktop.set_window_rect(sysinfo, Rect::new(40, 40, 400, 260));
    desktop.set_window_rect(terminal, Rect::new(120, 260, 620, 380));
    desktop.render(&mut fb);

    if let Err(error) = write_ppm(&fb, &output_path("de-wm.ppm")) {
        eprintln!("could not write de-wm.ppm: {error}");
        std::process::exit(1);
    }

    // Second frame: the kernel scenario - one terminal window maximized.
    let mut single = Desktop::new();
    single.set_screen_size(WIDTH as i32, HEIGHT as i32);
    single.set_clock("20:15");
    let only = single.open(DemoApp::terminal());
    single.maximize(only);
    single.render(&mut fb);
    if let Err(error) = write_ppm(&fb, &output_path("de-wm-terminal.ppm")) {
        eprintln!("could not write de-wm-terminal.ppm: {error}");
        std::process::exit(1);
    }

    // Third frame: the help overlay (F1), drawn on top of the desktop.
    single.toggle_help();
    single.render(&mut fb);
    if let Err(error) = write_ppm(&fb, &output_path("de-wm-help.ppm")) {
        eprintln!("could not write de-wm-help.ppm: {error}");
        std::process::exit(1);
    }

    // Fourth frame: the System 7 look with two windows and the start menu.
    theme::set_theme(Theme::from_name("system7", None, 10));
    let mut classic = Desktop::new();
    classic.set_screen_size(WIDTH as i32, HEIGHT as i32);
    classic.set_clock("18:09");
    classic.set_date("Do 03.12.");
    classic.set_launchers(&[
        (1, "Terminal"),
        (2, "Sysinfo"),
        (3, "Dateien"),
        (4, "GameBoy"),
    ]);
    let files = classic.open(DemoApp::files());
    let terminal = classic.open(DemoApp::terminal());
    classic.set_window_rect(files, Rect::new(60, 60, 440, 300));
    classic.set_window_rect(terminal, Rect::new(300, 260, 620, 380));
    classic.focus(terminal);
    classic.open_start_menu();
    classic.render(&mut fb);
    if let Err(error) = write_ppm(&fb, &output_path("system7.ppm")) {
        eprintln!("could not write system7.ppm: {error}");
        std::process::exit(1);
    }

    // Fifth frame: the double-line System 7 dialog with OK/Abbrechen.
    classic.show_dialog(
        "Hinweis",
        "System 7 aktiv.\nAlle Fenster sind schwarz-weiss.",
    );
    classic.render(&mut fb);
    if let Err(error) = write_ppm(&fb, &output_path("system7-dialog.ppm")) {
        eprintln!("could not write system7-dialog.ppm: {error}");
        std::process::exit(1);
    }
    theme::set_theme(Theme::default());
}

fn output_path(name: &str) -> PathBuf {
    let target = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target");
    let _ = std::fs::create_dir_all(&target);
    target.join(name)
}

fn write_ppm(fb: &Framebuffer, path: &std::path::Path) -> std::io::Result<()> {
    let width = fb.width();
    let height = fb.height();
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
    std::fs::write(path, &data)?;
    println!("wrote {} ({} bytes)", path.display(), data.len());
    Ok(())
}
