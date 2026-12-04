//! Doom for rkos: Freedoom E1M1 rendered by a `no_std` software rasterizer
//! into the framework's XRGB8888 surface.
//!
//! The WAD is streamed through the VFS (`lseek`/`read`), never loaded as a
//! whole. The simulation runs at the original 35 Hz; rendering is decoupled
//! and only happens after a tick (or on the first frame).

#![no_std]
#![no_main]

extern crate alloc;

use alloc::rc::Rc;
use alloc::string::String;
use core::cell::RefCell;

use rkos_app::{app_main, App, AppKey};
use rkos_audio::Sound;
use rkos_doom::game::{Game, GameEvent};
use rkos_doom::map::Level;
use rkos_doom::render::{Renderer, SCREEN_HEIGHT, SCREEN_WIDTH};
use rkos_doom::texture::{texture_summary, TextureSet};
use rkos_doom::wad::{ReadAt, Wad};
use rkos_doom::Input;

const TICK_MS: f32 = 1000.0 / 35.0;

/// `ReadAt` adapter over the framework's random-access VFS file.
struct FileSource {
    file: rkos_app::vfs::File,
}

impl ReadAt for FileSource {
    fn len(&self) -> u64 {
        self.file.len()
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> bool {
        self.file.read_at(offset, buf)
    }
}

#[derive(Default)]
struct InputState {
    forward: i8,
    strafe: i8,
    turn: i8,
    fire: bool,
    use_pending: bool,
}

impl InputState {
    fn key(&mut self, key: AppKey, pressed: bool) {
        match key {
            AppKey::Char('w') | AppKey::Char('W') | AppKey::Up => {
                self.forward = if pressed { 1 } else { 0 };
            }
            AppKey::Char('s') | AppKey::Char('S') | AppKey::Down => {
                self.forward = if pressed { -1 } else { 0 };
            }
            AppKey::Char('a') | AppKey::Char('A') => {
                self.strafe = if pressed { -1 } else { 0 };
            }
            AppKey::Char('d') | AppKey::Char('D') => {
                self.strafe = if pressed { 1 } else { 0 };
            }
            AppKey::Left => {
                self.turn = if pressed { -1 } else { 0 };
            }
            AppKey::Right => {
                self.turn = if pressed { 1 } else { 0 };
            }
            AppKey::Char(' ') => {
                self.fire = pressed;
            }
            AppKey::Char('e') | AppKey::Char('E') => {
                if pressed {
                    self.use_pending = true;
                }
            }
            _ => {}
        }
    }

    fn consume(&mut self) -> Input {
        Input {
            forward: self.forward as f32,
            strafe: self.strafe as f32,
            turn: self.turn as f32,
            run: true,
            use_thing: core::mem::take(&mut self.use_pending),
            fire: self.fire,
        }
    }
}

struct Doom {
    started: bool,
    loaded: bool,
    failed: Option<String>,
    textures: Option<TextureSet>,
    game: Option<Game>,
    renderer: Renderer,
    input: InputState,
    last_ms: u64,
    accumulator: f32,
    fps: u32,
    frames: u32,
    fps_ms: u64,
    hud: String,
    load_ms: u64,
    rendered_once: bool,
    render_count: u32,
    key_logs: u32,
}

impl Doom {
    fn new() -> Self {
        Self {
            started: false,
            loaded: false,
            failed: None,
            textures: None,
            game: None,
            renderer: Renderer::new(),
            input: InputState::default(),
            last_ms: 0,
            accumulator: 0.0,
            fps: 0,
            frames: 0,
            fps_ms: 0,
            hud: String::new(),
            load_ms: 0,
            rendered_once: false,
            render_count: 0,
            key_logs: 0,
        }
    }

    fn key(&mut self, key: AppKey, pressed: bool) {
        if self.key_logs < 12 {
            self.key_logs += 1;
            rkos_log::logln!("doom: key {:?} pressed={}", key, pressed);
        }
        self.input.key(key, pressed);
    }

