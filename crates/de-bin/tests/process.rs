//! Host tests for the desktop process loop (no syscalls): input feeds the WM,
//! settings/theme/clock come from the "VFS", and `render_present` paints the
//! mock framebuffer.

use std::collections::VecDeque;

use rkos_config::{Settings, ThemeName};
use rkos_de::app::{App, Canvas, KeyOutcome, Rect};
use rkos_de::theme::Palette;
use rkos_de_bin::launcher::DirEntry;
use rkos_de_bin::process::{DeProcess, InputEvent, Io, WallClock};
use rkos_de_bin::{format_clock, InputDecoder, RawEvent};
use rkos_gfx::{Color, Framebuffer, PixelFormat};
use rkos_surface::wire::{Event as SurfaceEvent, Message as SurfaceMessage};
use rkos_terminal::Key;

struct MockIo {
    backing: Vec<u32>,
    fb: Framebuffer,
    events: VecDeque<InputEvent>,
    now: u64,
    wall: Option<WallClock>,
    settings: Option<Settings>,
    presents: u32,
    waits: u32,
    spawned: Vec<String>,
    spawn_ok: bool,
    restart_ok: bool,
    restart_calls: u32,
    surface_events: VecDeque<(u32, SurfaceMessage, Option<i32>)>,
    surface_eofs: VecDeque<u32>,
    dead_pids: Vec<u32>,
    dropped_clients: Vec<u32>,
    reaped: Vec<(i32, i32)>,
    files: std::collections::HashMap<String, String>,
    written_settings: Vec<String>,
    binaries: std::collections::HashMap<String, Vec<u8>>,
    dirs: std::collections::HashMap<String, Vec<DirEntry>>,
}

impl MockIo {
    fn new(width: usize, height: usize) -> Self {
        let mut backing = vec![0u32; width * height];
        let ptr = backing.as_mut_ptr() as *mut u8;
        // SAFETY: the Vec owns `width * height` u32s and outlives the fb.
        let fb = unsafe { Framebuffer::new_ram(ptr, width, height, width, PixelFormat::Rgb32) }
            .expect("valid geometry");
        Self {
            backing,
            fb,
            events: VecDeque::new(),
            now: 0,
            wall: Some(WallClock {
                unix_seconds: 1_735_747_792, // 2025-01-01T16:09:52Z
            }),
            settings: None,
            presents: 0,
            waits: 0,
            spawned: Vec::new(),
            spawn_ok: true,
            restart_ok: true,
            restart_calls: 0,
            surface_events: VecDeque::new(),
            surface_eofs: VecDeque::new(),
            dead_pids: Vec::new(),
            dropped_clients: Vec::new(),
            reaped: Vec::new(),
            files: std::collections::HashMap::new(),
            written_settings: Vec::new(),
            binaries: std::collections::HashMap::new(),
            dirs: std::collections::HashMap::new(),
        }
    }

    fn push(&mut self, event: InputEvent) {
        self.events.push_back(event);
    }

    fn pixel(&self, x: i32, y: i32) -> Option<Color> {
        self.fb.get_pixel(x, y)
    }

    /// Simulate a display-mode change: replace the framebuffer behind the IO.
    fn resize(&mut self, width: usize, height: usize) {
        self.backing = vec![0u32; width * height];
        let ptr = self.backing.as_mut_ptr() as *mut u8;
        self.fb = unsafe { Framebuffer::new_ram(ptr, width, height, width, PixelFormat::Rgb32) }
            .expect("valid geometry");
    }

    fn advance(&mut self, millis: u64) {
        self.now += millis;
    }

    fn set_wall(&mut self, seconds: u64) {
        self.wall = Some(WallClock {
            unix_seconds: seconds,
        });
    }
}

impl Io for MockIo {
    fn framebuffer(&mut self) -> &mut Framebuffer {
        &mut self.fb
    }

    fn poll_event(&mut self) -> Option<InputEvent> {
        self.events.pop_front()
    }

    fn now_ms(&mut self) -> u64 {
        self.now
    }

    fn wall_clock(&mut self) -> Option<WallClock> {
        self.wall
    }

    fn settings(&mut self) -> Option<Settings> {
        self.settings.take()
    }

    fn write_settings(&mut self, text: &str) -> bool {
        self.written_settings.push(String::from(text));
        true
    }

    fn present(&mut self) {
        self.presents += 1;
    }

