//! Host tests for the Game Boy app: frame rendering, key mapping, pause and
//! defensive behaviour for missing/invalid ROMs.

use rkos_app_gb::{
    is_rom_name, missing_roms_message, pick_rom_dir, rom_names, GbApp, MAX_ROM_BYTES, ROM_DIRS,
};
use rkos_de::app::{App, KeyOutcome, Rect};
use rkos_de::theme::Palette;
use rkos_gfx::{Color, Framebuffer, PixelFormat};
use rkos_terminal::Key;

const TOBU: &[u8] = include_bytes!("../../../gb/testdata/tobu.gb");

struct Offscreen {
    _pixels: Vec<u32>,
    fb: Framebuffer,
}

impl Offscreen {
    fn new(width: usize, height: usize) -> Self {
        let mut pixels = vec![0u32; width * height];
        let ptr = pixels.as_mut_ptr() as *mut u8;
        // SAFETY: the Vec owns width*height u32s and outlives the framebuffer.
        let fb = unsafe { Framebuffer::new_ram(ptr, width, height, width, PixelFormat::Rgb32) }
            .expect("framebuffer");
        Self {
            _pixels: pixels,
            fb,
        }
    }

    fn non_background(&self, bg: Color) -> usize {
        let mut n = 0;
        for y in 0..self.fb.height() as i32 {
            for x in 0..self.fb.width() as i32 {
                if self.fb.get_pixel(x, y).is_some_and(|c| c != bg) {
                    n += 1;
                }
            }
        }
        n
    }

    fn distinct_colors(&self) -> usize {
        let mut colors = std::collections::HashSet::new();
        for y in (0..self.fb.height() as i32).step_by(2) {
            for x in (0..self.fb.width() as i32).step_by(2) {
                if let Some(c) = self.fb.get_pixel(x, y) {
                    colors.insert((c.r, c.g, c.b));
                }
            }
        }
        colors.len()
    }
}

fn draw(app: &mut GbApp, width: usize, height: usize) -> Offscreen {
    let palette = Palette::dark();
    let mut off = Offscreen::new(width, height);
    app.draw(
        &mut off.fb,
        Rect::new(0, 0, width as i32, height as i32),
        &palette,
    );
    off
}

#[test]
fn app_loads_tobu_and_renders_a_frame() {
    let mut app = GbApp::with_rom(TOBU.to_vec(), "test");
    assert!(app.is_loaded());
    assert_eq!(app.frame_count(), 0);
    assert!(app.title().contains("TOBU"));
    assert!(app.wants_animation());
    assert_eq!(app.preferred_size(), (520, 520));

    let palette = Palette::dark();
    let off = draw(&mut app, 520, 520);
    assert_eq!(app.frame_count(), 1);
    let painted = off.non_background(palette.window);
    assert!(painted > 20_000, "game area is blank: {painted} px");
    assert!(off.distinct_colors() > 2, "expected game shades + chrome");

    // A second draw advances exactly one more frame.
    let _ = draw(&mut app, 520, 520);
    assert_eq!(app.frame_count(), 2);
}

#[test]
fn keys_map_to_joypad_and_escape_pauses() {
    let mut app = GbApp::with_rom(TOBU.to_vec(), "test");
    for key in [
        Key::Up,
        Key::Down,
        Key::Left,
        Key::Right,
        Key::Char('z'),
        Key::Char('Z'),
        Key::Char('x'),
        Key::Enter,
        Key::Backspace,
    ] {
        assert_eq!(app.key(key), KeyOutcome::Handled, "key {key:?}");
    }
    // Tab / function keys stay available for the WM.
    assert_eq!(app.key(Key::Tab), KeyOutcome::Ignored);
    assert_eq!(app.key(Key::Unknown), KeyOutcome::Ignored);

    assert_eq!(app.key(Key::Escape), KeyOutcome::Handled);
    assert!(app.is_paused());
    assert!(!app.wants_animation());
    let _ = draw(&mut app, 520, 520);
    assert_eq!(app.frame_count(), 0, "paused app must not advance");
    assert_eq!(app.key(Key::Escape), KeyOutcome::Handled);
    assert!(!app.is_paused());
}

#[test]
fn missing_or_invalid_rom_shows_a_hint_instead_of_panicking() {
    let mut none = GbApp::new();
    assert!(!none.is_loaded());
    assert_eq!(none.error(), Some("keine ROM unter /roms"));
    assert!(!none.wants_animation());
    assert_eq!(none.key(Key::Char('z')), KeyOutcome::Ignored);
    let palette = Palette::dark();
    let off = draw(&mut none, 320, 200);
    assert!(off.non_background(palette.window) > 100);

    let mut bad = GbApp::with_rom(vec![0u8; 0x100], "bad");
    assert!(!bad.is_loaded());
    assert!(bad.error().is_some());
    let _ = draw(&mut bad, 520, 520);
}

#[test]
fn tiny_rectangles_clip_without_panicking() {
    let mut app = GbApp::with_rom(TOBU.to_vec(), "test");
    let palette = Palette::dark();
    for (w, h) in [(320, 200), (8, 16), (1, 1), (0, 0)] {
        let mut off = Offscreen::new(320, 200);
        app.draw(&mut off.fb, Rect::new(0, 0, w, h), &palette);
        app.draw(&mut off.fb, Rect::new(4, 6, w, h), &palette);
    }
}

