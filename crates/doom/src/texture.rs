//! Palette, wall textures (TEXTURE1/TEXTURE2 + PNAMES patches), flat colours
//! and sprite patches.
//!
//! Texture composition follows the Doom format description and rust-doom's
//! `texture` module; the code here is a fresh `no_std` implementation because
//! rust-doom composes textures into OpenGL texture objects.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::map::{Level, Sector};
use crate::wad::{name_eq, name_to_string, normalize_name, ReadAt, Wad, WadError};

/// Number of light levels used by the software renderer.
pub const LIGHT_LEVELS: usize = 16;
/// Transparent texel marker (palette indices are 0..=255).
pub const TRANSPARENT: u16 = 0xffff;

/// Doom palette plus pre-shaded XRGB variants.
#[derive(Clone)]
pub struct Palette {
    /// 256 opaque `0x00RRGGBB` colours (PLAYPAL palette 0).
    pub colors: [u32; 256],
    /// `shade[level][index]` for the software renderer.
    pub shade: [[u32; LIGHT_LEVELS]; 256],
}

impl Palette {
    /// Fallback palette if PLAYPAL is missing.
    pub fn fallback() -> Self {
        let mut colors = [0u32; 256];
        for (index, color) in colors.iter_mut().enumerate() {
            let value = index as u32;
            *color = (value << 16) | (value << 8) | value;
        }
        Self::from_colors(colors)
    }

    /// Parse the first 768 bytes of PLAYPAL.
    pub fn from_playpal(data: &[u8]) -> Option<Self> {
        if data.len() < 768 {
            return None;
        }
        let mut colors = [0u32; 256];
        for index in 0..256 {
            let base = index * 3;
            colors[index] = ((data[base] as u32) << 16)
                | ((data[base + 1] as u32) << 8)
                | data[base + 2] as u32;
        }
        Some(Self::from_colors(colors))
    }

    pub fn from_colors(colors: [u32; 256]) -> Self {
        let mut shade = [[0u32; LIGHT_LEVELS]; 256];
        for level in 0..LIGHT_LEVELS {
            // 0 = almost black, 15 = full brightness; gamma 1.2 keeps the
            // dark end readable on the QEMU display.
            let factor = if level + 1 == LIGHT_LEVELS {
                1.0f32
            } else {
                let normalized = (level as f32 + 1.0) / LIGHT_LEVELS as f32;
                0.10 + 0.90 * libm_powf(normalized, 1.2)
            };
            for index in 0..256 {
                let color = colors[index];
                let r = ((color >> 16) & 0xff) as f32 * factor;
                let g = ((color >> 8) & 0xff) as f32 * factor;
                let b = (color & 0xff) as f32 * factor;
                shade[index][level] = ((r as u32) << 16) | ((g as u32) << 8) | (b as u32);
            }
        }
        Self { colors, shade }
    }

    pub fn color(&self, index: u8) -> u32 {
        self.colors[index as usize]
    }

    /// Shaded colour for a palette index (light 0..=255).
    pub fn shaded(&self, index: u8, light: u16) -> u32 {
        let level = (light as usize >> 4).min(LIGHT_LEVELS - 1);
        self.shade[index as usize][level]
    }

    /// Shade an arbitrary RGB colour with a sector light level.
    pub fn shade_rgb(&self, rgb: u32, light: u16) -> u32 {
        let level = (light as usize >> 4).min(LIGHT_LEVELS - 1);
        let factor = if level + 1 == LIGHT_LEVELS {
            1.0f32
        } else {
            0.10 + 0.90 * libm_powf((level as f32 + 1.0) / LIGHT_LEVELS as f32, 1.2)
        };
        let r = (((rgb >> 16) & 0xff) as f32 * factor) as u32;
        let g = (((rgb >> 8) & 0xff) as f32 * factor) as u32;
        let b = ((rgb & 0xff) as f32 * factor) as u32;
        (r << 16) | (g << 8) | b
    }
}

/// `f32::powf` is only available in `std`; this is a small `exp(1.2 ln x)`
/// for x in (0, 1], used only while building the static shade table.
fn libm_powf(x: f32, y: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    exp_approx(y * ln_approx(x))
}

fn ln_approx(x: f32) -> f32 {
    let mut mantissa = x;
    let mut exponent = 0i32;
    while mantissa < 0.5 {
        mantissa *= 2.0;
        exponent += 1;
    }
    while mantissa >= 1.0 {
        mantissa *= 0.5;
        exponent -= 1;
    }
    // ln(m) for m in [0.5, 1) via atanh series.
    let t = (mantissa - 1.0) / (mantissa + 1.0);
    let t2 = t * t;
    let ln_m = 2.0 * t * (1.0 + t2 / 3.0 + t2 * t2 / 5.0 + t2 * t2 * t2 / 7.0);
    ln_m - exponent as f32 * core::f32::consts::LN_2
}

