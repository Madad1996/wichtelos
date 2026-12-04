//! Integration tests for the loadable terminal app (moved from rkos-de).
use rkos_app_terminal::TerminalApp;
use rkos_de::app::{App, KeyOutcome, Rect};
use rkos_de::theme::Palette;
use rkos_gfx::{Color, Framebuffer, PixelFormat};
use rkos_terminal::{Key, ShellContext};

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

fn terminal() -> TerminalApp {
    let mut ctx = ShellContext::new(0, String::new());
    ctx.version = "0.2.0 (kernel)";
    TerminalApp::new(ctx)
}

// ---------------------------------------------------------------------------
// Terminal
// ---------------------------------------------------------------------------

#[test]
fn terminal_leaves_window_manager_shortcuts_alone() {
    let mut app = terminal();
    assert_eq!(app.key(Key::Tab), KeyOutcome::Ignored);
    assert_eq!(app.key(Key::CtrlD), KeyOutcome::Ignored);
    assert_eq!(app.key(Key::Unknown), KeyOutcome::Ignored);
    // Function keys belong to the WM/kernel (F1 help, F2..F4 apps), not to the
    // terminal input line.
    assert_eq!(app.key(Key::F(1)), KeyOutcome::Ignored);
    assert_eq!(app.key(Key::F(5)), KeyOutcome::Ignored);
    // Typing still goes to the terminal.
    assert_eq!(app.key(Key::Char('x')), KeyOutcome::Handled);
    assert_eq!(app.input(), "x");
}

#[test]
fn terminal_starts_ready_with_prompt() {
    let app = terminal();
    assert!(app.is_ready());
    assert!(app.screen_text().contains("rkos> "));
    assert_eq!(app.preferred_size(), (980, 700));
    assert_eq!(app.title(), "terminal");
}

#[test]
fn terminal_consumes_raw_key_events() {
    let mut app = terminal();
    for ch in "version".chars() {
        assert_eq!(app.key(Key::Char(ch)), KeyOutcome::Handled);
    }
    assert_eq!(app.key(Key::Enter), KeyOutcome::Handled);
    assert!(app.screen_text().contains("rkos 0.2.0 (kernel)"));

    for ch in "ls".chars() {
        app.key(Key::Char(ch));
    }
    app.key(Key::Enter);
    assert!(app.screen_text().contains("home/"));

    app.key(Key::Char('x'));
    assert_eq!(app.input(), "x");
    assert_eq!(app.key(Key::Backspace), KeyOutcome::Handled);
    assert_eq!(app.input(), "");
    assert_eq!(app.key(Key::Interrupt), KeyOutcome::Handled);
    assert!(app.screen_text().contains("^C"));
}

#[test]
fn terminal_version_command_prints_version() {
    let mut app = terminal();
    app.feed_text("version\r");
    let text = app.screen_text();
    assert!(
        text.contains("rkos 0.2.0 (kernel)"),
        "missing version:\n{text}"
    );
    assert!(
        text.contains("Rust OS fuer AArch64"),
        "missing platform line:\n{text}"
    );
    assert!(text.contains("aarch64"), "missing architecture:\n{text}");
    // The prompt is redrawn after the command.
    assert!(text.ends_with("rkos> "), "prompt not redrawn:\n{text}");
}

#[test]
fn terminal_help_command_lists_commands() {
    let mut app = terminal();
    app.feed_text("help\r");
    let text = app.screen_text();
    assert!(
        text.contains("rkos Shell - Kommandos (alphabetisch):"),
        "{text}"
    );
    assert!(text.contains("cat"), "{text}");
    assert!(text.contains("version"), "{text}");
    assert!(text.contains("Tipp: 'help KOMMANDO'"), "{text}");
}

#[test]
fn terminal_ls_lists_the_ramfs() {
    let mut app = terminal();
    app.feed_text("ls\r");
    let text = app.screen_text();
    assert!(text.contains("home/"), "missing home/:\n{text}");
    assert!(text.contains("tmp/"), "missing tmp/:\n{text}");
    assert!(text.contains("bin/"), "missing bin/:\n{text}");
}