    fn load(&mut self) {
        let started = rkos_app::runtime::monotonic_ms();
        // /disk/roms first (writable data disk), then the packaged /roms.
        let Some(path) =
            rkos_doom::find_wad(|candidate| rkos_app::vfs::File::open(candidate).is_some())
        else {
            self.failed = Some(String::from(rkos_doom::wad_missing_message()));
            return;
        };
        let Some(file) = rkos_app::vfs::File::open(path) else {
            self.failed = Some(String::from(rkos_doom::wad_missing_message()));
            return;
        };
        rkos_log::logln!("doom: WAD {} geoeffnet, {} Bytes", path, file.len());
        let mut wad = match Wad::open(FileSource { file }) {
            Ok(wad) => wad,
            Err(error) => {
                self.failed = Some(alloc::format!("{path}: {}", error.message()));
                return;
            }
        };
        rkos_log::logln!("doom: WAD-Verzeichnis {} Lumps", wad.lump_count());
        rkos_log::logln!("doom: E1M1 Marker bei {:?}", wad.find("E1M1"));
        let level = match Level::load(&mut wad, "E1M1") {
            Ok(level) => level,
            Err(error) => {
                rkos_log::logln!("doom: E1M1 Fehler: {:?}", error);
                self.failed = Some(alloc::format!("Karte: {}", error.message()));
                return;
            }
        };
        rkos_log::logln!(
            "doom: Karte {} mit {} Sektoren, {} Linedefs",
            level.name,
            level.sectors.len(),
            level.linedefs.len()
        );
        let mut textures = match TextureSet::load(&mut wad, &level) {
            Ok(textures) => textures,
            Err(error) => {
                self.failed = Some(alloc::format!("Texturen: {}", error.message()));
                return;
            }
        };
        let game = Game::new(level, &mut wad, &mut textures);
        self.load_ms = rkos_app::runtime::monotonic_ms().saturating_sub(started);
        rkos_log::logln!(
            "doom: {} geladen, {} Things, {} Gegner, Ladezeit {} ms",
            path,
            game.level.things.len(),
            game.total_kills,
            self.load_ms
        );
        rkos_log::logln!("doom: {}", texture_summary(&textures));
        self.textures = Some(textures);
        self.game = Some(game);
        self.loaded = true;
        self.last_ms = rkos_app::runtime::monotonic_ms();
    }

    fn update(&mut self, now: u64) -> bool {
        if self.last_ms == 0 {
            self.last_ms = now;
        }
        let delta = now.saturating_sub(self.last_ms).min(250) as f32;
        self.last_ms = now;
        self.accumulator = (self.accumulator + delta).min(250.0);
        let mut ticks = 0;
        while self.accumulator >= TICK_MS && ticks < 6 {
            let input = self.input.consume();
            if let Some(game) = self.game.as_mut() {
                game.tick(input);
            }
            self.accumulator -= TICK_MS;
            ticks += 1;
        }
        if ticks > 0 {
            if let Some(game) = self.game.as_ref() {
                for event in game.events() {
                    let sound = match event {
                        GameEvent::Fire => Sound::Click,
                        GameEvent::Empty => Sound::Error,
                        GameEvent::Door | GameEvent::Lift => Sound::Notify,
                        GameEvent::Pickup => Sound::Ok,
                        GameEvent::Hit => Sound::Click,
                        GameEvent::PlayerHurt => Sound::Error,
                    };
                    rkos_app::audio::play(sound);
                }
            }
            self.frames += ticks as u32;
            if now.saturating_sub(self.fps_ms) >= 1000 {
                self.fps = self.frames;
                self.frames = 0;
                self.fps_ms = now;
            }
        }
        ticks > 0
    }

    fn draw_failure(&mut self) {
        let renderer = &mut self.renderer;
        renderer.fill_rect(0, 0, SCREEN_WIDTH as i32, SCREEN_HEIGHT as i32, 0x0010_1018);
        renderer.draw_text(24, 40, "RKOS DOOM", 0x00e0_c040, 2);
        renderer.draw_text(24, 88, "STARTET NICHT", 0x00ff_5050, 1);
        let message = self.failed.as_deref().unwrap_or("UNBEKANNTER FEHLER");
        let mut y = 112;
        for line in message.split(" - ") {
            renderer.draw_text(24, y, line, 0x00e0_e0e0, 1);
            y += 18;
        }
        renderer.draw_text(24, 160, "WAD NACH /DISK/ROMS/FREEDOOM1.WAD", 0x00a0_a0a0, 1);
        renderer.draw_text(24, 176, "ODER /ROMS/FREEDOOM1.WAD - DOCS/DOOM.MD", 0x00a0_a0a0, 1);
    }

    fn draw_loading(&mut self) {
        let renderer = &mut self.renderer;
        renderer.fill_rect(0, 0, SCREEN_WIDTH as i32, SCREEN_HEIGHT as i32, 0x0010_1820);
        renderer.draw_text(64, 56, "RKOS DOOM", 0x00e0_c040, 2);
        renderer.draw_text(48, 104, "LADE FREEDOOM1.WAD", 0x00d0_d0d0, 1);
        renderer.draw_text(48, 120, "BSP, TEXTUREN, SPRITES ...", 0x0080_9090, 1);
        renderer.draw_text(48, 168, "35 HZ SOFTWARE-RENDERER", 0x0060_7070, 1);
    }

