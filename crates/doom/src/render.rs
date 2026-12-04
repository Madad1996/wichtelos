//! Software level renderer: BSP traversal, textured walls, flat-coloured
//! floors/ceilings and billboard sprites.
//!
//! This is an original rasterizer modelled on the classic Doom renderer
//! (`R_RenderBSPNode`, wall clipping arrays, visplanes) and on rust-doom's
//! `render` module. It renders `SCREEN_WIDTH` x `SCREEN_HEIGHT` XRGB8888
//! pixels without OpenGL and without per-frame heap allocations.

use alloc::vec;
use alloc::vec::Vec;

use crate::map::{Level, Node, Sector, Seg};
use crate::math::{cos_bam, floor as ifloor, sin_bam};
use crate::texture::{Patch, TextureSet, TRANSPARENT};

/// Internal render width in pixels.
pub const SCREEN_WIDTH: usize = 320;
/// Internal render height in pixels.
pub const SCREEN_HEIGHT: usize = 200;
/// Height of the opaque status bar at the bottom.
pub const HUD_HEIGHT: usize = 32;
/// World view height (the status bar overlays the bottom rows).
pub const VIEW_HEIGHT: usize = SCREEN_HEIGHT;

const NEAR: f32 = 1.0;
const MAX_PLANES: usize = 96;
const PLANE_EMPTY: i16 = i16::MAX;

/// Current floor/ceiling heights of every sector (doors/lifts mutate these).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SectorHeights {
    pub floor: f32,
    pub ceiling: f32,
}

impl SectorHeights {
    pub fn from_sector(sector: &Sector) -> Self {
        Self {
            floor: sector.floor_height as f32,
            ceiling: sector.ceiling_height as f32,
        }
    }
}

/// Camera used by one frame.
#[derive(Clone, Copy, Debug)]
pub struct View {
    pub x: f32,
    pub y: f32,
    /// Eye height in world units.
    pub z: f32,
    pub angle: u16,
    /// Horizon offset in pixels (positive looks down).
    pub pitch: i32,
}

impl View {
    pub fn horizon(&self) -> i32 {
        SCREEN_HEIGHT as i32 / 2 + self.pitch
    }

    /// 90 degree horizontal field of view.
    pub fn focal(&self) -> f32 {
        SCREEN_WIDTH as f32 * 0.5
    }
}

/// One billboard sprite to draw after the world.
#[derive(Clone, Copy)]
pub struct SpriteInstance {
    pub x: f32,
    pub y: f32,
    /// Centre height in world units.
    pub z: f32,
    pub width: f32,
    pub height: f32,
    pub light: u16,
    pub patch: usize,
}

/// One visplane: a flat at a fixed height, collected per column.
struct Plane {
    active: bool,
    kind: u8,
    height: f32,
    flat: i32,
    color: u32,
    light: u16,
    top: Vec<i16>,
    bottom: Vec<i16>,
    min_x: i32,
    max_x: i32,
}

impl Plane {
    fn new(width: usize) -> Self {
        Self {
            active: false,
            kind: 0,
            height: 0.0,
            flat: -1,
            color: 0,
            light: 160,
            top: vec![PLANE_EMPTY; width],
            bottom: vec![0; width],
            min_x: width as i32,
            max_x: -1,
        }
    }

    fn reset(&mut self) {
        self.active = false;
        self.min_x = self.top.len() as i32;
        self.max_x = -1;
        for value in &mut self.top {
            *value = PLANE_EMPTY;
        }
    }

    fn span(&mut self, x: usize, top: i16, bottom: i16) {
        if top > bottom {
            return;
        }
        if self.top[x] == PLANE_EMPTY {
            self.top[x] = top;
            self.bottom[x] = bottom;
        } else {
            if top < self.top[x] {
                self.top[x] = top;
            }
            if bottom > self.bottom[x] {
                self.bottom[x] = bottom;
            }
        }
        let x = x as i32;
        if x < self.min_x {
            self.min_x = x;
        }
        if x > self.max_x {
            self.max_x = x;
        }
    }
}