#[test]
fn terminal_backspace_edits_the_input_line() {
    let mut app = terminal();
    app.feed_text("helx");
    app.feed_text("\u{8}");
    assert_eq!(app.input(), "hel");
    app.feed_text("p\r");
    let text = app.screen_text();
    assert!(text.contains("rkos Shell - Kommandos"), "{text}");
    assert!(!text.contains("helx: command not found"), "{text}");
    assert_eq!(app.input(), "");
}

#[test]
fn terminal_ctrl_c_discards_the_line() {
    let mut app = terminal();
    app.feed_text("echo das-waere-ausgegeben");
    app.feed_text("\u{3}");
    assert_eq!(app.input(), "");
    assert!(app.screen_text().contains("^C"));
    assert!(!app.screen_text().contains("das-waere-ausgegeben\r\n"));

    // The shell still works afterwards.
    app.feed_text("version\r");
    assert!(app.screen_text().contains("rkos 0.2.0 (kernel)"));
}

#[test]
fn terminal_ctrl_l_clears_the_grid() {
    let mut app = terminal();
    app.feed_text("version\r");
    assert!(app.screen_text().contains("rkos 0.2.0 (kernel)"));
    app.feed_text("\u{c}");
    assert_eq!(app.screen_text(), "rkos> ");
    assert_eq!(app.input(), "");
}

#[test]
fn terminal_supports_ansi_clear_erase_and_cursor_moves() {
    let mut app = terminal();
    // Clear screen and home, print text, erase to end of line.
    app.feed_output("\x1b[2J\x1b[Habc\x1b[K");
    assert_eq!(app.screen_text(), "abc");

    // Cursor left twice, overwrite, then right and append.
    app.feed_output("\x1b[D\x1b[DX");
    assert_eq!(app.screen_text(), "aXc");
    app.feed_output("\x1b[CY");
    assert_eq!(app.screen_text(), "aXcY");

    // Erase whole line, then write again.
    app.feed_output("\x1b[2K\rZ");
    assert_eq!(app.screen_text(), "Z");

    // Unknown sequences (including private modes) are ignored instead of
    // printing garbage.
    app.feed_output("\x1b[1;31m!\x1b[0m");
    assert_eq!(app.screen_text(), "Z!");
    app.feed_output("\x1b[?25l?\x1b[?25h");
    assert_eq!(app.screen_text(), "Z!?");
}

#[test]
fn terminal_wraps_at_one_hundred_columns() {
    let mut app = terminal();
    app.feed_output("\x1b[2J\x1b[H");
    let long: String = "x".repeat(105);
    app.feed_output(&long);
    let lines = app.grid_lines();
    // 105 chars fill the first row and spill five into the second.
    assert_eq!(lines[0].chars().count(), 100);
    assert!(lines[1].starts_with("xxxxx"));
}

#[test]
fn terminal_scrollback_is_bounded_and_keeps_the_tail() {
    let mut app = terminal();
    for i in 0..260 {
        app.feed_text(&format!("echo zeile{i:03}\r"));
    }
    let text = app.screen_text();
    assert!(text.contains("zeile259"), "tail missing");
    assert!(!text.contains("zeile000"), "oldest rows should be dropped");
    assert!(
        app.line_count() <= 230,
        "scrollback grew to {} rows",
        app.line_count()
    );
    assert!(app.line_count() >= 200, "too few rows kept");
    assert!(app.screen_text().is_ascii());
}

#[test]
fn terminal_draw_puts_glyphs_on_the_framebuffer() {
    let mut app = terminal();
    app.feed_text("version\r");
    let off = draw(&mut app, 980, 700);
    let background = Palette::dark().window;
    let painted = off.non_background(background);
    assert!(painted > 1_000, "only {painted} non-background pixels");
    // The cursor underscore is drawn in the accent colour.
    let accent = Palette::dark().accent;
    let mut cursor = 0;
    for y in 0..700 {
        for x in 0..980 {
            if off.fb.get_pixel(x, y) == Some(accent) {
                cursor += 1;
            }
        }
    }
    assert!(cursor >= 8, "cursor underscore missing");
}

