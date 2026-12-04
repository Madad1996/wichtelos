use rkos_gb::{Buttons, CartridgeError, GameBoy, GbError};

/// Test ROMs are fetched locally and deliberately not committed (see
/// THIRD_PARTY.md); tests that need one skip when the file is absent.
fn load_rom(name: &str) -> Option<Vec<u8>> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata").join(name);
    match std::fs::read(&path) {
        Ok(rom) => Some(rom),
        Err(_) => {
            eprintln!(
                "SKIP: {} not found (ROM not in repo; see THIRD_PARTY.md)",
                path.display()
            );
            None
        }
    }
}

fn tobu() -> Option<Vec<u8>> {
    load_rom("tobu.gb")
}

fn acid2() -> Option<Vec<u8>> {
    load_rom("dmg-acid2.gb")
}

fn hash(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

#[test]
fn tobu_boots_and_renders_a_frame() {
    let Some(rom) = tobu() else {
        return;
    };
    let mut gb = GameBoy::new(rom).expect("Tobu ROM loads");
    assert_eq!(gb.title(), "TOBU");
    assert_eq!(gb.mapper(), "MBC1");
    assert_eq!(gb.frame_count(), 0);
    for _ in 0..120 {
        let _ = gb.run_frame();
    }
    assert_eq!(gb.frame_count(), 120);
    let frame = gb.run_frame();
    assert_eq!(frame.len(), 160 * 144 * 3);
    let mut colors = std::collections::HashSet::new();
    for pixel in frame.chunks_exact(3) {
        colors.insert((pixel[0], pixel[1], pixel[2]));
    }
    assert!(colors.len() > 1, "frame is monochrome: {colors:?}");
    eprintln!(
        "tobu frame hash {:016x}, {} colors",
        hash(frame),
        colors.len()
    );
}

#[test]
fn dmg_acid2_renders() {
    let Some(rom) = acid2() else {
        return;
    };
    let mut gb = GameBoy::new(rom).expect("dmg-acid2 loads");
    assert_eq!(gb.mapper(), "ROM-only");
    for _ in 0..120 {
        let _ = gb.run_frame();
    }
    let frame = gb.run_frame();
    let mut colors = std::collections::HashSet::new();
    for pixel in frame.chunks_exact(3) {
        colors.insert((pixel[0], pixel[1], pixel[2]));
    }
    assert!(colors.len() > 1, "frame is monochrome");
    eprintln!(
        "acid2 frame hash {:016x}, {} colors",
        hash(frame),
        colors.len()
    );
}

#[test]
fn same_rom_and_buttons_produce_the_same_frames() {
    let Some(rom) = tobu() else {
        return;
    };
    let mut a = GameBoy::new(rom.clone()).unwrap();
    let mut b = GameBoy::new(rom).unwrap();
    let input = Buttons {
        start: true,
        ..Buttons::RELEASED
    };
    a.set_buttons(input);
    b.set_buttons(input);
    for _ in 0..30 {
        let fa = a.run_frame().to_vec();
        let fb = b.run_frame().to_vec();
        assert_eq!(hash(&fa), hash(&fb));
    }
    assert_eq!(a.frame_count(), b.frame_count());
    assert_eq!(a.serial_output(), b.serial_output());
}

#[test]
fn invalid_roms_return_errors_instead_of_panicking() {
    assert!(GameBoy::new(Vec::new()).is_err());
    assert!(GameBoy::new(vec![0; 0x100]).is_err());
    // Correct size but bad logo.
    let mut bad = vec![0u8; 0x8000];
    bad[0x147] = 0;
    bad[0x148] = 0;
    bad[0x149] = 0;
    assert!(GameBoy::new(bad).is_err());
}

#[test]
fn buttons_are_accepted_and_do_not_panic() {
    let Some(rom) = tobu() else {
        return;
    };
    let mut gb = GameBoy::new(rom).unwrap();
    let all = Buttons {
        up: true,
        down: true,
        left: true,
        right: true,
        a: true,
        b: true,
        start: true,
        select: true,
    };
    gb.set_buttons(all);
    assert_eq!(gb.buttons(), all);
    for _ in 0..10 {
        let _ = gb.run_frame();
    }
    gb.set_buttons(Buttons::RELEASED);
    assert_eq!(gb.buttons().bits(), 0);
}

/// Build a tiny ROM-only cartridge that writes 0x41 to SB and starts a serial
/// transfer, then loops forever. Used to verify `serial_output()` end-to-end.
fn serial_rom() -> Vec<u8> {
    let mut rom = vec![0u8; 0x8000];
    // Entry: JP 0x0150.
    rom[0x100..0x104].copy_from_slice(&[0xC3, 0x50, 0x01, 0x00]);
    // Nintendo logo (same bytes as the real header check).
    let logo: [u8; 48] = [
        0xce, 0xed, 0x66, 0x66, 0xcc, 0x0d, 0x00, 0x0b, 0x03, 0x73, 0x00, 0x83, 0x00, 0x0c, 0x00,
        0x0d, 0x00, 0x08, 0x11, 0x1f, 0x88, 0x89, 0x00, 0x0e, 0xdc, 0xcc, 0x6e, 0xe6, 0xdd, 0xdd,
        0xd9, 0x99, 0xbb, 0xbb, 0x67, 0x63, 0x6e, 0x0e, 0xec, 0xcc, 0xdd, 0xdc, 0x99, 0x9f, 0xbb,
        0xb9, 0x33, 0x3e,
    ];
    rom[0x104..0x134].copy_from_slice(&logo);
    rom[0x134..0x13A].copy_from_slice(b"SERIAL");
    rom[0x147] = 0x00; // ROM-only
    rom[0x148] = 0x00; // 32 KiB
    rom[0x149] = 0x00; // no RAM
    let mut checksum = 0u8;
    for &b in &rom[0x134..=0x14c] {
        checksum = checksum.wrapping_sub(b).wrapping_sub(1);
    }
    rom[0x14d] = checksum;

    // LD A,0x41; LDH (0x01),A; LD A,0x81; LDH (0x02),A; JR -2.
    let code = [0x3E, 0x41, 0xE0, 0x01, 0x3E, 0x81, 0xE0, 0x02, 0x18, 0xFE];
    rom[0x150..0x150 + code.len()].copy_from_slice(&code);
    rom
}

#[test]
fn serial_output_captures_test_rom_bytes() {
    let mut gb = GameBoy::new(serial_rom()).expect("synthetic serial ROM loads");
    assert_eq!(gb.mapper(), "ROM-only");
    let mut output = None;
    for _ in 0..10 {
        let _ = gb.run_frame();
        if let Some(byte) = gb.serial_output() {
            output = Some(byte);
            break;
        }
    }
    assert_eq!(output, Some(0x41));
}

#[test]
fn tobu_frames_animate_after_start() {
    let Some(rom) = tobu() else {
        return;
    };
    let mut gb = GameBoy::new(rom).unwrap();
    for _ in 0..120 {
        let _ = gb.run_frame();
    }
    gb.set_buttons(Buttons {
        start: true,
        ..Buttons::RELEASED
    });
    for _ in 0..10 {
        let _ = gb.run_frame();
    }
    gb.set_buttons(Buttons::RELEASED);
    let a = hash(gb.run_frame());
    for _ in 0..10 {
        let _ = gb.run_frame();
    }
    let b = hash(gb.run_frame());
    assert_ne!(a, b, "title/game screen is static");
    eprintln!("animation hashes {a:016x} != {b:016x}");
}

/// DMG cartridge header checksum over 0x134..=0x14C.
fn header_checksum(rom: &mut [u8]) {
    let mut checksum = 0u8;
    for &byte in &rom[0x134..=0x14c] {
        checksum = checksum.wrapping_sub(byte).wrapping_sub(1);
    }
    rom[0x14d] = checksum;
}

/// Synthetic ROM with a valid header and the given cartridge type.
///
/// `rom_len` must be a power-of-two multiple of 32 KiB.
fn header_rom(rom_len: usize, cartridge_type: u8, ram_size: u8) -> Vec<u8> {
    assert!(rom_len >= 0x8000 && rom_len.is_power_of_two());
    let mut rom = vec![0u8; rom_len];
    // NOP sled: entry at 0x100, header follows.
    rom[0x101..0x104].copy_from_slice(&[0xC3, 0x50, 0x01]); // JP 0x0150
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
    header_checksum(&mut rom);
    rom
}

#[test]
fn one_mib_mbc5_rom_loads_and_runs() {
    let rom = header_rom(1024 * 1024, 0x1B /* MBC5+RAM+BATTERY */, 0x03);
    let mut gb = GameBoy::new(rom).expect("1 MiB MBC5 ROM loads");
    assert_eq!(gb.mapper(), "MBC5");
    assert_eq!(gb.title(), "TESTGB");
    for _ in 0..3 {
        assert_eq!(gb.run_frame().len(), 160 * 144 * 3);
    }
}

#[test]
fn rom_larger_than_the_mapper_is_an_error_not_a_panic() {
    // A 1 MiB image claiming to be ROM-only: NoMapper addresses 2 banks.
    let rom = header_rom(1024 * 1024, 0x00, 0x00);
    assert!(matches!(
        GameBoy::new(rom),
        Err(GbError::Cartridge(CartridgeError::RomTooLargeForMapper))
    ));
}

#[test]
fn mbc3_rom_with_rtc_loads() {
    let rom = header_rom(128 * 1024, 0x10 /* MBC3+TIMER+RAM+BATTERY */, 0x03);
    let mut gb = GameBoy::new(rom).expect("MBC3 ROM with RTC loads");
    assert_eq!(gb.mapper(), "MBC3");
    gb.set_rtc_ms(|| 1_700_000_000_000);
    for _ in 0..3 {
        assert_eq!(gb.run_frame().len(), 160 * 144 * 3);
    }
}

#[test]
fn tobu_apu_produces_non_silent_pcm() {
    let Some(rom) = tobu() else {
        return;
    };
    let mut gb = GameBoy::new(rom).expect("Tobu ROM loads");
    let mut buffer = [0i16; 4096];
    let mut total = 0usize;
    let mut nonzero = 0usize;
    let mut peak = 0i16;
    let mut distinct = std::collections::HashSet::new();
    // ~5 emulated seconds: the title music has to reach the APU mixer.
    for _ in 0..300 {
        let _ = gb.run_frame();
        loop {
            let count = gb.take_pcm(&mut buffer);
            if count == 0 {
                break;
            }
            for sample in &buffer[..count] {
                total += 1;
                peak = peak.max(sample.saturating_abs());
                if *sample != 0 {
                    nonzero += 1;
                }
                distinct.insert(*sample);
            }
        }
    }
    eprintln!(
        "tobu apu: {total} samples, {nonzero} nonzero, peak {peak}, {} distinct, dropped {}",
        distinct.len(),
        gb.pcm_dropped()
    );
    assert_eq!(total % 2, 0);
    assert!(total > 100_000, "too few PCM samples: {total}");
    assert!(nonzero > total / 10, "APU output is mostly silence");
    assert!(distinct.len() > 20, "APU output is a constant");
    assert_eq!(gb.pcm_dropped(), 0);
}
