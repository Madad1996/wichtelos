//! Integration tests for the loadable files app (moved from rkos-de).
use rkos_app_files::FilesApp;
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

fn sample_fs() -> RamFs {
    let mut fs = RamFs::new();
    fs.mkdir("/home/docs").unwrap();
    fs.write("/home/readme.txt", b"hallo welt\nzeile zwei\n")
        .unwrap();
    fs.write("/home/docs/notiz.txt", b"inhalt der notiz\n")
        .unwrap();
    fs
}

#[test]
fn files_navigation_and_preview() {
    let mut app = FilesApp::with_fs(sample_fs());
    assert_eq!(app.cwd(), "/");
    assert_eq!(app.title(), "files");
    assert_eq!(app.preferred_size(), (560, 400));
    assert_eq!(app.entries().first().map(|e| e.name.as_str()), Some(".."));

    // Descend into /home.
    let home = app
        .entries()
        .iter()
        .position(|e| e.name == "home")
        .expect("home entry");
    for _ in 0..home {
        assert_eq!(app.key(Key::Down), KeyOutcome::Handled);
    }
    assert_eq!(app.selected_name(), Some("home"));
    assert_eq!(app.key(Key::Enter), KeyOutcome::Handled);
    assert_eq!(app.cwd(), "/home");
    assert_eq!(app.selected(), 0);
    assert_eq!(app.entries()[1].name, "docs");
    assert!(app.entries()[1].is_dir);
    // Directories are listed before files.
    let first_file = app.entries().iter().position(|e| !e.is_dir).unwrap();
    let last_dir = app.entries().iter().rposition(|e| e.is_dir).unwrap();
    assert!(last_dir < first_file, "directories are not sorted first");

    // Open a file.
    let readme = app
        .entries()
        .iter()
        .position(|e| e.name == "readme.txt")
        .expect("readme entry");
    for _ in 0..readme {
        app.key(Key::Down);
    }
    assert_eq!(app.selected_name(), Some("readme.txt"));
    assert_eq!(app.key(Key::Enter), KeyOutcome::Handled);
    assert_eq!(app.viewing(), Some("/home/readme.txt"));
    let lines = app.view_lines().expect("preview lines");
    assert!(
        lines.iter().any(|line| line.contains("hallo welt")),
        "{lines:?}"
    );

    // Esc returns to the list, Esc again is left to the WM.
    assert_eq!(app.key(Key::Escape), KeyOutcome::Handled);
    assert!(app.viewing().is_none());
    assert_eq!(app.key(Key::Escape), KeyOutcome::Ignored);

    // `..` (always the first row) returns to the root.
    for _ in 0..app.entries().len() {
        app.key(Key::Up);
    }
    assert_eq!(app.selected_name(), Some(".."));
    app.key(Key::Enter);
    assert_eq!(app.cwd(), "/");
}

/// Enter descends one level at a time; the synthetic `..` row goes back up.
#[test]
fn files_enter_nested_subfolder_and_back() {
    let mut app = FilesApp::with_fs(sample_fs());
    let select = |app: &mut FilesApp, name: &str| {
        for _ in 0..app.entries().len() {
            if app.selected_name() == Some(name) {
                return;
            }
            app.key(Key::Down);
        }
        panic!("entry {name:?} not in listing");
    };

    select(&mut app, "home");
    assert_eq!(app.key(Key::Enter), KeyOutcome::Handled);
    assert_eq!(app.cwd(), "/home");

    select(&mut app, "docs");
    assert_eq!(app.key(Key::Enter), KeyOutcome::Handled);
    assert_eq!(app.cwd(), "/home/docs");
    // The nested listing shows the file and `..` first.
    assert_eq!(app.entries().first().map(|e| e.name.as_str()), Some(".."));
    assert!(app
        .entries()
        .iter()
        .any(|e| e.name == "notiz.txt" && !e.is_dir));

    // `..` returns to /home, then to /.
    select(&mut app, "..");
    assert_eq!(app.key(Key::Enter), KeyOutcome::Handled);
    assert_eq!(app.cwd(), "/home");
    select(&mut app, "..");
    assert_eq!(app.key(Key::Enter), KeyOutcome::Handled);
    assert_eq!(app.cwd(), "/");
}

#[test]
fn files_selection_stays_in_bounds() {
    let mut app = FilesApp::with_fs(sample_fs());
    app.key(Key::Up);
    assert_eq!(app.selected(), 0);
    for _ in 0..100 {
        app.key(Key::Down);
    }
    assert!(app.selected() < app.entries().len());
    assert!(app.selected_entry().is_some());
    // Enter on a directory at the edge never panics.
    app.key(Key::Enter);
}

#[test]
fn files_draws_list_and_file_content() {
    let mut app = FilesApp::with_fs(sample_fs());
    let background = Palette::dark().window;
    let list = draw(&mut app, 560, 400);
    assert!(list.non_background(background) > 800, "file list is blank");

    // Open /home/readme.txt and render the preview.
    for _ in 0..app.entries().len() {
        if app.selected_name() == Some("home") {
            break;
        }
        app.key(Key::Down);
    }
    app.key(Key::Enter);
    for _ in 0..app.entries().len() {
        if app.selected_name() == Some("readme.txt") {
            break;
        }
        app.key(Key::Down);
    }
    app.key(Key::Enter);
    assert!(app.viewing().is_some());
    let preview = draw(&mut app, 560, 400);
    assert!(preview.non_background(background) > 800, "preview is blank");
    // Content starts at y = 8 + 28 (header/rule) and contains glyph pixels.
    assert!(
        preview.count_in(8, 36, 200, 16, background) > 0,
        "file content did not render"
    );
}

#[test]
fn files_preview_is_limited_to_twenty_rows_and_scrolls() {
    let mut fs = RamFs::new();
    let mut body = String::new();
    for line in 0..60 {
        body.push_str(&format!("zeile {line:02}\n"));
    }
    fs.write("/home/lang.txt", body.as_bytes()).unwrap();
    let mut app = FilesApp::with_fs(fs);
    for _ in 0..app.entries().len() {
        if app.selected_name() == Some("home") {
            break;
        }
        app.key(Key::Down);
    }
    app.key(Key::Enter);
    for _ in 0..app.entries().len() {
        if app.selected_name() == Some("lang.txt") {
            break;
        }
        app.key(Key::Down);
    }
    app.key(Key::Enter);
    assert_eq!(app.view_lines().map(|lines| lines.len()), Some(60));
    for _ in 0..100 {
        app.key(Key::Down);
    }
    let _ = draw(&mut app, 560, 400);
    assert!(
        app.view_scroll() <= 60 - 20,
        "preview scrolled past the last visible row: {}",
        app.view_scroll()
    );
}

#[test]
fn files_clip_tiny_rectangles_without_panicking() {
    let palette = Palette::dark();
    let sizes = [(320, 200), (8, 16), (1, 1), (0, 0), (200, 120)];
    for (width, height) in sizes {
        let mut files = FilesApp::with_fs(sample_fs());
        let mut off = Offscreen::new(320, 200);
        let rect = Rect::new(0, 0, width, height);
        files.draw(&mut off.fb, rect, &palette);

        let offset_rect = Rect::new(4, 6, width, height);
        files.draw(&mut off.fb, offset_rect, &palette);
    }
}