#[test]
fn oversized_rom_is_rejected_with_a_hint() {
    // One byte above the documented cap; the app must stay usable.
    let mut app = GbApp::with_rom(vec![0u8; MAX_ROM_BYTES + 1], "too-big");
    assert!(!app.is_loaded());
    assert!(app.error().unwrap_or("").contains("zu gross"));
    let palette = Palette::dark();
    let _ = draw(&mut app, 520, 520);
}

/// Valid DMG header (logo, title, checksum) with an arbitrary cartridge type.
fn header_rom(rom_len: usize, cartridge_type: u8, ram_size: u8) -> Vec<u8> {
    let mut rom = vec![0u8; rom_len];
    rom[0x101..0x104].copy_from_slice(&[0xC3, 0x50, 0x01]);
    rom[0x104..0x134].copy_from_slice(&[
        0xce, 0xed, 0x66, 0x66, 0xcc, 0x0d, 0x00, 0x0b, 0x03, 0x73, 0x00, 0x83, 0x00, 0x0c, 0x00,
        0x0d, 0x00, 0x08, 0x11, 0x1f, 0x88, 0x89, 0x00, 0x0e, 0xdc, 0xcc, 0x6e, 0xe6, 0xdd, 0xdd,
        0xd9, 0x99, 0xbb, 0xbb, 0x67, 0x63, 0x6e, 0x0e, 0xec, 0xcc, 0xdd, 0xdc, 0x99, 0x9f, 0xbb,
        0xb9, 0x33, 0x3e,
    ]);
    rom[0x134..0x13A].copy_from_slice(b"TESTGB");
    rom[0x147] = cartridge_type;
    rom[0x148] = (rom_len / 0x8000).ilog2() as u8;
    rom[0x149] = ram_size;
    let mut checksum = 0u8;
    for &byte in &rom[0x134..=0x14c] {
        checksum = checksum.wrapping_sub(byte).wrapping_sub(1);
    }
    rom[0x14d] = checksum;
    rom
}

#[test]
fn one_mib_mbc5_rom_loads_in_the_app() {
    // The 1 MiB Pokemon-style image: MBC5, 32 KiB RAM.
    let mut app = GbApp::with_rom(header_rom(1024 * 1024, 0x1B, 0x03), "1mib");
    assert!(app.is_loaded(), "error: {:?}", app.error());
    assert_eq!(app.title(), "GameBoy: TESTGB");
    let palette = Palette::dark();
    let off = draw(&mut app, 520, 520);
    assert_eq!(app.frame_count(), 1);
    assert!(off.non_background(palette.window) > 20_000);
}

/// Mock filesystem: only the listed directories contain a ROM.
fn picker_dir(available: &[&str]) -> String {
    pick_rom_dir(None, |dir| available.contains(&dir))
}

#[test]
fn rom_dir_prefers_the_data_disk() {
    assert_eq!(ROM_DIRS, ["/disk/roms", "/roms"]);
    assert_eq!(picker_dir(&["/disk/roms"]), "/disk/roms");
    assert_eq!(picker_dir(&["/disk/roms", "/roms"]), "/disk/roms");
}

#[test]
fn rom_dir_falls_back_to_the_package_mount() {
    assert_eq!(picker_dir(&["/roms"]), "/roms");
}

#[test]
fn no_roms_keeps_the_data_disk_and_reports_both_paths() {
    // Nothing mounted: the picker still opens on the primary directory.
    assert_eq!(picker_dir(&[]), "/disk/roms");
    let message = missing_roms_message();
    assert!(message.contains("/disk/roms"), "message: {message}");
    assert!(message.contains("/roms"), "message: {message}");
}

#[test]
fn remembered_rom_dir_wins_only_while_it_has_a_rom() {
    assert_eq!(
        pick_rom_dir(Some("/media/games"), |dir| dir == "/media/games"),
        "/media/games"
    );
    // Stale setting ("/" from an old image): fall through to the chain.
    assert_eq!(pick_rom_dir(Some("/"), |dir| dir == "/roms"), "/roms");
    assert_eq!(pick_rom_dir(Some("/"), |_| false), "/disk/roms");
}

#[test]
fn rom_names_match_case_insensitively() {
    // 8.3-only FAT entries come back uppercase from the kernel.
    assert!(is_rom_name("TOBU.GB"));
    assert!(is_rom_name("tobu.gb"));
    // Long file names keep their case (pokemon ROM on the data disk).
    assert!(is_rom_name("pokemon-blau-de.gb"));
    assert!(is_rom_name("POKEMON.GBC"));
    assert!(!is_rom_name("freedoom1.wad"));
    assert!(!is_rom_name("gb"));
    assert!(!is_rom_name(""));
}

#[test]
fn directory_listing_finds_uppercase_and_mixed_case_roms() {
    // Real picker input: 8.3 `TOBU.GB` (uppercase, no LFN), a mixed-case long
    // name, a readme and a subdirectory.
    let listing = [
        ("TOBU.GB", false),
        ("Pokemon.GbC", false),
        ("README.TXT", false),
        ("roms", true),
    ];
    assert_eq!(rom_names(listing), vec!["TOBU.GB", "Pokemon.GbC"]);
    // `has_roms` in the picker is `!rom_names(...).is_empty()`.
    assert!(!rom_names(listing).is_empty());
    assert!(rom_names([("README.TXT", false), ("roms", true)]).is_empty());
}