    fn wait(&mut self, millis: u64) {
        self.waits += 1;
        self.now += millis;
    }

    fn spawn_app(&mut self, path: &str) -> bool {
        self.spawned.push(String::from(path));
        self.spawn_ok
    }

    fn reap_children(&mut self) -> Vec<(i32, i32)> {
        core::mem::take(&mut self.reaped)
    }

    fn request_restart(&mut self) -> bool {
        self.restart_calls += 1;
        self.restart_ok
    }

    fn surface_event(&mut self) -> Option<(u32, SurfaceMessage, Option<i32>)> {
        self.surface_events.pop_front()
    }

    fn surface_send(&mut self, _id: u32, _event: SurfaceEvent) -> bool {
        true
    }

    fn surface_eof(&mut self) -> Option<u32> {
        self.surface_eofs.pop_front()
    }

    fn drop_surface_client(&mut self, id: u32) {
        self.dropped_clients.push(id);
    }

    fn process_alive(&mut self, pid: u32) -> bool {
        !self.dead_pids.contains(&pid)
    }

    fn read_text(&mut self, path: &str) -> Option<String> {
        self.files.get(path).cloned()
    }

    fn list_dir(&mut self, path: &str) -> Vec<DirEntry> {
        self.dirs.get(path).cloned().unwrap_or_default()
    }

    fn read_file_bytes(&mut self, path: &str, max: usize) -> Option<Vec<u8>> {
        self.binaries
            .get(path)
            .filter(|bytes| bytes.len() <= max)
            .cloned()
    }
}

/// Encode a solid RGBA PNG the process can read through the mock VFS.
fn png_file(width: u32, height: u32, color: [u8; 4]) -> Vec<u8> {
    let mut pixels = Vec::new();
    for _ in 0..width * height {
        pixels.extend_from_slice(&color);
    }
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&pixels).unwrap();
    }
    out
}

fn open_process(io: MockIo) -> DeProcess<MockIo> {
    let settings = Settings::default();
    DeProcess::new(io, settings)
}

#[test]
fn starts_with_the_desktop_and_presents_the_first_frame() {
    let mut process = open_process(MockIo::new(320, 200));
    assert_eq!(process.desktop.window_count(), 0);
    assert!(!process.desktop.start_menu_open());
    assert!(process.step(), "first frame must be presented");

    // The desktop background was painted (not a zeroed framebuffer). The
    // cursor sits at (0,0), so sample away from it.
    let pixel = process.io().pixel(100, 60).expect("background pixel");
    assert_ne!(pixel, Color::BLACK);
    assert!(!process.is_finished());
}

#[test]
fn a_menu_click_focuses_the_row_and_enter_spawns_it() {
    let mut process = open_process(MockIo::new(1024, 768));
    process.io_mut().push(InputEvent::Key(Key::F(12)));
    assert!(process.step());
    assert!(process.desktop.start_menu_open());

    // Hover and click the Editor row (the other defaults are auto-started).
    let rect = process.desktop.launchers()[5].rect;
    process.io_mut().push(InputEvent::PointerMove {
        x: rect.x + rect.w / 2,
        y: rect.y + rect.h / 2,
    });
    process.io_mut().push(InputEvent::PointerButton {
        button: 0,
        pressed: true,
    });
    process.io_mut().push(InputEvent::PointerButton {
        button: 0,
        pressed: false,
    });
    process.io_mut().spawned.clear();
    assert!(process.step());
    // A click selects the row and launches it, exactly like Enter on the
    // highlighted row (current launcher policy).
    assert!(!process.desktop.start_menu_open(), "click closes the menu");
    assert!(
        process
            .io()
            .spawned
            .contains(&String::from("/apps/nano.elf")),
        "menu click starts the selected app, spawned={:?}",
        process.io().spawned
    );
}

#[test]
fn settings_from_the_vfs_apply_theme_and_clock() {
    let mut io = MockIo::new(1024, 768);
    io.settings = Some(Settings {
        theme: ThemeName::Classic,
        accent: Some(0x00c853),
        utc_offset_minutes: 0,
        clock_24h: true,
        show_seconds: true,
        ..Settings::default()
    });
    io.now = 1_000;
    let mut process = open_process(io);
    // The first step waits for the settings tick; force the second one.
    eprintln!("before: {:?}", process.desktop.palette.accent);
    process.step();
    eprintln!("after 1: {:?}", process.desktop.palette.accent);
    process.step();
    eprintln!("after 2: {:?}", process.desktop.palette.accent);
    assert_eq!(process.desktop.palette.accent, Color::hex(0x00c853));
    assert_eq!(process.desktop.clock(), "16:09:52");

    // One second later the clock text advances without a settings change.
    process.io_mut().advance(1_000);
    process.io_mut().set_wall(1_735_747_793);
    assert!(process.step());
    assert_eq!(process.desktop.clock(), "16:09:53");
}

