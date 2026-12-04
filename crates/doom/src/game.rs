//! Game state: player movement and collision, hitscan combat, pickups and
//! sector specials (doors/lifts).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::consts::{MAX_STEP_HEIGHT, PLAYER_EYE, PLAYER_HEIGHT, PLAYER_RADIUS};
use crate::map::{Level, LineDef, Thing};
use crate::math::{cos_bam, point_segment_distance, sin_bam, sqrt};
use crate::render::{SectorHeights, SpriteInstance, View};
use crate::texture::TextureSet;
use crate::wad::{ReadAt, Wad};

/// Player weapon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Weapon {
    Pistol,
    Shotgun,
    Chaingun,
    Rocket,
    Plasma,
    Bfg,
    Chainsaw,
}

impl Weapon {
    pub fn name(self) -> &'static str {
        match self {
            Self::Pistol => "PISTOLE",
            Self::Shotgun => "SHOTGUN",
            Self::Chaingun => "CHAINGUN",
            Self::Rocket => "RAKETE",
            Self::Plasma => "PLASMA",
            Self::Bfg => "BFG",
            Self::Chainsaw => "KETTE",
        }
    }
}

/// Ammo classes.
pub const AMMO_BULLETS: usize = 0;
pub const AMMO_SHELLS: usize = 1;
pub const AMMO_CELLS: usize = 2;
pub const AMMO_ROCKETS: usize = 3;

/// What an item gives when picked up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemKind {
    Health(i32),
    Armor(i32),
    Ammo(usize, i32),
    Weapon(Weapon),
    Backpack,
}

/// Semantic class of a map thing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    PlayerStart,
    Decoration,
    Item(ItemKind),
    Monster { health: i32 },
}

/// Sprite/dimension metadata for one thing type.
#[derive(Clone, Copy, Debug)]
pub struct ThingInfo {
    pub sprite: &'static str,
    pub radius: f32,
    pub height: f32,
    pub category: Category,
}