/// The software renderer and its reusable buffers.
pub struct Renderer {
    /// Output pixels, `0x00RRGGBB`.
    pub pixels: Vec<u32>,
    /// Depth (view-space forward distance) of the nearest wall per column.
    wall_z: Vec<f32>,
    /// Sprite depth buffer for the current frame (initialized from `wall_z`).
    zcol: Vec<f32>,
    ceiling_clip: Vec<i32>,
    floor_clip: Vec<i32>,
    planes: Vec<Plane>,
    sprite_order: Vec<usize>,
    /// `focal / |row - horizon|` for the current frame (avoids per-pixel
    /// division when mapping flats).
    row_inv: Vec<f32>,
    frame: u64,
    /// Diagnostics: segs/subsectors/nodes touched in the last frame.
    pub segs_visited: u32,
    pub walls_drawn: u32,
    pub nodes_visited: u32,
}

impl Default for Renderer {
    fn default() -> Self {
        Self::new()
    }
}

impl Renderer {
    pub fn new() -> Self {
        let mut planes = Vec::with_capacity(MAX_PLANES);
        for _ in 0..MAX_PLANES {
            planes.push(Plane::new(SCREEN_WIDTH));
        }
        Self {
            pixels: vec![0; SCREEN_WIDTH * SCREEN_HEIGHT],
            wall_z: vec![f32::MAX; SCREEN_WIDTH],
            zcol: vec![f32::MAX; SCREEN_WIDTH],
            ceiling_clip: vec![0; SCREEN_WIDTH],
            floor_clip: vec![SCREEN_HEIGHT as i32 - 1; SCREEN_WIDTH],
            planes,
            sprite_order: Vec::with_capacity(512),
            row_inv: vec![0.0; SCREEN_HEIGHT],
            frame: 0,
            segs_visited: 0,
            walls_drawn: 0,
            nodes_visited: 0,
        }
    }

    pub fn frame_count(&self) -> u64 {
        self.frame
    }

    /// Render one world view (without sprites and HUD).
    pub fn render(
        &mut self,
        level: &Level,
        textures: &TextureSet,
        heights: &[SectorHeights],
        view: View,
    ) {
        self.frame = self.frame.wrapping_add(1);
        let horizon = view.horizon() as f32;
        let focal = view.focal();
        for (y, value) in self.row_inv.iter_mut().enumerate() {
            let denom = (y as f32 + 0.5 - horizon).abs();
            *value = if denom < 0.5 { 0.0 } else { focal / denom };
        }
        self.segs_visited = 0;
        self.walls_drawn = 0;
        self.nodes_visited = 0;
        self.fill_sky(view);
        for x in 0..SCREEN_WIDTH {
            self.wall_z[x] = f32::MAX;
            self.ceiling_clip[x] = 0;
            self.floor_clip[x] = SCREEN_HEIGHT as i32 - 1;
        }
        for plane in &mut self.planes {
            plane.reset();
        }
        if level.nodes.is_empty() {
            return;
        }
        let root = level.nodes.len() - 1;
        self.render_node(level, textures, heights, view, root, 0);
        self.draw_planes(textures, view);
    }

    /// Draw the collected visplanes with perspective-correct flat textures.
    ///
    /// The distance of one screen row is pre-computed in `row_inv`; the inner
    /// loop only uses multiplications so the software renderer stays usable
    /// under QEMU's TCG (no per-pixel `f32` division).
    fn draw_planes(&mut self, textures: &TextureSet, view: View) {
        let focal = view.focal();
        let center = SCREEN_WIDTH as f32 * 0.5;
        let cos = cos_bam(view.angle);
        let sin = sin_bam(view.angle);
        for plane in &self.planes {
            if !plane.active {
                continue;
            }
            let flat = if plane.flat >= 0 {
                textures.flat(plane.flat as usize)
            } else {
                None
            };
            let color = plane.color;
            let light = plane.light;
            let plane_height = plane.height;
            let kind = plane.kind;
            for x in
                plane.min_x.max(0) as usize..=(plane.max_x.min(SCREEN_WIDTH as i32 - 1) as usize)
            {
                let top = plane.top[x];
                if top == PLANE_EMPTY {
                    continue;
                }
                let bottom = plane.bottom[x].min(SCREEN_HEIGHT as i16 - 1).max(0);
                if bottom < top {
                    continue;
                }
                let lateral_unit = (x as f32 + 0.5 - center) / focal;
                let dir_x = cos + sin * lateral_unit;
                let dir_y = sin - cos * lateral_unit;
                let height_delta = if kind == 0 {
                    view.z - plane_height
                } else {
                    plane_height - view.z
                };
                for y in top as usize..=bottom as usize {
                    let inv = self.row_inv[y];
                    if inv == 0.0 {
                        continue;
                    }
                    let distance = height_delta * inv;
                    if distance <= 0.0 || !distance.is_finite() {
                        continue;
                    }
                    let world_x = view.x + distance * dir_x;
                    let world_y = view.y + distance * dir_y;
                    let tex_x = ifloor(world_x) & 63;
                    let tex_y = ifloor(world_y) & 63;
                    let pixel = if let Some(flat) = flat {
                        let texel = flat.pixels[(tex_y * 64 + tex_x) as usize];
                        textures.palette.shaded(texel, light)
                    } else {
                        color
                    };
                    self.pixels[y * SCREEN_WIDTH + x] = pixel;
                }
            }
        }
    }

