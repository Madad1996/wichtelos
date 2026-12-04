//! Host tests for the settings app: value cycles, serialization and the
//! `/disk/rkos/settings.conf` round trip through a mock `MountFs`.

use std::sync::Mutex;

use rkos_app_settings::config::{parse_settings, SettingsExt, ACCENTS, SETTINGS_PATH, TIMEZONES};
use rkos_app_settings::SettingsApp;
use rkos_config::{Settings, ThemeName, WobbleStrength};
use rkos_de::app::{App, KeyOutcome, Rect};
use rkos_de::theme::Palette;
use rkos_gfx::{Color, Framebuffer, PixelFormat};
use rkos_terminal::mount::{Mount, MountError, MountFs};
use rkos_terminal::Key;

// ---------------------------------------------------------------------------
// Mock mounted filesystem
// ---------------------------------------------------------------------------

#[derive(Default)]
struct State {
    dir: bool,
    file: Option<Vec<u8>>,
    wallpapers: Vec<String>,
}

struct MockFs {
    state: Mutex<State>,
}

impl MockFs {
    fn new() -> Self {
        Self {
            state: Mutex::new(State::default()),
        }
    }
}

impl MountFs for MockFs {
    fn is_dir(&self, path: &str) -> bool {
        path == "/disk"
            || path == "/disk/wallpapers"
            || (path == "/disk/rkos" && self.state.lock().unwrap().dir)
    }
    fn list(&self, dir: &str) -> Vec<String> {
        if dir == "/disk/wallpapers" {
            self.state.lock().unwrap().wallpapers.clone()
        } else {
            Vec::new()
        }
    }
    fn read(&self, path: &str) -> Option<Vec<u8>> {
        if path == SETTINGS_PATH {
            self.state.lock().unwrap().file.clone()
        } else {
            None
        }
    }
    fn size(&self, path: &str) -> Option<u64> {
        self.read(path).map(|bytes| bytes.len() as u64)
    }
    fn write(&self, path: &str, data: &[u8]) -> Result<(), MountError> {
        if path != SETTINGS_PATH {
            return Err(MountError::NotFound);
        }
        let mut state = self.state.lock().unwrap();
        if !state.dir {
            return Err(MountError::NotFound);
        }
        state.file = Some(data.to_vec());
        Ok(())
    }
    fn mkdir(&self, path: &str) -> Result<(), MountError> {
        if path != "/disk/rkos" {
            return Err(MountError::NotFound);
        }
        self.state.lock().unwrap().dir = true;
        Ok(())
    }
    fn remove(&self, path: &str) -> Result<(), MountError> {
        if path == SETTINGS_PATH {
            self.state.lock().unwrap().file = None;
            Ok(())
        } else {
            Err(MountError::NotFound)
        }
    }
}

fn mounts() -> (&'static MockFs, &'static [Mount]) {
    let fs: &'static MockFs = Box::leak(Box::new(MockFs::new()));
    let table: &'static [Mount] = Box::leak(
        vec![Mount {
            prefix: "/disk",
            fs: fs as &'static dyn MountFs,
        }]
        .into_boxed_slice(),
    );
    (fs, table)
}

struct Offscreen {
    _pixels: Vec<u32>,
    fb: Framebuffer,
}

impl Offscreen {
    fn new(width: usize, height: usize) -> Self {
        let mut pixels = vec![0u32; width * height];
        let ptr = pixels.as_mut_ptr() as *mut u8;
        // SAFETY: the Vec owns the allocation and outlives the framebuffer.
        let fb = unsafe { Framebuffer::new_ram(ptr, width, height, width, PixelFormat::Rgb32) }
            .expect("framebuffer");
        Self {
            _pixels: pixels,
            fb,
        }
    }

    fn non_background(&self, bg: Color) -> usize {
        let mut count = 0;
        for y in 0..self.fb.height() as i32 {
            for x in 0..self.fb.width() as i32 {
                if self.fb.get_pixel(x, y).is_some_and(|c| c != bg) {
                    count += 1;
                }
            }
        }
        count
    }
}