/// Metadata for the things that appear in Doom/Freedoom maps.
pub fn thing_info(kind: u16) -> Option<ThingInfo> {
    let monster = |sprite: &'static str, health: i32| ThingInfo {
        sprite,
        radius: 20.0,
        height: 56.0,
        category: Category::Monster { health },
    };
    let item = |sprite: &'static str, item: ItemKind, height: f32| ThingInfo {
        sprite,
        radius: 8.0,
        height,
        category: Category::Item(item),
    };
    let decoration = |sprite: &'static str, height: f32| ThingInfo {
        sprite,
        radius: 12.0,
        height,
        category: Category::Decoration,
    };
    Some(match kind {
        1..=4 | 11 | 12 => ThingInfo {
            sprite: "PLAY",
            radius: 16.0,
            height: 56.0,
            category: Category::PlayerStart,
        },
        // Monsters.
        3004 => monster("POSS", 20),
        9 => monster("SPOS", 30),
        3001 => monster("TROO", 60),
        3002 => monster("SARG", 150),
        3006 => monster("SKUL", 100),
        3005 => monster("HEAD", 200),
        3003 => monster("BOSS", 1000),
        65 => monster("CPOS", 70),
        66 => monster("SKEL", 300),
        67 => monster("FATT", 600),
        68 => monster("BSPI", 500),
        69 => monster("VILE", 700),
        71 => monster("PAIN", 400),
        72 => monster("BOS2", 500),
        16 => monster("CYBR", 4000),
        7 => monster("SPID", 3000),
        // Health / armor.
        2011 => item("STIM", ItemKind::Health(10), 16.0),
        2012 => item("MEDI", ItemKind::Health(25), 16.0),
        2014 => item("BONU", ItemKind::Health(1), 16.0),
        2015 => item("BON2", ItemKind::Armor(1), 16.0),
        2018 => item("ARM1", ItemKind::Armor(100), 16.0),
        2019 => item("ARM2", ItemKind::Armor(200), 16.0),
        2013 => item("SOUL", ItemKind::Health(100), 20.0),
        2022 => item("PINV", ItemKind::Armor(50), 20.0),
        2023 => item("PSTR", ItemKind::Health(100), 20.0),
        // Ammo.
        2048 => item("CLIP", ItemKind::Ammo(AMMO_BULLETS, 10), 16.0),
        2049 => item("SHEL", ItemKind::Ammo(AMMO_SHELLS, 4), 16.0),
        2050 => item("CELL", ItemKind::Ammo(AMMO_CELLS, 20), 16.0),
        2051 => item("ROCK", ItemKind::Ammo(AMMO_ROCKETS, 1), 16.0),
        2046 => item("BPAK", ItemKind::Ammo(AMMO_BULLETS, 50), 16.0),
        2047 => item("SBOX", ItemKind::Ammo(AMMO_SHELLS, 20), 16.0),
        2045 => item("CELP", ItemKind::Ammo(AMMO_CELLS, 100), 16.0),
        2044 => item("BROK", ItemKind::Ammo(AMMO_ROCKETS, 5), 16.0),
        8 => item("BPAK", ItemKind::Backpack, 16.0),
        // Weapons.
        2001 => item("SHOT", ItemKind::Weapon(Weapon::Shotgun), 16.0),
        2002 => item("MGUN", ItemKind::Weapon(Weapon::Chaingun), 16.0),
        2003 => item("LAUN", ItemKind::Weapon(Weapon::Rocket), 16.0),
        2004 => item("PLAS", ItemKind::Weapon(Weapon::Plasma), 16.0),
        2005 => item("BFUG", ItemKind::Weapon(Weapon::Bfg), 16.0),
        2006 => item("CSAW", ItemKind::Weapon(Weapon::Chainsaw), 16.0),
        2007 => item("MGUN", ItemKind::Weapon(Weapon::Chaingun), 16.0),
        // Common decorations.
        2035 => decoration("BAR1", 32.0),
        47 => decoration("FCAN", 32.0),
        2010 | 2028 => decoration("COLU", 64.0),
        43 => decoration("TRE1", 64.0),
        54 => decoration("ELEC", 96.0),
        48 => decoration("ELEC", 96.0),
        60 | 58 => decoration("GOR1", 64.0),
        10 | 20 | 21 | 24 | 26 => decoration("POL1", 8.0),
        17 => decoration("FIRE", 32.0),
        _ => return None,
    })
}

/// One thing plus its preloaded sprite.
struct ThingState {
    thing: Thing,
    info: Option<ThingInfo>,
    patch: Option<usize>,
    alive: bool,
    picked: bool,
}

/// Door/lift state per sector.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DoorState {
    Idle,
    Opening,
    Open,
    Closing,
}

#[derive(Clone, Copy)]
struct Door {
    state: DoorState,
    open_height: f32,
    closed_height: f32,
    timer: i32,
    auto_close: bool,
    active: bool,
}

#[derive(Clone, Copy)]
struct Lift {
    state: DoorState,
    low: f32,
    high: f32,
    timer: i32,
    active: bool,
}

/// Player state.
#[derive(Clone, Debug)]
pub struct Player {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub angle: u16,
    pub sector: usize,
    pub floor: f32,
    pub health: i32,
    pub armor: i32,
    pub ammo: [i32; 4],
    pub weapon: Weapon,
}

/// Input for one fixed 35 Hz tick.
#[derive(Clone, Copy, Debug, Default)]
pub struct Input {
    pub forward: f32,
    pub strafe: f32,
    pub turn: f32,
    pub run: bool,
    pub use_thing: bool,
    pub fire: bool,
}

/// Side effects the app turns into sounds/UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GameEvent {
    Fire,
    Empty,
    Door,
    Lift,
    Pickup,
    Hit,
    PlayerHurt,
}