    fn fill_sky(&mut self, view: View) {
        let horizon = view.horizon().clamp(0, SCREEN_HEIGHT as i32);
        for y in 0..SCREEN_HEIGHT {
            let color = if y < horizon as usize {
                // Vertical gradient: dark blue at the top, pale at the horizon.
                let t = if horizon > 0 {
                    y as f32 / horizon as f32
                } else {
                    1.0
                };
                let r = (0x20 as f32 + 0x60 as f32 * t) as u32;
                let g = (0x38 as f32 + 0x68 as f32 * t) as u32;
                let b = (0x58 as f32 + 0x58 as f32 * t) as u32;
                (r << 16) | (g << 8) | b
            } else {
                0x0030_3030
            };
            let start = y * SCREEN_WIDTH;
            self.pixels[start..start + SCREEN_WIDTH].fill(color);
        }
    }

    fn node_visible(&self, node: &Node, view: View) -> bool {
        // Four bbox corners; skip only when the whole box is behind the eye.
        let cos = cos_bam(view.angle);
        let sin = sin_bam(view.angle);
        let top = (node.bbox[0] as f32).max(node.bbox[4] as f32);
        let bottom = (node.bbox[1] as f32).min(node.bbox[5] as f32);
        let left = (node.bbox[2] as f32).min(node.bbox[6] as f32);
        let right = (node.bbox[3] as f32).max(node.bbox[7] as f32);
        let mut any_front = false;
        for (x, y) in [(left, top), (left, bottom), (right, top), (right, bottom)] {
            if (x - view.x) * cos + (y - view.y) * sin > -64.0 {
                any_front = true;
                break;
            }
        }
        any_front
    }

    fn render_node(
        &mut self,
        level: &Level,
        textures: &TextureSet,
        heights: &[SectorHeights],
        view: View,
        index: usize,
        depth: usize,
    ) {
        if depth > level.nodes.len() + 4 {
            return;
        }
        let Some(node) = level.nodes.get(index) else {
            return;
        };
        self.nodes_visited += 1;
        if !self.node_visible(node, view) {
            return;
        }
        let side = Level::point_side(node, view.x, view.y) as usize;
        for child_side in [side, 1 - side] {
            let child = node.children[child_side];
            if child & 0x8000 != 0 {
                self.render_subsector(level, textures, heights, view, (child & 0x7fff) as usize);
            } else {
                self.render_node(level, textures, heights, view, child as usize, depth + 1);
            }
        }
    }

    fn render_subsector(
        &mut self,
        level: &Level,
        textures: &TextureSet,
        heights: &[SectorHeights],
        view: View,
        index: usize,
    ) {
        let Some(sub) = level.subsectors.get(index) else {
            return;
        };
        let front_sector = sub.sector as usize;
        let start = sub.first_seg as usize;
        let end = (start + sub.seg_count as usize).min(level.segs.len());
        self.segs_visited += (end - start) as u32;
        for seg_index in start..end {
            self.render_seg(
                level,
                textures,
                heights,
                view,
                &level.segs[seg_index],
                front_sector,
            );
        }
    }

