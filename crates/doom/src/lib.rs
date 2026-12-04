//! `rkos-doom`: a `no_std` + `alloc` Doom engine core for rkos.
//!
//! The parser and the level model are ported from / modelled after
//! [rust-doom](https://github.com/cristicbz/rust-doom) (MIT, Copyright (c)
//! 2014 Cristian Coban); see `THIRD_PARTY.md`. The renderer is an original
//! software rasterizer (no OpenGL) that writes 8-bit indexed pixels; the app
//! converts them through `PLAYPAL` into an XRGB8888 `SurfaceBuffer`.
//!
//! The crate is platform independent: [`wad::ReadAt`] hides the backing store,
//! so host tests use a `&[u8]` while the rkos app streams the WAD through the
//! VFS (`lseek` + `read`) and never loads the whole 28 MB file.

#![cfg_attr(not(test), no_std)]
#![allow(clippy::cast_possible_truncation)]
#![allow(clippy::cast_lossless)]
#![allow(clippy::needless_range_loop)]

extern crate alloc;

pub mod game;
pub mod map;
pub mod math;
pub mod render;
pub mod texture;
pub mod wad;

mod sin_table;

pub use game::{Game, GameEvent, Input, Player};
pub use map::Level;
pub use render::{Renderer, SCREEN_HEIGHT, SCREEN_WIDTH, VIEW_HEIGHT};
pub use texture::{Palette, TextureSet};
pub use wad::{ReadAt, Wad, WadError};

/// WAD locations in search order.
///
/// The writable FAT data disk (`/disk`) is the primary location since the
/// system package stopped shipping the WAD; `/roms` stays as a fallback for
/// older images and initramfs ROMs.
pub const WAD_PATHS: [&str; 2] = ["/disk/roms/freedoom1.wad", "/roms/freedoom1.wad"];

/// First [`WAD_PATHS`] entry for which `exists` returns true.
pub fn find_wad<F>(mut exists: F) -> Option<&'static str>
where
    F: FnMut(&str) -> bool,
{
    for path in WAD_PATHS {
        if exists(path) {
            return Some(path);
        }
    }
    None
}

/// Error shown when neither location has a WAD; names both paths.
pub fn wad_missing_message() -> &'static str {
    "FREEDOOM1.WAD FEHLT - /DISK/ROMS ODER /ROMS - SIEHE DOCS/DOOM.MD"
}

/// Geometry / physics constants shared by game and renderer.
pub mod consts {
    /// Doom units per map unit (map units are already Doom units).
    pub const PLAYER_RADIUS: f32 = 16.0;
    pub const PLAYER_HEIGHT: f32 = 56.0;
    pub const PLAYER_EYE: f32 = 41.0;
    pub const MAX_STEP_HEIGHT: f32 = 24.0;
    pub const TIC_SECONDS: f32 = 1.0 / 35.0;
}
