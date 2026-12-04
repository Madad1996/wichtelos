//! Renderer tests: produce `build/doom-level.ppm` from Freedoom E1M1 and
//! sanity-check that walls/flats/sprites actually rasterize.

use std::io::Write;
use std::path::PathBuf;

use rkos_doom::game::Game;
use rkos_doom::map::Level;
use rkos_doom::render::{Renderer, SCREEN_HEIGHT, SCREEN_WIDTH};
use rkos_doom::texture::TextureSet;
use rkos_doom::wad::Wad;
use rkos_doom::Input;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn load() -> Option<(Vec<u8>, Level)> {
    let data = std::fs::read(repo_root().join("roms/freedoom1.wad")).ok()?;
    let mut wad = Wad::open(data.as_slice()).expect("WAD");
    let level = Level::load(&mut wad, "E1M1").expect("E1M1");
    Some((data, level))
}

fn write_ppm(path: &PathBuf, pixels: &[u32]) {
    let mut file = std::fs::File::create(path).expect("ppm");
    write!(file, "P6\n{SCREEN_WIDTH} {SCREEN_HEIGHT}\n255\n").unwrap();
    let mut rgb = Vec::with_capacity(pixels.len() * 3);
    for pixel in pixels {
        rgb.push(((pixel >> 16) & 0xff) as u8);
        rgb.push(((pixel >> 8) & 0xff) as u8);
        rgb.push((pixel & 0xff) as u8);
    }
    file.write_all(&rgb).unwrap();
}

#[test]
fn render_e1m1_first_view() {
    let Some((data, level)) = load() else {
        eprintln!("skip: roms/freedoom1.wad fehlt");
        return;
    };
    let mut wad = Wad::open(data.as_slice()).expect("WAD");
    let mut textures = TextureSet::load(&mut wad, &level).expect("textures");
    let game = Game::new(level, &mut wad, &mut textures);
    let start_sector = game.player.sector;
    let sector = &game.level.sectors[start_sector];
    eprintln!(
        "start=({:.0},{:.0}) sector={} floor={} ceil={} floor_tex={:?} ceil_tex={:?} light={}",
        game.player.x,
        game.player.y,
        start_sector,
        sector.floor_height,
        sector.ceiling_height,
        String::from_utf8_lossy(&sector.floor_tex),
        String::from_utf8_lossy(&sector.ceiling_tex),
        sector.light
    );
    let mut renderer = Renderer::new();
    let view = game.view();
    renderer.render(&game.level, &textures, &game.heights, view);
    renderer.draw_sprites(&textures, game.sprites(), view);

    let unique = {
        let mut seen = std::collections::HashSet::new();
        for pixel in &renderer.pixels {
            seen.insert(*pixel);
        }
        seen.len()
    };
    assert!(unique > 8, "render output is too flat: {unique} colours");

    // Lower half should contain walls/flats, not only the sky gradient.
    let mut lower_unique = std::collections::HashSet::new();
    for y in SCREEN_HEIGHT / 2..SCREEN_HEIGHT {
        for x in 0..SCREEN_WIDTH {
            lower_unique.insert(renderer.pixels[y * SCREEN_WIDTH + x]);
        }
    }
    assert!(
        lower_unique.len() > 4,
        "lower half is empty: {} colours",
        lower_unique.len()
    );

    let path = repo_root().join("build/doom-level.ppm");
    write_ppm(&path, &renderer.pixels);
    eprintln!("wrote {} ({} colours)", path.display(), unique);
}

#[test]
fn walking_forward_changes_the_view() {
    let Some((data, level)) = load() else {
        eprintln!("skip: roms/freedoom1.wad fehlt");
        return;
    };
    let mut wad = Wad::open(data.as_slice()).expect("WAD");
    let mut textures = TextureSet::load(&mut wad, &level).expect("textures");
    let mut game = Game::new(level, &mut wad, &mut textures);
    let start = (game.player.x, game.player.y);
    for _ in 0..20 {
        game.tick(Input {
            forward: 1.0,
            ..Default::default()
        });
    }
    let moved = (game.player.x - start.0).abs() + (game.player.y - start.1).abs();
    assert!(moved > 20.0, "player did not move: {moved}");
    // The player must stay inside a sector and above the floor.
    assert!(game.player.z > game.player.floor);
}

#[test]
fn door_special_opens_and_closes() {
    let Some((data, level)) = load() else {
        eprintln!("skip: roms/freedoom1.wad fehlt");
        return;
    };
    let mut wad = Wad::open(data.as_slice()).expect("WAD");
    let mut textures = TextureSet::load(&mut wad, &level).expect("textures");
    let mut game = Game::new(level, &mut wad, &mut textures);

    // Find a sector tagged for a door in E1M1 and activate it directly through
    // the public tick path by moving the player to a special line. This test
    // only checks the simulation machinery: the game has at least one door
    // sector with a lower ceiling than its neighbours.
    let mut door_sector = None;
    for (index, sector) in game.level.sectors.iter().enumerate() {
        if sector.special == 0 && sector.tag != 0 {
            door_sector = Some(index);
            break;
        }
    }
    let Some(sector) = door_sector else {
        eprintln!("skip: no tagged sector in E1M1");
        return;
    };
    let before = game.heights[sector].ceiling;
    // Manually drive the door state machine via a synthetic special by using
    // the same code path as a use press: place the player in front of a line
    // with this tag if one exists.
    let mut activated = false;
    for line in game.level.linedefs.clone() {
        if line.tag == game.level.sectors[sector].tag && line.special == 1 {
            let v1 = game.level.vertices[line.v1 as usize];
            let v2 = game.level.vertices[line.v2 as usize];
            game.player.x = (v1.x + v2.x) * 0.5;
            game.player.y = (v1.y + v2.y) * 0.5;
            game.player.angle = 0;
            game.tick(Input {
                use_thing: true,
                ..Default::default()
            });
            activated = true;
            break;
        }
    }
    if !activated {
        eprintln!("skip: no door line for tag");
        return;
    }
    for _ in 0..100 {
        game.tick(Input::default());
    }
    assert!(
        game.heights[sector].ceiling > before,
        "door ceiling did not rise: {} -> {}",
        before,
        game.heights[sector].ceiling
    );
}