#[test]
fn terminal_draw_clips_tiny_rectangles() {
    let sizes = [(320, 200), (8, 16), (1, 1), (0, 0), (3, 4)];
    for (width, height) in sizes {
        let mut app = terminal();
        app.feed_text("version\rhelp\rls\r");
        let palette = Palette::dark();
        let mut off = Offscreen::new(320, 200);
        let rect = Rect::new(0, 0, width, height);
        app.draw(&mut off.fb, rect, &palette);
    }
}

#[test]
fn set_data_installs_the_initramfs_as_read_only_root() {
    // Keep the archive alive for the whole test: the app borrows it as
    // `'static` (the kernel's real initramfs also lives for the whole boot).
    let image = rkos_initramfs::build(&[
        rkos_initramfs::ArchiveEntry::executable("bin/busybox", b"busybox"),
        rkos_initramfs::ArchiveEntry::executable("bin/hello", b"hello"),
        rkos_initramfs::ArchiveEntry::file("etc/motd", b"welcome\n"),
    ]);
    let mut app = terminal();
    app.set_data(&image);
    app.feed_text("ls /bin\r");
    let text = app.screen_text();
    assert!(text.contains("busybox"), "missing busybox:\n{text}");
    assert!(text.contains("hello"), "missing hello:\n{text}");
    app.feed_text("cat /etc/motd\r");
    assert!(
        app.screen_text().contains("welcome"),
        "cat did not read initramfs"
    );
    // Writing into the read-only initramfs must be rejected by the shell.
    app.feed_text("touch /etc/motd\r");
    assert!(
        app.screen_text().contains("read-only"),
        "write to initramfs was not rejected:\n{}",
        app.screen_text()
    );
}

#[test]
fn page_up_scrolls_the_scrollback_by_one_page() {
    let mut app = terminal();
    for i in 0..60 {
        app.feed_output(&format!("zeile{i:02}\r\n"));
    }
    assert_eq!(app.scroll(), 0);
    assert!(app.view_text().contains("zeile59"));

    assert_eq!(app.key(Key::PageUp), KeyOutcome::Handled);
    assert_eq!(app.scroll(), app.view_rows());
    let scrolled = app.view_text();
    assert!(
        !scrolled.contains("zeile59"),
        "tail still visible: {scrolled:?}"
    );
    assert!(scrolled.contains("zeile0"), "older rows missing");

    assert_eq!(app.key(Key::PageDown), KeyOutcome::Handled);
    assert_eq!(app.scroll(), 0);
    assert!(app.view_text().contains("zeile59"));
}

#[test]
fn page_up_clamps_at_the_oldest_scrollback_row() {
    let mut app = terminal();
    for i in 0..80 {
        app.feed_output(&format!("zeile{i:02}\r\n"));
    }
    for _ in 0..10 {
        app.key(Key::PageUp);
    }
    let max_scroll = app.line_count().saturating_sub(app.view_rows());
    assert_eq!(app.scroll(), max_scroll);
    // Further PageUp keeps the offset.
    app.key(Key::PageUp);
    assert_eq!(app.scroll(), max_scroll);
}

#[test]
fn typing_or_new_output_returns_to_the_live_view() {
    let mut app = terminal();
    for i in 0..60 {
        app.feed_output(&format!("zeile{i:02}\r\n"));
    }
    app.key(Key::PageUp);
    assert!(app.scroll() > 0);
    app.key(Key::Char('x'));
    assert_eq!(app.scroll(), 0);
    assert_eq!(app.input(), "x");

    app.key(Key::PageUp);
    app.feed_output("neu\r\n");
    assert_eq!(app.scroll(), 0);
}

#[test]
fn page_keys_do_not_leave_the_visible_text_empty() {
    let mut app = terminal();
    for i in 0..40 {
        app.feed_output(&format!("zeile{i:02}\r\n"));
    }
    app.key(Key::PageUp);
    let view = app.view_text();
    assert!(!view.trim().is_empty());
    // Drawing the scrolled view must not panic or reset the offset.
    let scroll = app.scroll();
    let _ = draw(&mut app, 980, 700);
    assert_eq!(app.scroll(), scroll);
}