fn exp_approx(z: f32) -> f32 {
    // e^z for z <= 0; reduce by halving until |z| <= 0.5, then square.
    let mut x = z;
    let mut squarings = 0;
    while x < -0.5 && squarings < 20 {
        x *= 0.5;
        squarings += 1;
    }
    let term = 1.0 + x + x * x * 0.5 + x * x * x / 6.0 + x * x * x * x / 24.0;
    let mut result = term;
    for _ in 0..squarings {
        result *= result;
    }
    if result < 0.0 {
        0.0
    } else {
        result
    }
}

/// One decoded patch (wall texture piece or sprite frame).
#[derive(Clone)]
pub struct Patch {
    pub width: u16,
    pub height: u16,
    pub left: i16,
    pub top: i16,
    /// Row-major texels; [`TRANSPARENT`] where nothing is drawn.
    pub pixels: Vec<u16>,
}

impl Patch {
    pub fn texel(&self, x: usize, y: usize) -> u16 {
        self.pixels[y * self.width as usize + x]
    }
}

/// One composed wall texture.
#[derive(Clone)]
pub struct Texture {
    pub name: [u8; 8],
    pub width: u16,
    pub height: u16,
    /// Row-major texels; [`TRANSPARENT`] where nothing is drawn.
    pub pixels: Vec<u16>,
}

impl Texture {
    pub fn texel(&self, x: usize, y: usize) -> u16 {
        self.pixels[y * self.width as usize + x]
    }

    pub fn display_name(&self) -> String {
        name_to_string(&self.name)
    }
}

/// One 64x64 flat texture (raw Doom flat lump) plus its average colour.
#[derive(Clone)]
pub struct Flat {
    pub name: [u8; 8],
    pub rgb: u32,
    pub pixels: Vec<u8>,
}

/// All graphics needed by the level renderer.
pub struct TextureSet {
    pub palette: Palette,
    textures: Vec<Texture>,
    flats: Vec<Flat>,
    sprites: Vec<(String, Patch)>,
    texture2_available: bool,
    scratch: Vec<u8>,
}

impl TextureSet {
    /// Load the palette, textures referenced by `level` and flat colours.
    pub fn load<S: ReadAt>(wad: &mut Wad<S>, level: &Level) -> Result<Self, WadError> {
        let playpal = wad.read_lump_named("PLAYPAL").unwrap_or_default();
        let palette = Palette::from_playpal(&playpal).unwrap_or_else(Palette::fallback);

        let pnames_index = wad.find("PNAMES").ok_or(WadError::BadMap)?;
        let pnames_data = wad.read_lump(pnames_index)?;
        let pnames = parse_pnames(&pnames_data)?;

        let mut defs = Vec::new();
        if let Some(index) = wad.find("TEXTURE1") {
            let data = wad.read_lump(index)?;
            parse_texture_defs(&data, &mut defs)?;
        }
        let texture2_available = wad.find("TEXTURE2").is_some();
        if let Some(index) = wad.find("TEXTURE2") {
            let data = wad.read_lump(index)?;
            parse_texture_defs(&data, &mut defs)?;
        }
        if defs.is_empty() {
            return Err(WadError::BadMap);
        }

        // Which wall textures does this map actually use?
        let mut wanted: Vec<[u8; 8]> = Vec::new();
        let push = |name: [u8; 8], wanted: &mut Vec<[u8; 8]>| {
            if name[0] == 0 || name_eq(&name, "-") || name_eq(&name, "F_SKY1") {
                return;
            }
            if !wanted.contains(&name) {
                wanted.push(name);
            }
        };
        for side in &level.sidedefs {
            push(side.upper, &mut wanted);
            push(side.lower, &mut wanted);
            push(side.middle, &mut wanted);
        }

        let mut scratch = Vec::new();
        let mut textures = Vec::with_capacity(wanted.len());
        for name in wanted {
            let Some(def) = defs.iter().find(|def| def.name == name) else {
                continue;
            };
            let mut texture = Texture {
                name,
                width: def.width,
                height: def.height,
                pixels: vec![TRANSPARENT; def.width as usize * def.height as usize],
            };
            for patch_ref in &def.patches {
                let Some(patch_name) = pnames.get(patch_ref.patch as usize) else {
                    continue;
                };
                let patch_name = name_to_string(patch_name);
                let Some(patch) = load_patch(wad, &patch_name, &mut scratch)? else {
                    continue;
                };
                blit_patch(&mut texture, &patch, patch_ref.x, patch_ref.y);
            }
            textures.push(texture);
        }

        // Flat colours: average the 64x64 raw lump through the palette.
        let mut flats = Vec::new();
        let mut flat_names: Vec<[u8; 8]> = Vec::new();
        for sector in &level.sectors {
            for name in [sector.floor_tex, sector.ceiling_tex] {
                if name[0] == 0 || name_eq(&name, "F_SKY1") || name_eq(&name, "-") {
                    continue;
                }
                if !flat_names.contains(&name) {
                    flat_names.push(name);
                }
            }
        }
        for name in flat_names {
            let text = name_to_string(&name);
            let Some(index) = wad.find(&text) else {
                continue;
            };
            wad.read_lump_into(index, &mut scratch)?;
            if scratch.len() < 4096 {
                continue;
            }
            let rgb = average_flat(&scratch, &palette);
            flats.push(Flat {
                name,
                rgb,
                pixels: scratch[..4096].to_vec(),
            });
        }

        Ok(Self {
            palette,
            textures,
            flats,
            sprites: Vec::new(),
            texture2_available,
            scratch,
        })
    }

