//! The packaged E1M1 subset must behave exactly like the full WAD.

use rkos_doom::game::Game;
use rkos_doom::map::Level;
use rkos_doom::render::Renderer;
use rkos_doom::texture::TextureSet;
use rkos_doom::wad::Wad;
use std::path::PathBuf;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[test]
fn packaged_subset_is_playable() {
    let path = root().join("build/roms/freedoom1.wad");
    let Ok(data) = std::fs::read(&path) else {
        eprintln!("skip: {} fehlt (scripts/make-doom-wad.py)", path.display());
        return;
    };
    assert!(
        data.len() < 16 * 1024 * 1024,
        "subset must fit the package limit"
    );
    let mut wad = Wad::open(data.as_slice()).expect("mini WAD");
    let level = Level::load(&mut wad, "E1M1").expect("E1M1");
    assert!(level.validate_bsp());
    assert_eq!(level.sectors.len(), 182);
    let mut textures = TextureSet::load(&mut wad, &level).expect("textures");
    assert!(
        textures.texture_count() >= 100,
        "{}",
        textures.texture_count()
    );
    assert!(textures.flat_count() >= 40, "{}", textures.flat_count());
    let game = Game::new(level, &mut wad, &mut textures);
    assert!(!game.sprites().is_empty(), "no sprites preloaded");
    let mut renderer = Renderer::new();
    renderer.render(&game.level, &textures, &game.heights, game.view());
    renderer.draw_sprites(&textures, game.sprites(), game.view());
    let unique: std::collections::HashSet<_> = renderer.pixels.iter().copied().collect();
    assert!(
        unique.len() > 20,
        "subset render too flat: {}",
        unique.len()
    );
}
