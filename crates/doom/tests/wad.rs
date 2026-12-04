//! Host tests against Freedoom's `freedoom1.wad` (not committed; see
//! `docs/DOOM.md` for the download instructions). Tests are skipped when the
//! WAD is absent so `cargo test` still works on a clean checkout.

use std::path::PathBuf;

use rkos_doom::map::Level;
use rkos_doom::texture::{Palette, TextureSet};
use rkos_doom::wad::{Wad, WadError};

fn wad_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../roms/freedoom1.wad")
}

fn load_wad() -> Option<Vec<u8>> {
    std::fs::read(wad_path()).ok()
}

#[test]
fn header_and_directory() {
    let Some(data) = load_wad() else {
        eprintln!("skip: roms/freedoom1.wad fehlt");
        return;
    };
    let mut wad = Wad::open(data.as_slice()).expect("WAD header");
    assert_eq!(&wad.kind(), b"IWAD");
    assert!(
        wad.lump_count() > 2500,
        "Freedoom should have many lumps, got {}",
        wad.lump_count()
    );
    let e1m1 = wad.find("E1M1").expect("E1M1 marker");
    assert!(e1m1 < wad.lump_count());
    let playpal = wad.find("PLAYPAL").expect("PLAYPAL");
    assert!(wad.lumps()[playpal].size >= 768);
    let playpal_bytes = wad.read_lump(playpal).expect("PLAYPAL bytes");
    let palette = Palette::from_playpal(&playpal_bytes).expect("palette");
    // Doom palette entry 0 is black, 4 is a dark red-ish grey.
    assert_eq!(palette.color(0), 0x000000);
    assert_ne!(palette.color(4), 0x000000);
}

#[test]
fn parse_e1m1_sections() {
    let Some(data) = load_wad() else {
        eprintln!("skip: roms/freedoom1.wad fehlt");
        return;
    };
    let mut wad = Wad::open(data.as_slice()).expect("WAD");
    let level = Level::load(&mut wad, "E1M1").expect("E1M1");

    assert_eq!(level.name, "E1M1");
    assert_eq!(level.vertices.len(), 1196, "VERTEXES");
    assert_eq!(level.linedefs.len(), 1175, "LINEDEFS");
    assert_eq!(level.sidedefs.len(), 1829, "SIDEDEFS");
    assert_eq!(level.sectors.len(), 182, "SECTORS");
    assert_eq!(level.segs.len(), 2057, "SEGS");
    assert_eq!(level.subsectors.len(), 682, "SSECTORS");
    assert_eq!(level.nodes.len(), 681, "NODES");
    assert_eq!(level.things.len(), 292, "THINGS");
    assert!(level.validate_bsp(), "BSP child indices must be in range");

    // Sector 0 of Freedoom E1M1: floor below ceiling, valid light.
    let sector = &level.sectors[0];
    assert!(sector.floor_height < sector.ceiling_height);
    assert!(sector.light > 0);
    assert_ne!(sector.floor_tex, [0; 8]);

    // Player start is inside a sector and the BSP lookup is stable.
    let start = level.player_start.expect("player 1 start");
    let sector = level
        .point_sector(start.x as f32, start.y as f32)
        .expect("start sector");
    assert!(sector < level.sectors.len());
    // Sampling the same point twice must return the same sector.
    assert_eq!(
        level.point_sector(start.x as f32, start.y as f32),
        Some(sector)
    );

    // Every subsector resolves to a real sector.
    for sub in &level.subsectors {
        assert!((sub.sector as usize) < level.sectors.len());
        assert!((sub.first_seg as usize + sub.seg_count as usize) <= level.segs.len());
    }
}

#[test]
fn load_textures_and_flats() {
    let Some(data) = load_wad() else {
        eprintln!("skip: roms/freedoom1.wad fehlt");
        return;
    };
    let mut wad = Wad::open(data.as_slice()).expect("WAD");
    let level = Level::load(&mut wad, "E1M1").expect("E1M1");
    let textures = TextureSet::load(&mut wad, &level).expect("textures");
    assert!(
        textures.texture_count() >= 100,
        "expected >100 wall textures, got {}",
        textures.texture_count()
    );
    assert!(
        textures.flat_count() >= 40,
        "expected >40 flats, got {}",
        textures.flat_count()
    );
    assert!(textures.has_texture2(), "Freedoom uses TEXTURE2 too");

    // Every texture can be sampled and has a plausible size.
    for index in 0..textures.texture_count() {
        let texture = textures.texture(index).expect("texture");
        assert!(texture.width > 0 && texture.height > 0);
        assert_eq!(
            texture.pixels.len(),
            texture.width as usize * texture.height as usize
        );
        // At least one non-transparent texel (burned textures are not empty).
        assert!(texture.pixels.iter().any(|texel| *texel != 0xffff));
    }
}

#[test]
fn missing_map_is_an_error() {
    let Some(data) = load_wad() else {
        eprintln!("skip: roms/freedoom1.wad fehlt");
        return;
    };
    let mut wad = Wad::open(data.as_slice()).expect("WAD");
    assert!(matches!(
        Level::load(&mut wad, "MAP99"),
        Err(WadError::NoSuchMap)
    ));
}