fn draw(app: &mut SettingsApp, width: usize, height: usize) -> Offscreen {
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
// Config model
// ---------------------------------------------------------------------------

#[test]
fn every_theme_and_accent_cycles_through_all_options() {
    let mut config = Settings::default();
    let mut seen = Vec::new();
    for _ in 0..ThemeName::ALL.len() {
        seen.push(config.theme_name());
        config.cycle_theme(1);
    }
    let expected: Vec<&str> = ThemeName::ALL.iter().map(|name| name.as_str()).collect();
    assert_eq!(seen, expected);
    assert_eq!(
        config.theme_name(),
        ThemeName::ALL[0].as_str(),
        "cycles wrap around"
    );

    let mut seen = Vec::new();
    for _ in 0..ACCENTS.len() {
        seen.push(config.accent_color());
        config.cycle_accent(1);
    }
    assert_eq!(
        seen,
        ACCENTS.iter().map(|(_, rgb)| *rgb).collect::<Vec<_>>()
    );
}

#[test]
fn system7_is_selectable_and_persisted() {
    let mut config = Settings::default();
    // Cycle forward until the new look is selected (the row is cyclic).
    for _ in 0..ThemeName::ALL.len() {
        if config.theme == ThemeName::System7 {
            break;
        }
        config.cycle_theme(1);
    }
    assert_eq!(config.theme, ThemeName::System7);
    assert_eq!(config.theme_label(), "System 7");
    let text = config.persisted_text();
    assert!(text.contains("theme=system7"), "{text}");
    assert_eq!(parse_settings(&text).theme, ThemeName::System7);
}

#[test]
fn symptom7_is_selectable_and_persisted() {
    let mut config = Settings::default();
    for _ in 0..ThemeName::ALL.len() {
        if config.theme == ThemeName::Symptom7 {
            break;
        }
        config.cycle_theme(1);
    }
    assert_eq!(config.theme, ThemeName::Symptom7);
    assert_eq!(config.theme_label(), "Symptom 7");
    let text = config.persisted_text();
    assert!(text.contains("theme=symptom7"), "{text}");
    assert_eq!(parse_settings(&text).theme, ThemeName::Symptom7);
}

#[test]
fn timezone_presets_and_quarter_hour_offsets() {
    let mut config = Settings::default();
    // rkos-config defaults to label UTC with the CET offset; the app only
    // displays what the shared record says.
    assert_eq!(config.timezone_display(), "UTC +01:00");
    config.cycle_timezone(1);
    assert_eq!(
        (config.timezone_label.as_str(), config.utc_offset_minutes),
        ("CEST", 120)
    );
    for _ in 0..TIMEZONES.len() {
        config.cycle_timezone(1);
    }
    assert_eq!(
        (config.timezone_label.as_str(), config.utc_offset_minutes),
        ("CEST", 120)
    );
    config.adjust_offset(15);
    assert_eq!(config.utc_offset_minutes, 135);
    assert_eq!(config.timezone_display(), "CEST +02:15");
    config.adjust_offset(-30);
    assert_eq!(config.utc_offset_minutes, 105);
    assert_eq!(config.timezone_display(), "CEST +01:45");
}

#[test]
fn serialization_roundtrips_through_rkos_config() {
    let mut config = Settings::default();
    config.cycle_theme(1); // classic
    config.cycle_accent(1); // Blau
    config.toggle_clock(); // 12h
    config.toggle_seconds();
    config.set_show_date(true);
    config.display_width = 1280;
    config.display_height = 720;
    let text = config.persisted_text();
    for expected in [
        "theme=classic",
        "accent=#4f9cf9",
        "display_width=1280",
        "display_height=720",
        "clock_24h=false",
        "show_seconds=true",
        "show_date=1",
    ] {
        assert!(text.contains(expected), "{text}");
    }
    let parsed = parse_settings(&text);
    assert_eq!(parsed.theme, ThemeName::Classic);
    assert_eq!(parsed.accent, Some(0x4f9cf9));
    assert_eq!((parsed.display_width, parsed.display_height), (1280, 720));
    assert!(!parsed.clock_24h);
    assert!(parsed.show_seconds);
    assert!(parsed.show_date());
}

// ---------------------------------------------------------------------------
// App behaviour
// ---------------------------------------------------------------------------

#[test]
fn keyboard_changes_values_and_saves_them() {
    let (fs, table) = mounts();
    let mut app = SettingsApp::with_mounts(table);
    assert_eq!(app.title(), "Einstellungen");
    assert_eq!(app.preferred_size(), (620, 510));
    assert_eq!(app.config().theme_name(), "orchis-dark");

    // Theme -> classic, wallpaper row (no images: stays none), accent -> Blau.
    assert_eq!(app.key(Key::Right), KeyOutcome::Handled);
    app.key(Key::Down);
    app.key(Key::Right);
    app.key(Key::Down);
    app.key(Key::Right);
    // Clock 12h, seconds on.
    app.key(Key::Down);
    app.key(Key::Right);
    app.key(Key::Down);
    app.key(Key::Right);
    // Timezone CEST (+02:00), then +15 min -> +02:15.
    app.key(Key::Down);
    app.key(Key::Right);
    app.key(Key::Char('+'));
    // Date on, then display -> 1280x720.
    app.key(Key::Down);
    app.key(Key::Right);
    app.key(Key::Down);
    app.key(Key::Right);
    // Wobble strong -> extreme.
    app.key(Key::Down);
    app.key(Key::Right);
    // Volume 70% -> 75%.
    app.key(Key::Down);
    app.key(Key::Right);

    assert_eq!(app.config().theme_name(), "classic");
    assert_eq!(app.config().accent_hex(), "#4f9cf9");
    assert!(!app.config().clock_24h);
    assert!(app.config().show_seconds);
    assert_eq!(app.config().timezone_label, "CEST");
    assert_eq!(app.config().utc_offset_minutes, 135);
    assert!(app.config().show_date());
    assert_eq!(
        (app.config().display_width, app.config().display_height),
        (1280, 720)
    );
    assert_eq!(app.config().volume, 75);
    assert_eq!(app.config().wobble, WobbleStrength::Extreme);

    // Save with S.
    assert_eq!(app.key(Key::Char('s')), KeyOutcome::Handled);
    assert!(app.status_ok(), "status: {:?}", app.status());
    let bytes = fs.state.lock().unwrap().file.clone().expect("file written");
    let text = String::from_utf8(bytes).unwrap();
    assert!(text.contains("theme=classic"));
    assert!(text.contains("accent=#4f9cf9"));
    assert!(text.contains("utc_offset_minutes=135"));
    assert!(text.contains("timezone_label=CEST"));
    assert!(text.contains("clock_24h=false"));
    assert!(text.contains("show_seconds=true"));
    assert!(text.contains("show_date=1"));
    assert!(text.contains("display_width=1280"));
    assert!(text.contains("display_height=720"));
    assert!(text.contains("volume=75"));
    assert!(text.contains("wobble=extreme"));
}

#[test]
fn saving_creates_the_config_directory_and_survives_a_new_app() {
    let (_fs, table) = mounts();
    let mut first = SettingsApp::with_mounts(table);
    first.key(Key::Right); // theme classic
    first.key(Key::Down); // wallpaper (none)
    first.key(Key::Down);
    first.key(Key::Right); // accent Blau
    assert!(first.save());

    let second = SettingsApp::with_mounts(table);
    assert_eq!(second.config().theme_name(), "classic");
    assert_eq!(second.config().accent_hex(), "#4f9cf9");
    assert!(second.status_ok());
}

#[test]
fn enter_on_the_save_row_saves_and_missing_disk_reports_an_error() {
    let (_fs, table) = mounts();
    let mut app = SettingsApp::with_mounts(table);
    for _ in 0..10 {
        app.key(Key::Down);
    }
    assert_eq!(app.selected_row(), 10);
    assert_eq!(app.key(Key::Enter), KeyOutcome::Handled);
    assert!(app.status_ok());

    let mut no_disk = SettingsApp::new();
    assert!(!no_disk.save());
    assert!(no_disk.status().unwrap_or("").contains("kein /disk"));
}

#[test]
fn set_data_adopts_the_kernel_mount_payload() {
    let (fs, table) = mounts();
    fs.state.lock().unwrap().dir = true;
    fs.state.lock().unwrap().file = Some(
        b"theme=orchis-light\naccent=#26a69a\nutc_offset_minutes=540\n\
          timezone_label=JST\nclock_24h=1\nshow_seconds=1\nshow_date=0\n"
            .to_vec(),
    );
    let mut payload = [0u8; 40];
    payload[0..8].copy_from_slice(&0x524B_4F53_4D4E_5431u64.to_le_bytes());
    payload[24..32].copy_from_slice(&(table.as_ptr() as u64).to_le_bytes());
    payload[32..40].copy_from_slice(&(table.len() as u64).to_le_bytes());

    let mut app = SettingsApp::new();
    app.set_data(&payload);
    assert_eq!(app.config().theme_name(), "orchis-light");
    assert_eq!(app.config().accent_hex(), "#26a69a");
    assert_eq!(app.config().timezone_label, "JST");
    assert_eq!(app.config().utc_offset_minutes, 540);
    assert!(app.config().show_seconds);
}

#[test]
fn draw_paints_the_ui_and_clips_tiny_rects() {
    let (_fs, table) = mounts();
    let mut app = SettingsApp::with_mounts(table);
    let palette = Palette::dark();
    let off = draw(&mut app, 620, 430);
    assert!(off.non_background(palette.window) > 2000);

    for (w, h) in [(320, 200), (8, 16), (1, 1), (0, 0)] {
        let mut off = Offscreen::new(320, 200);
        app.draw(&mut off.fb, Rect::new(0, 0, w, h), &palette);
        app.draw(&mut off.fb, Rect::new(4, 6, w, h), &palette);
    }
}

#[test]
fn live_repro_classic_right_writes_orchis_light_and_shows_its_label() {
    let (fs, table) = mounts();
    {
        let mut state = fs.state.lock().unwrap();
        state.dir = true;
        state.file = Some(
            b"theme=classic\naccent=#7c6cf5\nutc_offset_minutes=60\n\
              timezone_label=CET\nclock_24h=1\nshow_seconds=0\nshow_date=0\n"
                .to_vec(),
        );
    }
    let mut app = SettingsApp::with_mounts(table);
    assert_eq!(app.config().theme_name(), "classic");
    assert_eq!(app.config().theme_label(), "Classic");

    app.key(Key::Right);
    assert_eq!(app.config().theme_name(), "orchis-light");
    assert_eq!(app.config().theme_label(), "Orchis Light");

    assert!(app.save());
    let text = String::from_utf8(fs.state.lock().unwrap().file.clone().unwrap()).unwrap();
    assert!(text.contains("theme=orchis-light\n"), "{text}");
}

#[test]
fn renders_into_shared_surface_without_kernel_framebuffer() {
    use rkos_surface_client::SurfaceBuffer;

    let (_fs, table) = mounts();
    let mut app = SettingsApp::with_mounts(table);
    let mut memory = vec![0u8; 320 * 240 * 4];
    let mut surface = SurfaceBuffer::new(&mut memory, 320, 240, 320 * 4).expect("surface");
    app.render(&mut surface, &Palette::dark());
    let pixels = surface.pixels();
    let background = Palette::dark().window.to_rgb32();
    let painted = pixels.iter().filter(|pixel| **pixel != background).count();
    assert!(painted > 500, "surface nearly blank: {painted}");

    // Tiny surface clips without panicking.
    let mut tiny = vec![0u8; 16 * 8 * 4];
    let mut surface = SurfaceBuffer::new(&mut tiny, 16, 8, 16 * 4).unwrap();
    app.render(&mut surface, &Palette::dark());
}

// ---------------------------------------------------------------------------
// Wallpaper picker
// ---------------------------------------------------------------------------

#[test]
fn wallpaper_row_lists_images_and_persists_the_selection_live() {
    let (fs, table) = mounts();
    fs.state.lock().unwrap().wallpapers = vec![
        String::from("notes.txt"),
        String::from("berge.png"),
        String::from("see.JPG"),
        String::from(".hidden.png"),
    ];
    let mut app = SettingsApp::with_mounts(table);
    let labels: Vec<String> = app
        .wallpapers()
        .iter()
        .map(|choice| choice.label.clone())
        .collect();
    assert_eq!(labels, ["Kein", "berge.png", "see.JPG"]);

    // Row 1 is "Hintergrund"; Right cycles and saves immediately so the DE
    // picks the change up on its next settings poll.
    app.key(Key::Down);
    assert_eq!(app.selected_row(), 1);
    assert!(app.key(Key::Right) == KeyOutcome::Handled);
    assert_eq!(app.config().wallpaper, "/disk/wallpapers/berge.png");
    assert!(app.status_ok(), "status: {:?}", app.status());
    let text = String::from_utf8(fs.state.lock().unwrap().file.clone().unwrap()).unwrap();
    assert!(
        text.contains("wallpaper=/disk/wallpapers/berge.png\n"),
        "{text}"
    );

    app.key(Key::Right);
    assert_eq!(app.config().wallpaper, "/disk/wallpapers/see.JPG");
    app.key(Key::Right);
    assert_eq!(app.config().wallpaper, "none");
    app.key(Key::Left);
    assert_eq!(app.config().wallpaper, "/disk/wallpapers/see.JPG");
}

#[test]
fn configured_wallpaper_outside_the_scan_dirs_stays_selectable() {
    let (fs, table) = mounts();
    fs.state.lock().unwrap().file = Some(b"wallpaper=/home/adrian/eigenes.png\n".to_vec());
    let app = SettingsApp::with_mounts(table);
    assert_eq!(app.config().wallpaper, "/home/adrian/eigenes.png");
    assert_eq!(app.wallpapers().len(), 2);
    assert_eq!(app.wallpapers()[1].label, "eigenes.png");
    assert_eq!(app.wallpapers()[1].value, "/home/adrian/eigenes.png");
}

#[test]
fn image_extensions_are_case_insensitive() {
    use rkos_app_settings::{file_name, is_image_name};
    assert!(is_image_name("a.png"));
    assert!(is_image_name("A.PNG"));
    assert!(is_image_name("urlaub.jpeg"));
    assert!(is_image_name("scan.JPG"));
    assert!(!is_image_name("notes.txt"));
    assert!(!is_image_name("bild.png.bak"));
    assert_eq!(file_name("/disk/wallpapers/urlaub 2026.jpeg"), "urlaub 2026.jpeg");
    assert_eq!(file_name("eigenes.png"), "eigenes.png");
}


#[test]
fn wobble_row_cycles_and_persists_maximum() {
    let (fs, table) = mounts();
    let mut app = SettingsApp::with_mounts(table);
    assert_eq!(app.config().wobble, WobbleStrength::Strong);
    for _ in 0..8 {
        app.key(Key::Down);
    }
    assert_eq!(app.selected_row(), 8);
    assert_eq!(app.row_value(8), "Stark");

    // One Right goes Strong -> Extreme; the full list cycles back to the
    // start after ALL.len() steps.
    app.key(Key::Right);
    assert_eq!(app.config().wobble, WobbleStrength::Extreme);
    let start = app.config().wobble;
    for _ in 0..WobbleStrength::ALL.len() {
        app.key(Key::Right);
    }
    assert_eq!(app.config().wobble, start, "the cycle must wrap");

    // Navigate to the strongest step and persist `wobble=maximum`.
    while app.config().wobble != WobbleStrength::Maximum {
        app.key(Key::Right);
    }
    assert_eq!(app.row_value(8), "Maximum");
    assert!(app.key(Key::Char('s')) == KeyOutcome::Handled);
    let text = String::from_utf8(fs.state.lock().unwrap().file.clone().unwrap()).unwrap();
    assert!(text.contains("wobble=maximum"), "{text}");

    let second = SettingsApp::with_mounts(table);
    assert_eq!(second.config().wobble, WobbleStrength::Maximum);
}