#[test]
fn settings_reload_switches_to_system7_live() {
    let mut io = MockIo::new(1024, 768);
    io.settings = Some(Settings {
        theme: ThemeName::System7,
        utc_offset_minutes: 60,
        ..Settings::default()
    });
    io.now = 1_000;
    io.set_wall(1_735_747_792);
    let mut process = open_process(io);
    // The first step arms the 1 s settings tick; the second applies it.
    process.step();
    process.step();
    assert!(process.desktop.is_system7());
    assert_eq!(process.desktop.theme().radius, 0);
    assert_eq!(process.desktop.workspace().y, 22);
    assert_eq!(process.desktop.taskbar_layout().bar.h, 22);
    // The date for the menu bar comes from the same wall clock.
    assert_eq!(process.desktop.date(), "Mi 01.01.");
}

#[test]
fn settings_reload_switches_to_symptom7_live() {
    let mut io = MockIo::new(1024, 768);
    io.settings = Some(Settings {
        theme: ThemeName::Symptom7,
        utc_offset_minutes: 60,
        ..Settings::default()
    });
    io.now = 1_000;
    io.set_wall(1_735_747_792);
    let mut process = open_process(io);
    process.step();
    process.step();
    assert!(process.desktop.is_system7());
    assert!(process.desktop.theme().is_symptom7());
    assert_eq!(process.desktop.theme().radius, 0);
    assert_eq!(process.desktop.theme().shadow_width(), 0);
    assert_eq!(process.desktop.palette.window, Color::rgb(0xff, 0xff, 0xff));
    assert_eq!(process.desktop.palette.desktop, Color::rgb(0xef, 0xe8, 0xef));
    assert_eq!(process.desktop.workspace().y, 22);
    assert_eq!(process.desktop.taskbar_layout().bar.h, 22);
}

#[test]
fn clock_matches_the_shared_formatter() {
    let settings = Settings {
        utc_offset_minutes: 60,
        clock_24h: false,
        show_seconds: false,
        ..Settings::default()
    };
    assert_eq!(format_clock(Some(1_735_747_792), 0, &settings), "5:09 PM");
}

/// Feed one surface client (HELLO + CREATE_SURFACE) into the mock process.
fn add_surface_client(io: &mut MockIo, client: u32, pid: u32, name: &str) {
    io.surface_events.push_back((
        client,
        SurfaceMessage::Hello {
            version: 1,
            name: String::from(name),
            pid,
        },
        None,
    ));
    io.surface_events.push_back((
        client,
        SurfaceMessage::CreateSurface {
            id: client * 1000 + 1,
            width: 180,
            height: 90,
            format: 0,
        },
        None,
    ));
}

#[test]
fn ghost_window_closes_when_the_client_pid_disappears() {
    let mut io = MockIo::new(1024, 768);
    add_surface_client(&mut io, 1, 77, "app");
    let mut process = open_process(io);
    process.step();
    assert_eq!(process.desktop.window_count(), 1);
    // The app framework connects as "app" before it knows its title.
    assert_eq!(
        process.desktop.windows[0].app.title(),
        "unbenannt",
        "a generic name must not become a permanent title"
    );

    // The client dies without DESTROY/EOF (terminal `run` child: no wait4 in
    // the DE). kill(pid, 0) reports it gone, the sweep closes the window.
    process.io_mut().dead_pids.push(77);
    process.io_mut().advance(1_000);
    process.step();
    assert_eq!(process.desktop.window_count(), 0);
    assert_eq!(process.io().dropped_clients, vec![1]);
}

#[test]
fn eof_closes_the_windows_of_that_connection() {
    let mut io = MockIo::new(1024, 768);
    add_surface_client(&mut io, 2, 78, "settings");
    let mut process = open_process(io);
    process.step();
    assert_eq!(process.desktop.window_count(), 1);
    process.io_mut().surface_eofs.push_back(2);
    process.step();
    assert_eq!(process.desktop.window_count(), 0);
    assert_eq!(process.io().dropped_clients, vec![2]);
}