    fn draw_scene(&mut self, surface: &mut rkos_app::Surface) {
        let now = rkos_app::runtime::monotonic_ms();
        if !self.started {
            self.started = true;
            self.draw_loading();
            self.blit(surface);
            return;
        }
        if !self.loaded && self.failed.is_none() {
            self.load();
            if self.loaded {
                self.accumulator = TICK_MS;
            }
        }
        if self.failed.is_some() {
            self.draw_failure();
            self.blit(surface);
            return;
        }
        let updated = self.update(now);
        if !updated && self.rendered_once {
            return;
        }
        let Some(game) = self.game.as_ref() else {
            return;
        };
        let Some(textures) = self.textures.as_ref() else {
            return;
        };
        let view = game.view();
        let render_start = rkos_app::runtime::monotonic_ms();
        self.renderer
            .render(&game.level, textures, &game.heights, view);
        self.renderer.draw_sprites(textures, game.sprites(), view);
        let fps = self.fps;
        let renderer = &mut self.renderer;
        let hud = &mut self.hud;
        draw_hud(renderer, game, hud, fps);
        let render_done = rkos_app::runtime::monotonic_ms();
        self.blit(surface);
        self.rendered_once = true;
        self.render_count = self.render_count.wrapping_add(1);
        if self.render_count % 32 == 0 {
            let now = rkos_app::runtime::monotonic_ms();
            rkos_log::logln!(
                "doom: frame {}: render {} ms, blit {} ms, fps {}",
                self.render_count,
                render_done.saturating_sub(render_start),
                now.saturating_sub(render_done),
                self.fps
            );
        }
    }

    fn blit(&mut self, surface: &mut rkos_app::Surface) {
        let width = surface.width() as usize;
        let height = surface.height() as usize;
        let dst_stride = surface.stride() as usize / 4;
        let scale = (width / SCREEN_WIDTH).min(height / SCREEN_HEIGHT).max(1);
        if scale > 1 {
            let pixels = surface.pixels_mut();
            self.renderer.blit_scaled(pixels, dst_stride, scale);
        } else if width >= SCREEN_WIDTH && height >= SCREEN_HEIGHT {
            let pixels = surface.pixels_mut();
            self.renderer.blit_scaled(pixels, dst_stride, 1);
        }
    }
}

fn draw_hud(renderer: &mut Renderer, game: &Game, hud: &mut String, fps: u32) {
    use core::fmt::Write as _;
    let bar_top = SCREEN_HEIGHT as i32 - 32;
    renderer.fill_rect(0, bar_top, SCREEN_WIDTH as i32, 32, 0x0010_1010);
    renderer.fill_rect(0, bar_top, SCREEN_WIDTH as i32, 1, 0x00a0_7040);

    hud.clear();
    let _ = write!(
        hud,
        "HEALTH {:3}  ARMOR {:3}  AMMO {:3}",
        game.health,
        game.armor,
        game.current_ammo()
    );
    let health_color = if game.health <= 30 {
        0x00ff_5050
    } else {
        0x00e0_e0e0
    };
    renderer.draw_text(6, bar_top + 1, hud, health_color, 1);

    hud.clear();
    let _ = write!(
        hud,
        "{}  KILLS {}/{}  FPS {}",
        game.weapon.name(),
        game.kills,
        game.total_kills,
        fps
    );
    renderer.draw_text(6, bar_top + 17, hud, 0x00c0_c0c0, 1);

    if game.message_timer() > 0 {
        renderer.draw_text(6, 6, &game.message, 0x0000_0000, 1);
        renderer.draw_text(5, 5, &game.message, 0x00ff_e060, 1);
    }
    let cx = SCREEN_WIDTH as i32 / 2;
    let cy = SCREEN_HEIGHT as i32 / 2;
    renderer.fill_rect(cx - 4, cy, 3, 1, 0x00e0_e0e0);
    renderer.fill_rect(cx + 2, cy, 3, 1, 0x00e0_e0e0);
    renderer.fill_rect(cx, cy - 4, 1, 3, 0x00e0_e0e0);
    renderer.fill_rect(cx, cy + 2, 1, 3, 0x00e0_e0e0);
    if game.muzzle_flash() {
        renderer.fill_rect(cx - 8, cy + 8, 16, 4, 0x00ff_d040);
    }
}

fn main(app: &mut App) {
    app.window("Doom", 640, 400);
    app.set_animated(true);
    let doom = Rc::new(RefCell::new(Doom::new()));
    let frame_state = Rc::clone(&doom);
    app.on_frame(move |surface| {
        frame_state.borrow_mut().draw_scene(surface);
    });
    let key_state = Rc::clone(&doom);
    app.on_key_event(move |key, pressed| {
        key_state.borrow_mut().key(key, pressed);
    });
}

app_main!(main);
