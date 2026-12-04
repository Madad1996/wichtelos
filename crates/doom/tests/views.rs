use rkos_doom::game::Game;
use rkos_doom::map::Level;
use rkos_doom::render::{Renderer, SCREEN_HEIGHT, SCREEN_WIDTH};
use rkos_doom::texture::TextureSet;
use rkos_doom::wad::Wad;
use std::io::Write;
use std::path::PathBuf;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}
fn ppm(path: &PathBuf, w: usize, h: usize, pixels: &[u32]) {
    let mut f = std::fs::File::create(path).unwrap();
    write!(f, "P6\n{w} {h}\n255\n").unwrap();
    let mut b = Vec::with_capacity(pixels.len() * 3);
    for p in pixels {
        b.push(((p >> 16) & 255) as u8);
        b.push(((p >> 8) & 255) as u8);
        b.push((p & 255) as u8);
    }
    f.write_all(&b).unwrap();
}
#[test]
fn dump_views() {
    let Some(data) = std::fs::read(root().join("roms/freedoom1.wad")).ok() else {
        return;
    };
    let mut wad = Wad::open(data.as_slice()).unwrap();
    let level = Level::load(&mut wad, "E1M1").unwrap();
    let mut textures = TextureSet::load(&mut wad, &level).unwrap();
    let mut game = Game::new(level, &mut wad, &mut textures);
    let mut r = Renderer::new();
    for (i, angle) in [0u16, 0x4000, 0x8000, 0xc000].iter().enumerate() {
        game.player.angle = *angle;
        let view = game.view();
        r.render(&game.level, &textures, &game.heights, view);
        r.draw_sprites(&textures, game.sprites(), view);
        ppm(
            &root().join(format!("build/doom-view{i}.ppm")),
            SCREEN_WIDTH,
            SCREEN_HEIGHT,
            &r.pixels,
        );
        eprintln!(
            "angle {i}: nodes={} segs={} walls={}",
            r.nodes_visited, r.segs_visited, r.walls_drawn
        );
    }
    // Top-down sector map with linedefs.
    let (minx, miny, maxx, maxy) = game.level.bounds();
    let size = 600usize;
    let scale = ((size as f32) / (maxx - minx)).min((size as f32) / (maxy - miny));
    let w = size;
    let h = size;
    let mut pixels = vec![0x00101010u32; w * h];
    for y in 0..h {
        for x in 0..w {
            let wx = minx + x as f32 / scale;
            let wy = maxy - y as f32 / scale;
            if let Some(s) = game.level.point_sector(wx, wy) {
                let sec = &game.level.sectors[s];
                let base = textures.floor_color(sec);
                let shade = 0.4 + 0.6 * (sec.light as f32 / 255.0);
                let r = (((base >> 16) & 255) as f32 * shade) as u32;
                let g = (((base >> 8) & 255) as f32 * shade) as u32;
                let b = ((base & 255) as f32 * shade) as u32;
                pixels[y * w + x] = (r << 16) | (g << 8) | b;
            }
        }
    }
    let line_color = 0x00ffffffu32;
    for line in &game.level.linedefs {
        let a = game.level.vertices[line.v1 as usize];
        let b = game.level.vertices[line.v2 as usize];
        let x0 = ((a.x - minx) * scale) as i32;
        let y0 = ((maxy - a.y) * scale) as i32;
        let x1 = ((b.x - minx) * scale) as i32;
        let y1 = ((maxy - b.y) * scale) as i32;
        let color = if line.is_two_sided() {
            0x00808080
        } else {
            line_color
        };
        for step in 0..=80 {
            let t = step as f32 / 80.0;
            let xx = (x0 as f32 + (x1 - x0) as f32 * t) as i32;
            let yy = (y0 as f32 + (y1 - y0) as f32 * t) as i32;
            if xx >= 0 && yy >= 0 && (xx as usize) < w && (yy as usize) < h {
                pixels[yy as usize * w + xx as usize] = color;
            }
        }
    }
    let px = (((game.player.x - minx) * scale) as i32).clamp(0, w as i32 - 1) as usize;
    let py = (((maxy - game.player.y) * scale) as i32).clamp(0, h as i32 - 1) as usize;
    for yy in py.saturating_sub(4)..=(py + 4).min(h - 1) {
        for xx in px.saturating_sub(4)..=(px + 4).min(w - 1) {
            pixels[yy * w + xx] = 0x00ff0000;
        }
    }
    ppm(&root().join("build/doom-topdown.ppm"), w, h, &pixels);
    eprintln!(
        "player start sector {} floor {} ceil {}",
        game.player.sector,
        game.level.sectors[game.player.sector].floor_height,
        game.level.sectors[game.player.sector].ceiling_height
    );
}