#[test]
fn crashed_child_closes_its_window_and_opens_the_dialog() {
    let mut io = MockIo::new(1024, 768);
    add_surface_client(&mut io, 3, 79, "app");
    let mut process = open_process(io);
    process.step();
    assert_eq!(process.desktop.window_count(), 1);

    // wait4 reports a DE child killed by SIGSEGV: status = 11, exit code 0.
    // The DE must treat the signal as a crash (not as a clean exit).
    process.io_mut().reaped.push((79, 11));
    process.io_mut().advance(1_000);
    process.step();
    assert_eq!(process.desktop.window_count(), 1, "only the crash dialog");
    assert_eq!(process.desktop.windows[0].app.title(), "App abgestuerzt");
    assert_eq!(process.io().dropped_clients, vec![3]);
}

#[test]
fn f5_requests_a_kernel_restart_and_stops_the_loop() {
    let mut io = MockIo::new(320, 200);
    io.push(InputEvent::Key(Key::F(5)));
    let mut process = open_process(io);
    process.step();
    assert_eq!(process.io().restart_calls, 1);
    assert!(process.is_finished());
    assert_eq!(process.run(), 0);
}

#[test]
fn ctrl_r_is_a_restart_alias_but_a_plain_r_is_not() {
    let mut io = MockIo::new(320, 200);
    io.push(InputEvent::Key(Key::CtrlR));
    let mut process = open_process(io);
    process.step();
    assert_eq!(process.io().restart_calls, 1);
    assert!(process.is_finished());

    // A plain `r` must reach the app/terminal, never the restart path.
    let mut io = MockIo::new(320, 200);
    io.push(InputEvent::Key(Key::Char('r')));
    let mut process = open_process(io);
    process.step();
    assert_eq!(process.io().restart_calls, 0);
    assert!(!process.is_finished());
}

#[test]
fn restart_failure_keeps_the_desktop_running() {
    let mut io = MockIo::new(320, 200);
    io.restart_ok = false;
    io.push(InputEvent::Key(Key::F(5)));
    let mut process = open_process(io);
    process.step();
    assert_eq!(process.io().restart_calls, 1);
    assert!(!process.is_finished());
}

#[test]
fn quitting_stops_the_loop() {
    let mut io = MockIo::new(320, 200);
    io.push(InputEvent::Quit);
    let mut process = open_process(io);
    assert!(process.step());
    assert!(process.is_finished());
    assert_eq!(process.run(), 0);
}

#[test]
fn idle_frames_are_not_presented() {
    let mut process = open_process(MockIo::new(320, 200));
    assert!(process.step(), "first frame");
    let presents = process.io().presents;
    assert!(!process.step(), "nothing changed, no frame");
    assert_eq!(process.io().presents, presents);
}

/// Minimal app so the test can open a window in the process desktop.
struct TestApp {
    title: &'static str,
    size: (i32, i32),
}

impl App for TestApp {
    fn title(&self) -> &str {
        self.title
    }

    fn preferred_size(&self) -> (i32, i32) {
        self.size
    }

    fn draw(&mut self, fb: &mut Framebuffer, rect: Rect, palette: &Palette) {
        Canvas::new(fb, rect).clear(palette.window);
    }

    fn key(&mut self, _key: Key) -> KeyOutcome {
        KeyOutcome::Ignored
    }
}

#[test]
fn display_mode_change_reanchors_maximized_windows() {
    let mut process = open_process(MockIo::new(320, 200));
    let id = process.desktop.open(TestApp {
        title: "term",
        size: (200, 100),
    });
    assert!(process.desktop.toggle_maximize(id));
    process.step();
    assert_eq!(process.desktop.workspace().w, 320);

    // The IO swaps to a 640x480 framebuffer (RKIO_FB_MODE_SET in SysIo).
    process.io_mut().resize(640, 480);
    assert!(process.step(), "mode change must redraw");
    assert_eq!(process.desktop.workspace().w, 640);
    assert_eq!(process.desktop.workspace().h, 480 - 30);
    let rect = process.desktop.window(id).unwrap().rect;
    assert_eq!(rect.w, 640 - 8);
    assert_eq!(rect.h, 480 - 30 - 8);
    assert!(process.desktop.window(id).unwrap().is_maximized());
}