/// The complete game (level + player + mutable sector geometry).
pub struct Game {
    pub level: Level,
    pub heights: Vec<SectorHeights>,
    pub player: Player,
    pub health: i32,
    pub armor: i32,
    pub weapon: Weapon,
    pub ammo: [i32; 4],
    pub kills: u32,
    pub total_kills: u32,
    pub message: String,
    message_timer: i32,
    things: Vec<ThingState>,
    doors: Vec<Door>,
    lifts: Vec<Lift>,
    sprites: Vec<SpriteInstance>,
    events: Vec<GameEvent>,
    fire_cooldown: i32,
    tick: u64,
    muzzle_flash: i32,
}

impl Game {
    /// Build the game from a parsed level, preloading sprites through `wad`.
    pub fn new<S: ReadAt>(level: Level, wad: &mut Wad<S>, textures: &mut TextureSet) -> Self {
        let heights: Vec<SectorHeights> = level
            .sectors
            .iter()
            .map(SectorHeights::from_sector)
            .collect();
        let start = level
            .player_start
            .or_else(|| level.things.iter().find(|thing| thing.kind == 1).copied());
        let (x, y, angle) = match start {
            Some(thing) => (
                thing.x as f32,
                thing.y as f32,
                ((thing.angle as u32 * 65536) / 360) as u16,
            ),
            None => {
                let (min_x, min_y, max_x, max_y) = level.bounds();
                ((min_x + max_x) * 0.5, (min_y + max_y) * 0.5, 0)
            }
        };
        let sector = level
            .point_sector(x, y)
            .unwrap_or(0)
            .min(level.sectors.len().saturating_sub(1));
        let floor = heights.get(sector).map(|h| h.floor).unwrap_or(0.0);

        let mut things = Vec::with_capacity(level.things.len());
        let mut total_kills = 0u32;
        let mut sprite_cache: Vec<(&'static str, Option<usize>)> = Vec::new();
        for thing in &level.things {
            let info = thing_info(thing.kind);
            let mut patch = None;
            if let Some(info) = info {
                if matches!(info.category, Category::Monster { .. }) {
                    total_kills += 1;
                }
                if !matches!(info.category, Category::PlayerStart) {
                    if let Some((_, cached)) = sprite_cache
                        .iter()
                        .find(|(sprite, _)| *sprite == info.sprite)
                    {
                        patch = *cached;
                    } else {
                        patch = preload_sprite(wad, textures, info.sprite);
                        sprite_cache.push((info.sprite, patch));
                    }
                }
            }
            things.push(ThingState {
                thing: *thing,
                info,
                patch,
                alive: true,
                picked: false,
            });
        }

        let doors = level
            .sectors
            .iter()
            .map(|sector| Door {
                state: DoorState::Idle,
                open_height: sector.ceiling_height as f32,
                closed_height: sector.floor_height as f32,
                timer: 0,
                auto_close: false,
                active: false,
            })
            .collect();
        let lifts = level
            .sectors
            .iter()
            .map(|sector| Lift {
                state: DoorState::Idle,
                low: sector.floor_height as f32 - 64.0,
                high: sector.floor_height as f32,
                timer: 0,
                active: false,
            })
            .collect();

        let mut game = Self {
            level,
            heights,
            player: Player {
                x,
                y,
                z: floor + PLAYER_EYE,
                angle,
                sector,
                floor,
                health: 100,
                armor: 0,
                ammo: [50, 0, 0, 0],
                weapon: Weapon::Pistol,
            },
            health: 100,
            armor: 0,
            weapon: Weapon::Pistol,
            ammo: [50, 0, 0, 0],
            kills: 0,
            total_kills,
            message: String::from("E1M1 - Freedoom"),
            message_timer: 140,
            things,
            doors,
            lifts,
            sprites: Vec::with_capacity(256),
            events: Vec::with_capacity(16),
            fire_cooldown: 0,
            tick: 0,
            muzzle_flash: 0,
        };
        game.rebuild_sprites();
        game
    }

    pub fn tick_count(&self) -> u64 {
        self.tick
    }

    pub fn events(&self) -> &[GameEvent] {
        &self.events
    }

    pub fn muzzle_flash(&self) -> bool {
        self.muzzle_flash > 0
    }

    pub fn message_timer(&self) -> i32 {
        self.message_timer
    }

    pub fn view(&self) -> View {
        View {
            x: self.player.x,
            y: self.player.y,
            z: self.player.z,
            angle: self.player.angle,
            pitch: 0,
        }
    }

    /// All visible sprites, rebuilt after every tick.
    pub fn sprites(&self) -> &[SpriteInstance] {
        &self.sprites
    }

    fn set_message(&mut self, text: impl Into<String>) {
        self.message = text.into();
        self.message_timer = 105;
    }

    /// One fixed 35 Hz simulation step.
    pub fn tick(&mut self, input: Input) {
        self.tick += 1;
        self.events.clear();
        if self.message_timer > 0 {
            self.message_timer -= 1;
        }
        if self.fire_cooldown > 0 {
            self.fire_cooldown -= 1;
        }
        if self.muzzle_flash > 0 {
            self.muzzle_flash -= 1;
        }
        self.update_doors();
        self.update_lifts();
        self.move_player(input);
        self.pickups();
        if input.fire {
            self.fire();
        }
        if input.use_thing {
            self.use_line();
        }
        self.rebuild_sprites();
        self.sync_player_stats();
    }

    fn sync_player_stats(&mut self) {
        self.player.health = self.health;
        self.player.armor = self.armor;
        self.player.ammo = self.ammo;
        self.player.weapon = self.weapon;
    }

    fn move_player(&mut self, input: Input) {
        // Turning: 700 BAM per tick ~ 3.8 degrees.
        let turn = (input.turn.clamp(-1.0, 1.0) * 700.0) as i32;
        self.player.angle = self.player.angle.wrapping_add(turn as u16);

        let cos = cos_bam(self.player.angle);
        let sin = sin_bam(self.player.angle);
        let speed = if input.run { 48.0 } else { 24.0 };
        let forward = input.forward.clamp(-1.0, 1.0) * speed;
        let strafe = input.strafe.clamp(-1.0, 1.0) * speed * 0.8;
        // Right vector for BAM 0 (east) points south: (sin, -cos).
        let dx = cos * forward + sin * strafe;
        let dy = sin * forward - cos * strafe;
        if dx.abs() > 0.001 && self.can_move(self.player.x + dx, self.player.y) {
            self.player.x += dx;
        }
        if dy.abs() > 0.001 && self.can_move(self.player.x, self.player.y + dy) {
            self.player.y += dy;
        }
        self.update_player_floor();
    }

    fn update_player_floor(&mut self) {
        if let Some(sector) = self.level.point_sector(self.player.x, self.player.y) {
            self.player.sector = sector;
            let floor = self.heights[sector].floor;
            self.player.floor = floor;
            // Smoothly approach the floor height (stairs/lifts).
            let target = floor + PLAYER_EYE;
            let delta = target - self.player.z;
            if delta.abs() > 0.01 {
                self.player.z += delta.clamp(-8.0, 8.0);
            }
        }
    }

    fn line_blocks(&self, line: &LineDef, x: f32, y: f32) -> bool {
        let Some(&a) = self.level.vertices.get(line.v1 as usize) else {
            return false;
        };
        let Some(&b) = self.level.vertices.get(line.v2 as usize) else {
            return false;
        };
        let distance = point_segment_distance(x, y, a.x, a.y, b.x, b.y);
        if distance > PLAYER_RADIUS + 1.0 {
            return false;
        }
        let front = self.level.line_sector(line, 0);
        let back = self.level.line_sector(line, 1);
        match (front, back) {
            (_, None) => true,
            (Some(front), Some(back)) => {
                let front_h = self.heights[front];
                let back_h = self.heights[back];
                let low = front_h.floor.max(back_h.floor);
                let high = front_h.ceiling.min(back_h.ceiling);
                if high - low < PLAYER_HEIGHT {
                    return true;
                }
                // Steps too high block movement.
                if front_h.floor - self.player.floor > MAX_STEP_HEIGHT
                    || back_h.floor - self.player.floor > MAX_STEP_HEIGHT
                {
                    return true;
                }
                false
            }
            _ => true,
        }
    }

    fn can_move(&self, x: f32, y: f32) -> bool {
        // Target sector: floor/ceiling clearance and step height.
        if let Some(sector) = self.level.point_sector(x, y) {
            let heights = self.heights[sector];
            if heights.floor - self.player.floor > MAX_STEP_HEIGHT {
                return false;
            }
            if heights.ceiling - heights.floor < PLAYER_HEIGHT {
                return false;
            }
        }
        for line in &self.level.linedefs {
            // Cheap bbox pre-filter (expanded by the player radius) before
            // the exact point/segment test.
            if x < line.bbox[0] - PLAYER_RADIUS
                || x > line.bbox[2] + PLAYER_RADIUS
                || y < line.bbox[1] - PLAYER_RADIUS
                || y > line.bbox[3] + PLAYER_RADIUS
            {
                continue;
            }
            if self.line_blocks(line, x, y) {
                return false;
            }
        }
        true
    }

    fn pickups(&mut self) {
        let px = self.player.x;
        let py = self.player.y;
        for index in 0..self.things.len() {
            let (thing, info, item) = {
                let state = &self.things[index];
                if state.picked || !state.alive {
                    continue;
                }
                let Some(info) = state.info else { continue };
                let Category::Item(item) = info.category else {
                    continue;
                };
                if state.thing.flags & 0x0010 != 0 {
                    // Multiplayer-only items: ignore in single player.
                    continue;
                }
                (state.thing, info, item)
            };
            let dx = thing.x as f32 - px;
            let dy = thing.y as f32 - py;
            if dx * dx + dy * dy > (info.radius + 20.0) * (info.radius + 20.0) {
                continue;
            }
            match item {
                ItemKind::Health(amount) => {
                    if self.health >= 100 && amount <= 1 {
                        continue;
                    }
                    self.health = (self.health + amount).min(100);
                    self.set_message(alloc::format!("+{amount} Gesundheit"));
                }
                ItemKind::Armor(amount) => {
                    self.armor = (self.armor + amount).min(200);
                    self.set_message(alloc::format!("+{amount} Ruestung"));
                }
                ItemKind::Ammo(kind, amount) => {
                    self.ammo[kind] = (self.ammo[kind] + amount).min(400);
                    self.set_message(alloc::format!("+{amount} Munition"));
                }
                ItemKind::Weapon(weapon) => {
                    self.weapon = weapon;
                    self.set_message(alloc::format!("{} aufgesammelt", weapon.name()));
                    if weapon == Weapon::Shotgun && self.ammo[AMMO_SHELLS] == 0 {
                        self.ammo[AMMO_SHELLS] = 8;
                    }
                }
                ItemKind::Backpack => {
                    for ammo in &mut self.ammo {
                        *ammo += 10;
                    }
                    self.set_message("Rucksack");
                }
            }
            self.things[index].picked = true;
            self.events.push(GameEvent::Pickup);
        }
    }

    fn fire(&mut self) {
        if self.fire_cooldown > 0 {
            return;
        }
        let (ammo_kind, damage, cooldown) = match self.weapon {
            Weapon::Pistol => (AMMO_BULLETS, 12, 10),
            Weapon::Shotgun => (AMMO_SHELLS, 40, 22),
            Weapon::Chaingun => (AMMO_BULLETS, 10, 5),
            Weapon::Rocket => (AMMO_ROCKETS, 90, 30),
            Weapon::Plasma => (AMMO_CELLS, 25, 6),
            Weapon::Bfg => (AMMO_CELLS, 200, 45),
            Weapon::Chainsaw => (AMMO_BULLETS, 20, 4),
        };
        if self.ammo[ammo_kind] <= 0 {
            self.events.push(GameEvent::Empty);
            self.set_message("Keine Munition");
            self.fire_cooldown = 12;
            return;
        }
        self.ammo[ammo_kind] -= 1;
        self.fire_cooldown = cooldown;
        self.muzzle_flash = 2;
        self.events.push(GameEvent::Fire);

        let cos = cos_bam(self.player.angle);
        let sin = sin_bam(self.player.angle);
        let mut best: Option<(f32, usize)> = None;
        for (index, state) in self.things.iter().enumerate() {
            if !state.alive || state.picked {
                continue;
            }
            let Some(info) = state.info else { continue };
            if !matches!(info.category, Category::Monster { .. }) {
                continue;
            }
            let dx = state.thing.x as f32 - self.player.x;
            let dy = state.thing.y as f32 - self.player.y;
            let forward = dx * cos + dy * sin;
            if forward <= 0.0 || forward > 2048.0 {
                continue;
            }
            let lateral = (dx * sin - dy * cos).abs();
            if lateral > info.radius + 6.0 {
                continue;
            }
            if best.map_or(true, |(distance, _)| forward < distance) {
                best = Some((forward, index));
            }
        }
        if let Some((_, index)) = best {
            let health = match self.things[index].info {
                Some(ThingInfo {
                    category: Category::Monster { health },
                    ..
                }) => health,
                _ => 0,
            };
            let new_health = health - damage;
            if new_health <= 0 {
                self.things[index].alive = false;
                self.kills += 1;
                self.set_message(format!(
                    "Gegner erledigt ({}/{})",
                    self.kills, self.total_kills
                ));
            } else if let Some(info) = self.things[index].info {
                self.things[index].info = Some(ThingInfo {
                    category: Category::Monster { health: new_health },
                    ..info
                });
            }
            self.events.push(GameEvent::Hit);
        }
    }

    fn use_line(&mut self) {
        let cos = cos_bam(self.player.angle);
        let sin = sin_bam(self.player.angle);
        let mut best: Option<(f32, usize)> = None;
        for (index, line) in self.level.linedefs.iter().enumerate() {
            if line.special == 0 {
                continue;
            }
            let Some(&a) = self.level.vertices.get(line.v1 as usize) else {
                continue;
            };
            let Some(&b) = self.level.vertices.get(line.v2 as usize) else {
                continue;
            };
            let distance = point_segment_distance(self.player.x, self.player.y, a.x, a.y, b.x, b.y);
            if distance > 72.0 {
                continue;
            }
            let mid_x = (a.x + b.x) * 0.5 - self.player.x;
            let mid_y = (a.y + b.y) * 0.5 - self.player.y;
            if mid_x * cos + mid_y * sin < 0.0 {
                continue;
            }
            if best.map_or(true, |(best_distance, _)| distance < best_distance) {
                best = Some((distance, index));
            }
        }
        let Some((_, index)) = best else {
            return;
        };
        let line = self.level.linedefs[index];
        match line.special {
            1 | 2 | 3 | 4 | 31 | 26 | 27 | 28 => {
                if !matches!(line.special, 1 | 2 | 3 | 4 | 31) {
                    self.set_message("Tuer ist verschlossen");
                    return;
                }
                let mut targets = Vec::new();
                if line.tag == 0 {
                    if let Some(back) = self.level.line_sector(&line, 1) {
                        targets.push(back);
                    }
                } else {
                    for (sector_index, sector) in self.level.sectors.iter().enumerate() {
                        if sector.tag == line.tag {
                            targets.push(sector_index);
                        }
                    }
                }
                for sector in targets {
                    self.activate_door(sector, line.special);
                }
                self.events.push(GameEvent::Door);
            }
            62 | 88 => {
                let mut targets = Vec::new();
                if line.tag == 0 {
                    if let Some(back) = self.level.line_sector(&line, 1) {
                        targets.push(back);
                    }
                } else {
                    for (sector_index, sector) in self.level.sectors.iter().enumerate() {
                        if sector.tag == line.tag {
                            targets.push(sector_index);
                        }
                    }
                }
                for sector in targets {
                    self.activate_lift(sector);
                }
                self.events.push(GameEvent::Lift);
            }
            _ => {}
        }
    }

    fn activate_door(&mut self, sector: usize, special: u16) {
        if self.doors.get(sector).is_none() {
            return;
        }
        let floor = self.heights[sector].floor;
        let open = self.door_open_height(sector).max(floor + 56.0);
        let Some(door) = self.doors.get_mut(sector) else {
            return;
        };
        match special {
            3 => {
                door.state = DoorState::Closing;
                door.open_height = open;
                door.closed_height = floor;
                door.auto_close = false;
                door.active = true;
            }
            _ => {
                door.state = DoorState::Opening;
                door.open_height = open;
                door.closed_height = floor;
                door.auto_close = matches!(special, 1 | 4);
                door.active = true;
            }
        }
        self.set_message("Tuer");
    }

    fn door_open_height(&self, sector: usize) -> f32 {
        // Open to the lowest neighbouring ceiling minus four units, like Doom.
        let mut lowest = self.level.sectors[sector].ceiling_height as f32;
        let current = self.level.sectors[sector];
        for line in &self.level.linedefs {
            let front = self.level.line_sector(line, 0);
            let back = self.level.line_sector(line, 1);
            if front == Some(sector) {
                if let Some(other) = back {
                    lowest = lowest.min(self.level.sectors[other].ceiling_height as f32);
                }
            } else if back == Some(sector) {
                if let Some(other) = front {
                    lowest = lowest.min(self.level.sectors[other].ceiling_height as f32);
                }
            }
        }
        let _ = current;
        lowest - 4.0
    }

    fn activate_lift(&mut self, sector: usize) {
        let Some(lift) = self.lifts.get_mut(sector) else {
            return;
        };
        if lift.active {
            return;
        }
        lift.state = DoorState::Closing; // lower
        lift.low = self.level.sectors[sector].floor_height as f32 - 64.0;
        lift.high = self.level.sectors[sector].floor_height as f32;
        lift.timer = 0;
        lift.active = true;
        self.set_message("Lift");
    }

    fn update_doors(&mut self) {
        for sector in 0..self.doors.len() {
            let door = self.doors[sector];
            if !door.active {
                continue;
            }
            match door.state {
                DoorState::Opening => {
                    let ceiling = self.heights[sector].ceiling + 2.0;
                    if ceiling >= door.open_height {
                        self.heights[sector].ceiling = door.open_height;
                        self.doors[sector].state = DoorState::Open;
                        self.doors[sector].timer = if door.auto_close { 150 } else { 0 };
                    } else {
                        self.heights[sector].ceiling = ceiling;
                    }
                }
                DoorState::Open => {
                    if door.auto_close {
                        if self.doors[sector].timer > 0 {
                            self.doors[sector].timer -= 1;
                        } else {
                            self.doors[sector].state = DoorState::Closing;
                        }
                    }
                }
                DoorState::Closing => {
                    let ceiling = self.heights[sector].ceiling - 2.0;
                    if ceiling <= door.closed_height {
                        self.heights[sector].ceiling = door.closed_height;
                        self.doors[sector].state = DoorState::Idle;
                        self.doors[sector].active = false;
                    } else {
                        // Do not crush the player.
                        if self.player.sector == sector
                            && ceiling - self.heights[sector].floor < PLAYER_HEIGHT
                        {
                            self.doors[sector].state = DoorState::Opening;
                        } else {
                            self.heights[sector].ceiling = ceiling;
                        }
                    }
                }
                DoorState::Idle => {
                    self.doors[sector].active = false;
                }
            }
        }
    }

    fn update_lifts(&mut self) {
        for sector in 0..self.lifts.len() {
            let lift = self.lifts[sector];
            if !lift.active {
                continue;
            }
            match lift.state {
                DoorState::Closing => {
                    let floor = self.heights[sector].floor - 2.0;
                    if floor <= lift.low {
                        self.heights[sector].floor = lift.low;
                        self.lifts[sector].state = DoorState::Open;
                        self.lifts[sector].timer = 150;
                    } else {
                        self.heights[sector].floor = floor;
                        if self.player.sector == sector {
                            self.player.z += -2.0;
                        }
                    }
                }
                DoorState::Open => {
                    if self.lifts[sector].timer > 0 {
                        self.lifts[sector].timer -= 1;
                    } else {
                        self.lifts[sector].state = DoorState::Opening;
                    }
                }
                DoorState::Opening => {
                    let floor = self.heights[sector].floor + 2.0;
                    if floor >= lift.high {
                        self.heights[sector].floor = lift.high;
                        self.lifts[sector].state = DoorState::Idle;
                        self.lifts[sector].active = false;
                    } else {
                        self.heights[sector].floor = floor;
                        if self.player.sector == sector {
                            self.player.z += 2.0;
                        }
                    }
                }
                DoorState::Idle => {
                    self.lifts[sector].active = false;
                }
            }
        }
    }

    fn rebuild_sprites(&mut self) {
        self.sprites.clear();
        for state in &self.things {
            if !state.alive || state.picked {
                continue;
            }
            let Some(info) = state.info else { continue };
            let Some(patch) = state.patch else { continue };
            if matches!(info.category, Category::PlayerStart) {
                continue;
            }
            let sector = self
                .level
                .point_sector(state.thing.x as f32, state.thing.y as f32)
                .unwrap_or(0);
            let floor = self.heights.get(sector).map(|h| h.floor).unwrap_or(0.0);
            let light = self
                .level
                .sectors
                .get(sector)
                .map(|s| s.light)
                .unwrap_or(160);
            // Rotate the thing's angle but always show the front frame; this
            // is a billboard renderer, not a 3D sprite-direction renderer.
            let width = info.radius * 2.0;
            self.sprites.push(SpriteInstance {
                x: state.thing.x as f32,
                y: state.thing.y as f32,
                z: floor + info.height * 0.5,
                width,
                height: info.height,
                light,
                patch,
            });
        }
    }

    /// Player's facing angle in degrees (HUD/debug).
    pub fn angle_degrees(&self) -> u32 {
        (self.player.angle as u32 * 360) / 65536
    }

    /// Ammo count for the currently selected weapon (HUD).
    pub fn current_ammo(&self) -> i32 {
        let kind = match self.weapon {
            Weapon::Pistol | Weapon::Chaingun => AMMO_BULLETS,
            Weapon::Shotgun => AMMO_SHELLS,
            Weapon::Plasma | Weapon::Bfg => AMMO_CELLS,
            Weapon::Rocket => AMMO_ROCKETS,
            Weapon::Chainsaw => AMMO_BULLETS,
        };
        self.ammo[kind]
    }

    /// Distance to the nearest visible monster (debug/HUD).
    pub fn nearest_monster(&self) -> Option<f32> {
        let mut best: Option<f32> = None;
        for state in &self.things {
            if !state.alive || state.picked {
                continue;
            }
            if let Some(ThingInfo {
                category: Category::Monster { .. },
                ..
            }) = state.info
            {
                let dx = state.thing.x as f32 - self.player.x;
                let dy = state.thing.y as f32 - self.player.y;
                let distance = sqrt(dx * dx + dy * dy);
                if best.map_or(true, |value| distance < value) {
                    best = Some(distance);
                }
            }
        }
        best
    }
}

/// Find the first existing sprite lump for `base`, trying rotations/frames.
pub fn preload_sprite<S: ReadAt>(
    wad: &mut Wad<S>,
    textures: &mut TextureSet,
    base: &str,
) -> Option<usize> {
    for frame in ['A', 'B', 'C', 'D'] {
        for rotation in 0..9 {
            let name = format!("{base}{frame}{rotation}");
            if wad.find(&name).is_none() {
                continue;
            }
            if let Ok(Some(index)) = textures.sprite(wad, &name) {
                return Some(index);
            }
        }
    }
    None
}
