//! WAD search path fallback: writable data disk first, packaged `/roms` second.

use rkos_doom::{find_wad, wad_missing_message, WAD_PATHS};

#[test]
fn finds_the_wad_on_the_data_disk() {
    assert_eq!(
        WAD_PATHS,
        ["/disk/roms/freedoom1.wad", "/roms/freedoom1.wad"]
    );
    assert_eq!(
        find_wad(|path| path == "/disk/roms/freedoom1.wad"),
        Some("/disk/roms/freedoom1.wad")
    );
}

#[test]
fn falls_back_to_the_package_mount() {
    // Mock filesystem where only the old package location exists.
    assert_eq!(
        find_wad(|path| path == "/roms/freedoom1.wad"),
        Some("/roms/freedoom1.wad")
    );
}

#[test]
fn data_disk_wins_over_the_package() {
    assert_eq!(find_wad(|_| true), Some("/disk/roms/freedoom1.wad"));
}

#[test]
fn missing_wad_names_both_paths() {
    assert_eq!(find_wad(|_| false), None);
    let message = wad_missing_message();
    assert!(message.contains("/DISK/ROMS"), "message: {message}");
    assert!(message.contains("/ROMS"), "message: {message}");
}