    pub fn texture_count(&self) -> usize {
        self.textures.len()
    }

    pub fn flat_count(&self) -> usize {
        self.flats.len()
    }

    pub fn has_texture2(&self) -> bool {
        self.texture2_available
    }

    pub fn find(&self, name: &[u8; 8]) -> Option<usize> {
        self.textures
            .iter()
            .position(|texture| texture.name == *name)
    }

    pub fn texture(&self, index: usize) -> Option<&Texture> {
        self.textures.get(index)
    }

    /// Flat colour for a sector texture name.
    pub fn flat_color(&self, name: &[u8; 8]) -> Option<u32> {
        self.flats
            .iter()
            .find(|flat| flat.name == *name)
            .map(|flat| flat.rgb)
    }

    /// Flat index for a sector texture name.
    pub fn flat_id(&self, name: &[u8; 8]) -> Option<usize> {
        self.flats.iter().position(|flat| flat.name == *name)
    }

    pub fn flat(&self, index: usize) -> Option<&Flat> {
        self.flats.get(index)
    }

    /// Sector floor colour (fallback: grey/brown).
    pub fn floor_color(&self, sector: &Sector) -> u32 {
        self.flat_color(&sector.floor_tex).unwrap_or(0x0060_5040)
    }

    /// Sector ceiling colour (sky is handled separately).
    pub fn ceiling_color(&self, sector: &Sector) -> u32 {
        self.flat_color(&sector.ceiling_tex).unwrap_or(0x0040_4050)
    }

    pub fn is_sky(sector: &Sector) -> bool {
        name_eq(&sector.ceiling_tex, "F_SKY1")
    }

    /// Load (and cache) a sprite patch by Doom lump name (e.g. `TROOA0`).
    pub fn sprite<S: ReadAt>(
        &mut self,
        wad: &mut Wad<S>,
        name: &str,
    ) -> Result<Option<usize>, WadError> {
        if let Some(index) = self
            .sprites
            .iter()
            .position(|(cached, _)| cached.eq_ignore_ascii_case(name))
        {
            return Ok(Some(index));
        }
        let mut scratch = core::mem::take(&mut self.scratch);
        let loaded = load_patch(wad, name, &mut scratch);
        self.scratch = scratch;
        let Some(patch) = loaded? else {
            return Ok(None);
        };
        self.sprites.push((String::from(name), patch));
        Ok(Some(self.sprites.len() - 1))
    }

    pub fn sprite_patch(&self, index: usize) -> Option<&Patch> {
        self.sprites.get(index).map(|(_, patch)| patch)
    }
}

#[derive(Clone, Copy)]
struct PatchRef {
    x: i16,
    y: i16,
    patch: u16,
}

struct TextureDef {
    name: [u8; 8],
    width: u16,
    height: u16,
    patches: Vec<PatchRef>,
}

fn parse_pnames(data: &[u8]) -> Result<Vec<[u8; 8]>, WadError> {
    if data.len() < 4 {
        return Err(WadError::BadMap);
    }
    let count = u32::from_le_bytes([data[0], data[1], data[2], data[3]]) as usize;
    if data.len() < 4 + count * 8 {
        return Err(WadError::BadMap);
    }
    let mut names = Vec::with_capacity(count);
    for index in 0..count {
        let base = 4 + index * 8;
        let mut name = [0u8; 8];
        name.copy_from_slice(&data[base..base + 8]);
        names.push(normalize_name(&name));
    }
    Ok(names)
}