#[test]
fn launcher_override_adds_entries_and_paths() {
    let mut io = MockIo::new(1024, 768);
    io.files.insert(
        "/disk/rkos/launcher.conf".to_string(),
        "Terminal = /opt/term.elf >_ order=10\nFoo = /apps/foo.elf * order=70\n".to_string(),
    );
    let mut process = open_process(io);
    let labels: Vec<String> = process
        .desktop
        .launchers()
        .iter()
        .map(|launcher| launcher.label.clone())
        .collect();
    assert_eq!(labels.len(), 7, "six defaults plus the new entry");
    assert_eq!(labels[0], "Terminal");
    assert_eq!(labels[6], "Foo");

    // The overridden path is used when the entry is launched from the menu
    // via the keyboard (a mouse click only focuses the row).
    process.io_mut().push(InputEvent::Key(Key::F(12)));
    process.step();
    process.io_mut().spawned.clear();
    process.io_mut().push(InputEvent::Key(Key::Enter));
    process.step();
    assert!(
        process
            .io()
            .spawned
            .contains(&String::from("/opt/term.elf")),
        "menu Enter uses the overridden launcher path, spawned={:?}",
        process.io().spawned
    );
}

#[test]
fn auto_discovery_finds_elfs_uses_meta_and_hides_entries() {
    let mut io = MockIo::new(1024, 768);
    io.dirs.insert(
        "/apps".to_string(),
        vec![
            DirEntry {
                name: "paint.elf".to_string(),
                is_elf: true,
                executable: false,
            },
            DirEntry {
                name: "files.elf".to_string(),
                is_elf: true,
                executable: false,
            },
            DirEntry {
                name: "notes.txt".to_string(),
                is_elf: false,
                executable: false,
            },
        ],
    );
    io.files.insert(
        "/apps/paint.meta".to_string(),
        "label=Paint\nicon=*\norder=5\n".to_string(),
    );
    io.files.insert(
        "/disk/rkos/launcher.conf".to_string(),
        "Files = /apps/files.elf / hidden=1 order=30\nFoo = /disk/apps/foo.elf * order=70\n"
            .to_string(),
    );
    let process = open_process(io);
    let labels: Vec<&str> = process
        .desktop
        .launchers()
        .iter()
        .map(|launcher| launcher.label.as_str())
        .collect();
    eprintln!("labels={labels:?}");
    for l in process.desktop.launchers() {
        eprintln!("  {} {:?}", l.label, l.id);
    }
    assert_eq!(labels[0], "Paint", "meta order 5 sorts first");
    assert!(labels.contains(&"Terminal"));
    assert!(!labels.contains(&"Files"), "hidden=1 hides the entry");
    assert!(!labels.contains(&"Notes"), "non-ELF files are ignored");
    assert!(!labels.contains(&"Shell"), "/system is not auto-discovered");
    assert!(
        labels.contains(&"Foo"),
        "explicit launcher.conf entry appears"
    );
    assert_eq!(labels.len(), 7);
}

#[test]
fn failed_initial_spawn_shows_a_hint_window() {
    let mut io = MockIo::new(1024, 768);
    io.spawn_ok = false;
    let process = open_process(io);
    // The DE auto-starts the terminal; the spawn fails here.
    assert_eq!(
        process.io().spawned,
        vec![String::from("/apps/terminal.elf")]
    );
    assert_eq!(process.desktop.window_count(), 1, "hint window is open");
}

// ---------------------------------------------------------------------------
// Wallpaper (settings -> decode -> desktop, live and persistent)
// ---------------------------------------------------------------------------

fn wallpaper_settings(path: &str) -> Settings {
    Settings {
        wallpaper: String::from(path),
        ..Settings::default()
    }
}

#[test]
fn startup_reads_the_configured_wallpaper_from_the_vfs() {
    let path = "/etc/wallpapers/rot.png";
    let mut io = MockIo::new(320, 200);
    io.binaries
        .insert(String::from(path), png_file(320, 200, [220, 20, 20, 255]));
    let mut process = DeProcess::new(io, wallpaper_settings(path));
    assert!(process.desktop.has_wallpaper());
    assert!(process.step());
    assert_eq!(
        process.io().pixel(100, 50),
        Some(Color::rgb(220, 20, 20)),
        "wallpaper is visible on the first frame"
    );
}