    fn render_seg(
        &mut self,
        level: &Level,
        textures: &TextureSet,
        heights: &[SectorHeights],
        view: View,
        seg: &Seg,
        front_sector: usize,
    ) {
        let Some(&v1) = level.vertices.get(seg.v1 as usize) else {
            return;
        };
        let Some(&v2) = level.vertices.get(seg.v2 as usize) else {
            return;
        };
        if front_sector >= heights.len() || front_sector >= level.sectors.len() {
            return;
        }
        let front = &level.sectors[front_sector];
        let front_h = heights[front_sector];

        let cos = cos_bam(view.angle);
        let sin = sin_bam(view.angle);
        let mut dz1 = (v1.x - view.x) * cos + (v1.y - view.y) * sin;
        let mut dz2 = (v2.x - view.x) * cos + (v2.y - view.y) * sin;
        if dz1 < NEAR && dz2 < NEAR {
            return;
        }
        let mut lat1 = (v1.x - view.x) * sin - (v1.y - view.y) * cos;
        let mut lat2 = (v2.x - view.x) * sin - (v2.y - view.y) * cos;
        let seg_len =
            crate::math::sqrt((v2.x - v1.x) * (v2.x - v1.x) + (v2.y - v1.y) * (v2.y - v1.y));
        let mut u1 = 0.0f32;
        let mut u2 = seg_len;

        if dz1 < NEAR {
            let t = (NEAR - dz1) / (dz2 - dz1);
            lat1 = crate::math::lerp(lat1, lat2, t);
            u1 = crate::math::lerp(u1, u2, t);
            dz1 = NEAR;
        } else if dz2 < NEAR {
            let t = (NEAR - dz2) / (dz1 - dz2);
            lat2 = crate::math::lerp(lat2, lat1, t);
            u2 = crate::math::lerp(u2, u1, t);
            dz2 = NEAR;
        }

        let focal = view.focal();
        let center = SCREEN_WIDTH as f32 * 0.5;
        let mut sx1 = center + lat1 * focal / dz1;
        let mut sx2 = center + lat2 * focal / dz2;
        if (sx1 - sx2).abs() < 0.01 {
            return;
        }
        if sx1 > sx2 {
            core::mem::swap(&mut sx1, &mut sx2);
            core::mem::swap(&mut dz1, &mut dz2);
            core::mem::swap(&mut u1, &mut u2);
        }
        let x_start = ifloor(sx1).max(0);
        let x_end = ifloor(sx2).min(SCREEN_WIDTH as i32 - 1);
        if x_end < x_start {
            return;
        }

        let line = &level.linedefs[seg.linedef as usize];
        let dir = seg.direction as usize;
        let side_index = line.sides.get(dir).copied().unwrap_or(u16::MAX);
        if side_index == u16::MAX {
            return;
        }
        let Some(side) = level.sidedefs.get(side_index as usize) else {
            return;
        };
        let back_sector = level.line_sector(line, 1 - dir);
        let back_h = back_sector.and_then(|sector| heights.get(sector).copied());

        // Project front/back heights once per seg (depth varies per column).
        let eye = view.z;
        let horizon = view.horizon() as f32;
        let ceiling_y =
            |height: f32, depth: f32| -> f32 { horizon - (height - eye) * focal / depth };
        let floor_y = |height: f32, depth: f32| -> f32 { horizon - (height - eye) * focal / depth };

        let is_sky = TextureSet::is_sky(front);

        let span = sx2 - sx1;
        for x in x_start..=x_end {
            let t = ((x as f32 + 0.5) - sx1) / span;
            let invz = (1.0 - t) / dz1 + t / dz2;
            if invz <= 0.0 {
                continue;
            }
            let depth = 1.0 / invz;
            let u = ((1.0 - t) * u1 / dz1 + t * u2 / dz2) / invz;

            let front_ceil_y = ceiling_y(front_h.ceiling, depth);
            let front_floor_y = floor_y(front_h.floor, depth);
            let y_ceil = ifloor(front_ceil_y + 0.5).clamp(0, SCREEN_HEIGHT as i32);
            let y_floor = ifloor(front_floor_y + 0.5).clamp(0, SCREEN_HEIGHT as i32);

            let clip_top = self.ceiling_clip[x as usize];
            let clip_bottom = self.floor_clip[x as usize];

            // Ceiling flat of the sector in front of the wall.
            if !is_sky && y_ceil > clip_top {
                let top = clip_top.max(0) as i16;
                let bottom = (y_ceil - 1).min(clip_bottom) as i16;
                if bottom >= top {
                    let flat = textures.flat_id(&front.ceiling_tex);
                    let color = textures
                        .palette
                        .shade_rgb(textures.ceiling_color(front), front.light);
                    self.add_plane(
                        1,
                        front_h.ceiling,
                        flat.map_or(-1, |id| id as i32),
                        color,
                        front.light,
                        x as usize,
                        top,
                        bottom,
                    );
                }
            }

            // Floor flat of the sector in front of the wall.
            if y_floor <= clip_bottom {
                let top = y_floor.max(clip_top) as i16;
                let bottom = clip_bottom.min(SCREEN_HEIGHT as i32 - 1) as i16;
                if bottom >= top {
                    let flat = textures.flat_id(&front.floor_tex);
                    let color = textures
                        .palette
                        .shade_rgb(textures.floor_color(front), front.light);
                    self.add_plane(
                        0,
                        front_h.floor,
                        flat.map_or(-1, |id| id as i32),
                        color,
                        front.light,
                        x as usize,
                        top,
                        bottom,
                    );
                }
            }

            match back_h {
                None => {
                    // Solid one-sided wall: full texture from ceiling to floor.
                    let y0 = y_ceil.max(clip_top);
                    let y1 = (y_floor - 1).min(clip_bottom);
                    self.draw_wall_column(
                        x as usize,
                        y0,
                        y1,
                        textures,
                        textures
                            .find(&side.middle)
                            .or_else(|| textures.find(&side.upper)),
                        u + seg.offset as f32 + side.x_offset as f32,
                        front_h.ceiling,
                        side.y_offset,
                        front.light,
                        depth,
                        view.z,
                        true,
                    );
                    self.ceiling_clip[x as usize] = SCREEN_HEIGHT as i32;
                    self.floor_clip[x as usize] = -1;
                }
                Some(back) => {
                    let back_ceil_y =
                        ifloor(ceiling_y(back.ceiling, depth) + 0.5).clamp(0, SCREEN_HEIGHT as i32);
                    let back_floor_y =
                        ifloor(floor_y(back.floor, depth) + 0.5).clamp(0, SCREEN_HEIGHT as i32);

                    // Upper wall (front ceiling -> back ceiling) if the back
                    // ceiling is lower.
                    if back_ceil_y > y_ceil {
                        let y0 = y_ceil.max(clip_top);
                        let y1 = (back_ceil_y - 1).min(clip_bottom);
                        self.draw_wall_column(
                            x as usize,
                            y0,
                            y1,
                            textures,
                            textures.find(&side.upper),
                            u + seg.offset as f32 + side.x_offset as f32,
                            front_h.ceiling,
                            side.y_offset,
                            front.light,
                            depth,
                            view.z,
                            false,
                        );
                    }
                    // Lower wall (back floor -> front floor) if the back
                    // floor is higher.
                    if back_floor_y < y_floor {
                        let y0 = back_floor_y.max(clip_top);
                        let y1 = (y_floor - 1).min(clip_bottom);
                        self.draw_wall_column(
                            x as usize,
                            y0,
                            y1,
                            textures,
                            textures.find(&side.lower),
                            u + seg.offset as f32 + side.x_offset as f32,
                            back.floor,
                            side.y_offset,
                            front.light,
                            depth,
                            view.z,
                            false,
                        );
                    }
                    // The opening reveals the back sector between the higher
                    // ceiling and the lower floor.
                    self.ceiling_clip[x as usize] = clip_top.max(y_ceil.max(back_ceil_y));
                    self.floor_clip[x as usize] =
                        clip_bottom.min((y_floor.min(back_floor_y) - 1).max(-1));
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_wall_column(
        &mut self,
        x: usize,
        y0: i32,
        y1: i32,
        textures: &TextureSet,
        texture_index: Option<usize>,
        u: f32,
        anchor_height: f32,
        y_offset: i16,
        light: u16,
        depth: f32,
        eye_z: f32,
        full: bool,
    ) {
        if y1 < y0 {
            return;
        }
        let Some(texture) = texture_index.and_then(|index| textures.texture(index)) else {
            // Missing texture: draw a neutral dark wall so geometry stays
            // readable instead of leaving holes.
            let color = 0x0040_4040;
            for y in y0..=y1 {
                self.pixels[y as usize * SCREEN_WIDTH + x] = color;
            }
            if depth < self.wall_z[x] {
                self.wall_z[x] = depth;
            }
            return;
        };
        let width = texture.width as i32;
        if width <= 0 {
            return;
        }
        let tex_x = {
            let value = u + 0.5;
            let mut value = ifloor(value) % width;
            if value < 0 {
                value += width;
            }
            value as usize
        };
        self.walls_drawn += 1;
        let tex_height = texture.height as f32;
        if tex_height <= 0.0 {
            return;
        }
        let focal = SCREEN_WIDTH as f32 * 0.5;
        let horizon = SCREEN_HEIGHT as f32 * 0.5;
        // World height at the first row, then one row step downwards.
        let world_z = eye_z + (horizon - y0 as f32) * depth / focal;
        let step = -depth / focal;
        let _ = full;
        let v_offset = y_offset as f32;
        let value = anchor_height - world_z + v_offset;
        let mut tex_y = ifloor(value);
        let mut frac = value - tex_y as f32;
        let tex_h = texture.height as i32;
        for y in y0..=y1 {
            while tex_y < 0 {
                tex_y += tex_h;
            }
            while tex_y >= tex_h {
                tex_y -= tex_h;
            }
            let texel = texture.texel(tex_x, tex_y as usize);
            if texel != TRANSPARENT {
                self.pixels[y as usize * SCREEN_WIDTH + x] =
                    textures.palette.shaded(texel as u8, light);
            }
            // `world_z` decreases by `-step`, so `value` increases by `-step`.
            frac += -step;
            while frac >= 1.0 {
                frac -= 1.0;
                tex_y += 1;
            }
            while frac < 0.0 {
                frac += 1.0;
                tex_y -= 1;
            }
        }
        if depth < self.wall_z[x] {
            self.wall_z[x] = depth;
        }
    }

    /// Add a floor/ceiling span to a merged visplane.
    fn add_plane(
        &mut self,
        kind: u8,
        height: f32,
        flat: i32,
        color: u32,
        light: u16,
        x: usize,
        top: i16,
        bottom: i16,
    ) {
        if top > bottom {
            return;
        }
        let mut target = None;
        for (index, plane) in self.planes.iter().enumerate() {
            if plane.active
                && plane.kind == kind
                && plane.flat == flat
                && plane.light == light
                && (plane.height - height).abs() < 0.75
            {
                target = Some(index);
                break;
            }
        }
        let index = match target {
            Some(index) => index,
            None => match self.planes.iter().position(|plane| !plane.active) {
                Some(index) => {
                    self.planes[index].active = true;
                    self.planes[index].kind = kind;
                    self.planes[index].height = height;
                    self.planes[index].flat = flat;
                    self.planes[index].color = color;
                    self.planes[index].light = light;
                    index
                }
                None => return,
            },
        };
        self.planes[index].span(x, top, bottom);
    }

    /// Draw billboards. `sprites` is consumed in arbitrary order; the renderer
    /// sorts near-to-far and uses a per-column depth buffer against walls.
    pub fn draw_sprites(&mut self, textures: &TextureSet, sprites: &[SpriteInstance], view: View) {
        self.zcol.copy_from_slice(&self.wall_z);
        let cos = cos_bam(view.angle);
        let sin = sin_bam(view.angle);
        let focal = view.focal();
        let center = SCREEN_WIDTH as f32 * 0.5;
        let horizon = view.horizon() as f32;
        self.sprite_order.clear();
        for index in 0..sprites.len() {
            let sprite = &sprites[index];
            let dx = sprite.x - view.x;
            let dy = sprite.y - view.y;
            let depth = dx * cos + dy * sin;
            if depth <= NEAR {
                continue;
            }
            self.sprite_order.push(index);
        }
        // Insertion sort: nearest first (small depth first).
        for i in 1..self.sprite_order.len() {
            let mut j = i;
            while j > 0 {
                let a = self.depth_of(&sprites[self.sprite_order[j - 1]], view);
                let b = self.depth_of(&sprites[self.sprite_order[j]], view);
                if a <= b {
                    break;
                }
                self.sprite_order.swap(j - 1, j);
                j -= 1;
            }
        }
        for order_index in 0..self.sprite_order.len() {
            let sprite = sprites[self.sprite_order[order_index]];
            let dx = sprite.x - view.x;
            let dy = sprite.y - view.y;
            let depth = dx * cos + dy * sin;
            let lateral = dx * sin - dy * cos;
            if depth <= NEAR {
                continue;
            }
            let screen_x = center + lateral * focal / depth;
            let half_w = sprite.width * 0.5 * focal / depth;
            let top = horizon - (sprite.z + sprite.height * 0.5 - view.z) * focal / depth;
            let bottom = horizon - (sprite.z - sprite.height * 0.5 - view.z) * focal / depth;
            let left = screen_x - half_w;
            let right = screen_x + half_w;
            let x0 = ifloor(left).max(0);
            let x1 = ifloor(right).min(SCREEN_WIDTH as i32 - 1);
            let y0 = ifloor(top).max(0);
            let y1 = ifloor(bottom).min(SCREEN_HEIGHT as i32 - 1);
            if x1 < x0 || y1 < y0 {
                continue;
            }
            let Some(patch) = textures.sprite_patch(sprite.patch) else {
                continue;
            };
            self.draw_sprite_rect(patch, textures, x0, x1, y0, y1, depth, sprite.light);
        }
    }

    fn depth_of(&self, sprite: &SpriteInstance, view: View) -> f32 {
        let cos = cos_bam(view.angle);
        let sin = sin_bam(view.angle);
        (sprite.x - view.x) * cos + (sprite.y - view.y) * sin
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_sprite_rect(
        &mut self,
        patch: &Patch,
        textures: &TextureSet,
        x0: i32,
        x1: i32,
        y0: i32,
        y1: i32,
        depth: f32,
        light: u16,
    ) {
        if patch.width == 0 || patch.height == 0 {
            return;
        }
        let width = (x1 - x0 + 1) as f32;
        let height = (y1 - y0 + 1) as f32;
        for x in x0..=x1 {
            let px = (((x - x0) as f32 + 0.5) / width * patch.width as f32) as usize;
            if px >= patch.width as usize {
                continue;
            }
            for y in y0..=y1 {
                if depth > self.zcol[x as usize] {
                    continue;
                }
                let py = (((y - y0) as f32 + 0.5) / height * patch.height as f32) as usize;
                if py >= patch.height as usize {
                    continue;
                }
                let texel = patch.texel(px, py);
                if texel == TRANSPARENT {
                    continue;
                }
                self.pixels[y as usize * SCREEN_WIDTH + x as usize] =
                    textures.palette.shaded(texel as u8, light);
                if depth < self.zcol[x as usize] {
                    self.zcol[x as usize] = depth;
                }
            }
        }
    }

    /// Fill a rectangle in screen space.
    pub fn fill_rect(&mut self, x: i32, y: i32, width: i32, height: i32, color: u32) {
        for row in y..y.saturating_add(height) {
            if row < 0 || row >= SCREEN_HEIGHT as i32 {
                continue;
            }
            for column in x..x.saturating_add(width) {
                if column < 0 || column >= SCREEN_WIDTH as i32 {
                    continue;
                }
                self.pixels[row as usize * SCREEN_WIDTH + column as usize] = color;
            }
        }
    }

    /// Draw ASCII text with the 8x16 rkos font.
    pub fn draw_text(&mut self, x: i32, y: i32, text: &str, color: u32, scale: i32) {
        let scale = scale.max(1);
        let mut cursor = x;
        for ch in text.bytes() {
            if ch == b'\n' {
                cursor = x;
                continue;
            }
            let glyph = rkos_gfx::font::glyph(ch);
            for (row, bits) in glyph.iter().enumerate() {
                for column in 0..8 {
                    if bits & (0x80 >> column) == 0 {
                        continue;
                    }
                    for sy in 0..scale {
                        for sx in 0..scale {
                            self.fill_rect(
                                cursor + column * scale + sx,
                                y + row as i32 * scale + sy,
                                scale,
                                scale,
                                color,
                            );
                        }
                    }
                }
            }
            cursor += 8 * scale;
        }
    }

    /// Blit the internal image into an XRGB surface, scaled by `scale`.
    pub fn blit_scaled(&self, dst: &mut [u32], dst_width: usize, scale: usize) {
        let scale = scale.max(1);
        let out_width = SCREEN_WIDTH * scale;
        if dst_width < out_width {
            return;
        }
        let rows = dst.len() / dst_width;
        for y in 0..SCREEN_HEIGHT {
            let src = &self.pixels[y * SCREEN_WIDTH..(y + 1) * SCREEN_WIDTH];
            let target_row = y * scale;
            if target_row >= rows {
                break;
            }
            for sy in 0..scale {
                let row = target_row + sy;
                if row >= rows {
                    break;
                }
                let start = row * dst_width;
                let line = &mut dst[start..start + out_width];
                for (x, color) in src.iter().enumerate() {
                    let at = x * scale;
                    line[at..at + scale].fill(*color);
                }
            }
        }
    }
}