fn parse_texture_defs(data: &[u8], out: &mut Vec<TextureDef>) -> Result<(), WadError> {
    if data.len() < 4 {
        return Err(WadError::BadMap);
    }
    let count = u32::from_le_bytes([data[0], data[1], data[2], data[3]]) as usize;
    if count > 4096 || data.len() < 4 + count * 4 {
        return Err(WadError::BadMap);
    }
    for index in 0..count {
        let base = 4 + index * 4;
        let offset =
            u32::from_le_bytes([data[base], data[base + 1], data[base + 2], data[base + 3]])
                as usize;
        let Some(header) = data.get(offset..offset + 22) else {
            continue;
        };
        let mut name = [0u8; 8];
        name.copy_from_slice(&header[0..8]);
        let name = normalize_name(&name);
        let width = u16::from_le_bytes([header[12], header[13]]);
        let height = u16::from_le_bytes([header[14], header[15]]);
        let patch_count = u16::from_le_bytes([header[20], header[21]]) as usize;
        let mut patches = Vec::with_capacity(patch_count);
        for patch_index in 0..patch_count {
            let start = offset + 22 + patch_index * 10;
            let Some(raw) = data.get(start..start + 10) else {
                break;
            };
            patches.push(PatchRef {
                x: i16::from_le_bytes([raw[0], raw[1]]),
                y: i16::from_le_bytes([raw[2], raw[3]]),
                patch: u16::from_le_bytes([raw[4], raw[5]]),
            });
        }
        if !out.iter().any(|def| def.name == name) {
            out.push(TextureDef {
                name,
                width,
                height,
                patches,
            });
        }
    }
    Ok(())
}

/// Decode a Doom patch/column lump. Returns `None` if the lump is missing.
fn load_patch<S: ReadAt>(
    wad: &mut Wad<S>,
    name: &str,
    scratch: &mut Vec<u8>,
) -> Result<Option<Patch>, WadError> {
    let Some(index) = wad.find(name) else {
        return Ok(None);
    };
    wad.read_lump_into(index, scratch)?;
    Ok(decode_patch(scratch))
}

fn decode_patch(data: &[u8]) -> Option<Patch> {
    if data.len() < 8 {
        return None;
    }
    let width = u16::from_le_bytes([data[0], data[1]]);
    let height = u16::from_le_bytes([data[2], data[3]]);
    let left = i16::from_le_bytes([data[4], data[5]]);
    let top = i16::from_le_bytes([data[6], data[7]]);
    if width == 0 || height == 0 || width > 1024 || height > 1024 {
        return None;
    }
    let columns = width as usize;
    if data.len() < 8 + columns * 4 {
        return None;
    }
    let mut pixels = vec![TRANSPARENT; width as usize * height as usize];
    for column in 0..columns {
        let base = 8 + column * 4;
        let offset =
            u32::from_le_bytes([data[base], data[base + 1], data[base + 2], data[base + 3]])
                as usize;
        let mut cursor = offset;
        loop {
            let Some(&topdelta) = data.get(cursor) else {
                break;
            };
            cursor += 1;
            if topdelta == 0xff {
                break;
            }
            let Some(&length) = data.get(cursor) else {
                break;
            };
            cursor += 1;
            let _unused = data.get(cursor);
            cursor += 1;
            let start_y = topdelta as usize;
            for row in 0..length as usize {
                let y = start_y + row;
                if y >= height as usize {
                    break;
                }
                let Some(&texel) = data.get(cursor + row) else {
                    break;
                };
                pixels[y * width as usize + column] = texel as u16;
            }
            cursor += length as usize + 1;
        }
    }
    Some(Patch {
        width,
        height,
        left,
        top,
        pixels,
    })
}

fn blit_patch(texture: &mut Texture, patch: &Patch, origin_x: i16, origin_y: i16) {
    for py in 0..patch.height as i32 {
        let ty = origin_y as i32 + py;
        if ty < 0 || ty >= texture.height as i32 {
            continue;
        }
        for px in 0..patch.width as i32 {
            let tx = origin_x as i32 + px;
            if tx < 0 || tx >= texture.width as i32 {
                continue;
            }
            let texel = patch.pixels[py as usize * patch.width as usize + px as usize];
            if texel != TRANSPARENT {
                texture.pixels[ty as usize * texture.width as usize + tx as usize] = texel;
            }
        }
    }
}

fn average_flat(data: &[u8], palette: &Palette) -> u32 {
    if data.len() < 4096 {
        return 0x0050_5050;
    }
    let mut r = 0u64;
    let mut g = 0u64;
    let mut b = 0u64;
    for index in 0..4096 {
        let color = palette.color(data[index]);
        r += ((color >> 16) & 0xff) as u64;
        g += ((color >> 8) & 0xff) as u64;
        b += (color & 0xff) as u64;
    }
    let r = (r / 4096) as u32;
    let g = (g / 4096) as u32;
    let b = (b / 4096) as u32;
    // Slightly brighten so average colours do not turn muddy.
    ((r * 6 / 5).min(255) << 16) | ((g * 6 / 5).min(255) << 8) | (b * 6 / 5).min(255)
}

/// Diagnostic string (used by the app's startup log).
pub fn texture_summary(set: &TextureSet) -> String {
    format!(
        "Texturen: {} Wände, {} Flats",
        set.texture_count(),
        set.flat_count()
    )
}