#[test]
fn settings_reload_applies_a_new_wallpaper_live() {
    let mut io = MockIo::new(320, 200);
    let path = "/disk/wallpapers/blau.png";
    io.binaries
        .insert(String::from(path), png_file(320, 200, [20, 20, 220, 255]));
    io.settings = Some(wallpaper_settings(path));
    let mut process = open_process(io);
    assert!(!process.desktop.has_wallpaper(), "default is none");
    // One second later the settings poll applies the file; `now` starts at 0,
    // so no splash covers the first real frame.
    process.io_mut().advance(1_000);
    process.step();
    assert!(process.desktop.has_wallpaper());
    assert_eq!(process.io().pixel(100, 50), Some(Color::rgb(20, 20, 220)));

    // Switching back to `none` removes it again (theme background).
    process.io_mut().settings = Some(wallpaper_settings("none"));
    process.io_mut().advance(1_000);
    process.step();
    assert!(!process.desktop.has_wallpaper());
    assert_ne!(
        process.io().pixel(100, 50),
        Some(Color::rgb(20, 20, 220)),
        "the theme background is back"
    );
}

#[test]
fn unsupported_wallpaper_falls_back_to_the_theme_without_crashing() {
    let path = "/disk/wallpapers/bild.gif";
    let mut io = MockIo::new(320, 200);
    io.binaries
        .insert(String::from(path), b"GIF89a not supported".to_vec());
    io.settings = Some(wallpaper_settings(path));
    let mut process = open_process(io);
    process.io_mut().advance(1_000);
    process.step();
    assert!(!process.desktop.has_wallpaper());
    assert!(process.step() || process.io().presents > 0);
    let pixel = process.io().pixel(100, 50).expect("framebuffer pixel");
    assert!(
        pixel.r < 64 && pixel.g < 64 && pixel.b < 64,
        "theme background, got {pixel:?}"
    );
}

#[test]
fn missing_wallpaper_file_falls_back_to_the_theme() {
    let path = "/etc/wallpapers/fehlt.png";
    let mut io = MockIo::new(320, 200);
    io.settings = Some(wallpaper_settings(path));
    let mut process = open_process(io);
    process.step();
    assert!(!process.desktop.has_wallpaper());
}

#[test]
fn display_mode_change_rescales_the_wallpaper() {
    let path = "/etc/wallpapers/quadrat.png";
    let mut io = MockIo::new(320, 200);
    io.binaries
        .insert(String::from(path), png_file(10, 10, [0, 200, 0, 255]));
    let mut process = DeProcess::new(io, wallpaper_settings(path));
    assert_eq!(process.desktop.wallpaper().unwrap().placement().x, 60);
    process.step();

    // The IO swaps the framebuffer; `sync_display` hands the new size to the
    // desktop, which rescales from its cached source image.
    process.io_mut().resize(200, 320);
    process.step();
    let wallpaper = process.desktop.wallpaper().expect("still set");
    assert_eq!(wallpaper.placement().y, 60);
    assert_eq!(wallpaper.pixels().len(), 200 * 320);
    assert_eq!(process.io().pixel(100, 160), Some(Color::rgb(0, 200, 0)));
}


#[test]
fn f7_f8_cycle_the_shader_and_persist_it() {
    let mut io = MockIo::new(320, 200);
    let mut process = DeProcess::new(io, Settings::default());
    process.step();
    assert_eq!(process.desktop.shader(), rkos_gfx::shader::PostShader::None);

    process.io_mut().push(InputEvent::Key(Key::F(7)));
    process.step();
    assert_eq!(process.desktop.shader(), rkos_gfx::shader::PostShader::Crt);
    let written = process.io().written_settings.last().expect("settings write");
    assert!(written.contains("shader=crt"), "{written}");

    process.io_mut().push(InputEvent::Key(Key::F(8)));
    process.step();
    assert_eq!(process.desktop.shader(), rkos_gfx::shader::PostShader::None);
    let written = process.io().written_settings.last().expect("settings write");
    assert!(written.contains("shader=none"), "{written}");
}

#[test]
fn startup_applies_the_persisted_shader() {
    let mut settings = Settings::default();
    settings
        .extra
        .push((String::from("shader"), String::from("sepia")));
    let io = MockIo::new(320, 200);
    let mut process = DeProcess::new(io, settings);
    process.step();
    assert_eq!(process.desktop.shader(), rkos_gfx::shader::PostShader::Sepia);
}
